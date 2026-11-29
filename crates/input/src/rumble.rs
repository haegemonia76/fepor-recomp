//! Rumble (ticket #85, ADR 0085): what the guest asks of the pad's motor, played on the real pad.
//!
//! The guest's motor command comes from the SI emulation ([`fepor_runtime::si::motor`], on or off). The
//! gamepad thread reads it every few milliseconds, together with the [`Link`] that [`crate::Controls`] keeps
//! up to date (which pad plays the game, the strength, whether input is accepted at all), and lets the
//! [`Driver`] decide what to send to the pad. Nothing here depends on the guest thread's timing: the pad
//! follows the latest command, and a command that is lost cannot buzz forever (every send is short and is
//! renewed only while the guest still asks for it).
//!
//! The driver talks to the pad through the [`Backend`] trait, so that its rules are tested with a recording
//! fake: no test sends anything to a real pad.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A rumble send lasts this long on the pad (SDL stops it by itself): a command that was lost stops here.
pub const SEND_FOR: Duration = Duration::from_millis(500);

/// A rumble in progress is sent again this often, so that the pad does not stop before the guest says so.
pub const KEEP_ALIVE: Duration = Duration::from_millis(200);

/// How long the Test rumble button vibrates the pad.
pub const TEST_FOR: Duration = Duration::from_millis(300);

/// What a pad's motors are told for a strength of 1..=100 percent: the GameCube's single motor is the pad's
/// low-frequency (big) one, with a little of the small one.
pub fn motors(percent: u8) -> (u16, u16) {
    let low = u32::from(percent.min(100)) * 0xFFFF / 100;
    (low as u16, (low / 2) as u16)
}

/// The pad's motors.
pub trait Backend {
    /// Vibrate the pad `pad` with these motor strengths for `ms` milliseconds; all zero stops it.
    fn rumble(&mut self, pad: u32, low: u16, high: u16, ms: u32);
}

/// What the rest of the program tells the gamepad thread about rumble.
#[derive(Default)]
pub struct Link {
    /// The pad that plays the game (SDL's instance id; 0 for none, no instance has that id).
    pad: AtomicU32,
    /// 0..=100; 0 when the rumble is off in the settings.
    percent: AtomicU32,
    /// The game's rumble reaches the pad: the window has the focus and the overlay is closed.
    game_ok: AtomicBool,
    /// A test pulse may play: the window has the focus (the overlay is open then).
    test_ok: AtomicBool,
    /// Incremented by every Test rumble click; `test_pad` and `test_percent` say what to vibrate.
    test_gen: AtomicU32,
    test_pad: AtomicU32,
    test_percent: AtomicU32,
    /// The game is ending: stop everything.
    quit: AtomicBool,
    /// The gamepad thread runs, and has stopped the motor once `quit` is set.
    running: AtomicBool,
    stopped: AtomicBool,
}

/// What one tick of the driver is based on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Want {
    /// The guest's motor command is "rumble".
    pub motor: bool,
    pub pad: Option<u32>,
    pub percent: u8,
    pub game_ok: bool,
    pub test_ok: bool,
    pub test_gen: u32,
    pub test_pad: Option<u32>,
    pub test_percent: u8,
    pub quit: bool,
}

impl Link {
    pub fn new() -> Arc<Link> {
        Arc::new(Link::default())
    }

    pub(crate) fn publish(&self, pad: Option<u32>, percent: u8, game_ok: bool, test_ok: bool) {
        self.pad.store(pad.unwrap_or(0), Ordering::Release);
        self.percent.store(u32::from(percent), Ordering::Release);
        self.game_ok.store(game_ok, Ordering::Release);
        self.test_ok.store(test_ok, Ordering::Release);
    }

    /// Vibrate `pad` at `percent` for [`TEST_FOR`].
    pub(crate) fn test(&self, pad: u32, percent: u8) {
        self.test_pad.store(pad, Ordering::Release);
        self.test_percent
            .store(u32::from(percent), Ordering::Release);
        self.test_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// What the driver works from now, with the guest's motor command `motor`.
    pub fn want(&self, motor: bool) -> Want {
        let id = |v: &AtomicU32| Some(v.load(Ordering::Acquire)).filter(|p| *p != 0);
        Want {
            motor,
            pad: id(&self.pad),
            percent: self.percent.load(Ordering::Acquire) as u8,
            game_ok: self.game_ok.load(Ordering::Acquire),
            test_ok: self.test_ok.load(Ordering::Acquire),
            test_gen: self.test_gen.load(Ordering::Acquire),
            test_pad: id(&self.test_pad),
            test_percent: self.test_percent.load(Ordering::Acquire) as u8,
            quit: self.quit.load(Ordering::Acquire),
        }
    }

    /// The gamepad thread starts (so that [`Link::shutdown`] knows there is a motor to wait for).
    pub(crate) fn set_running(&self) {
        self.running.store(true, Ordering::Release);
    }

    /// The thread has seen `quit` and stopped the motor.
    pub(crate) fn set_stopped(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    /// Stop the pad for good and wait (briefly) until the gamepad thread has done it: called as the game
    /// ends, since a pad can keep a rumble the program no longer controls.
    pub fn shutdown(&self) {
        self.quit.store(true, Ordering::Release);
        if !self.running.load(Ordering::Acquire) {
            return;
        }
        let end = Instant::now() + Duration::from_millis(300);
        while !self.stopped.load(Ordering::Acquire) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The state of the pad's motor and the rules for changing it.
#[derive(Default)]
pub struct Driver {
    /// What was last sent while the motor runs: pad, percent, time.
    on: Option<(u32, u8, Instant)>,
    /// A test pulse in progress: pad, percent, end.
    test: Option<(u32, u8, Instant)>,
    seen_test: u32,
}

impl Driver {
    /// One step: decide what the pad should do now and send what changed.
    ///
    /// The motor runs while the guest asks for it, the strength is above zero, input is accepted (focus,
    /// overlay closed) and a pad plays the game; a test pulse runs for [`TEST_FOR`] whatever the guest says
    /// (the overlay is open then). Whatever the reason a rumble ends (the guest's stop, a lost focus, the
    /// overlay opening, the pad changing or going away, the quit) a stop is sent once to the pad that was
    /// vibrating; while it runs it is sent again every [`KEEP_ALIVE`].
    pub fn tick(&mut self, now: Instant, want: &Want, backend: &mut dyn Backend) {
        if want.test_gen != self.seen_test {
            self.seen_test = want.test_gen;
            self.test = want
                .test_pad
                .filter(|_| want.test_ok && want.test_percent > 0 && !want.quit)
                .map(|p| (p, want.test_percent, now + TEST_FOR));
        }
        if let Some((_, _, until)) = self.test {
            if now >= until || !want.test_ok || want.quit {
                self.test = None;
            }
        }
        let target = if want.quit {
            None
        } else if let Some((pad, percent, _)) = self.test {
            Some((pad, percent))
        } else if want.motor && want.game_ok && want.percent > 0 {
            want.pad.map(|p| (p, want.percent))
        } else {
            None
        };
        match (target, self.on) {
            (None, Some((pad, _, _))) => {
                backend.rumble(pad, 0, 0, 0);
                self.on = None;
            }
            (Some((pad, percent)), current) => {
                if let Some((old, _, _)) = current.filter(|(old, _, _)| *old != pad) {
                    backend.rumble(old, 0, 0, 0);
                }
                let fresh = matches!(current, Some((old, was, at))
                    if old == pad && was == percent && now.saturating_duration_since(at) < KEEP_ALIVE);
                if !fresh {
                    let (low, high) = motors(percent);
                    backend.rumble(pad, low, high, SEND_FOR.as_millis() as u32);
                    self.on = Some((pad, percent, now));
                }
            }
            (None, None) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what would reach the pads.
    #[derive(Default)]
    struct Fake {
        sent: Vec<(u32, u16, u16, u32)>,
    }

    impl Backend for Fake {
        fn rumble(&mut self, pad: u32, low: u16, high: u16, ms: u32) {
            self.sent.push((pad, low, high, ms));
        }
    }

    impl Fake {
        fn take(&mut self) -> Vec<(u32, u16, u16, u32)> {
            std::mem::take(&mut self.sent)
        }
    }

    const STOP: u16 = 0;

    fn ready() -> (Driver, Fake, Instant, Want) {
        let want = Want {
            pad: Some(7),
            percent: 100,
            game_ok: true,
            test_ok: true,
            ..Want::default()
        };
        (Driver::default(), Fake::default(), Instant::now(), want)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_strength_maps_to_both_motors_and_zero_is_silence() {
        assert_eq!(motors(0), (0, 0));
        assert_eq!(motors(100), (0xFFFF, 0x7FFF));
        let (low, high) = motors(50);
        assert!((0x7FFF..=0x8000).contains(&low) && high == low / 2);
        assert_eq!(motors(200), motors(100));
    }

    #[test]
    fn the_pad_vibrates_while_the_guest_asks_and_stops_when_it_stops() {
        let (mut d, mut f, t0, mut want) = ready();
        d.tick(t0, &want, &mut f);
        assert!(f.take().is_empty(), "nothing before the guest asks");
        want.motor = true;
        d.tick(t0 + ms(10), &want, &mut f);
        assert_eq!(f.take(), vec![(7, 0xFFFF, 0x7FFF, 500)]);
        // still running: nothing more until the keep-alive
        d.tick(t0 + ms(100), &want, &mut f);
        assert!(f.take().is_empty());
        want.motor = false;
        d.tick(t0 + ms(150), &want, &mut f);
        assert_eq!(f.take(), vec![(7, STOP, STOP, 0)]);
        // and a stop is sent once
        d.tick(t0 + ms(160), &want, &mut f);
        d.tick(t0 + ms(700), &want, &mut f);
        assert!(f.take().is_empty());
    }

    #[test]
    fn a_long_rumble_is_renewed_before_the_pad_would_stop_it() {
        let (mut d, mut f, t0, mut want) = ready();
        want.motor = true;
        d.tick(t0, &want, &mut f);
        assert_eq!(f.take().len(), 1);
        let mut sends = 1;
        let mut last = t0;
        // two seconds of rumble: renewed every 200 ms, never later than the 500 ms the pad plays one send
        for step in 1..=200u64 {
            let now = t0 + ms(step * 10);
            d.tick(now, &want, &mut f);
            if !f.take().is_empty() {
                sends += 1;
                assert!(now - last < SEND_FOR, "the pad would have stopped");
                assert!(now - last >= KEEP_ALIVE);
                last = now;
            }
        }
        assert_eq!(sends, 11, "one send, then one every 200 ms");
    }

    #[test]
    fn the_strength_applies_at_once_and_zero_means_off() {
        let (mut d, mut f, t0, mut want) = ready();
        want.motor = true;
        want.percent = 40;
        d.tick(t0, &want, &mut f);
        let (low, high) = motors(40);
        assert_eq!(f.take(), vec![(7, low, high, 500)]);
        // changed while it runs: sent again at once, no stop in between
        want.percent = 80;
        d.tick(t0 + ms(10), &want, &mut f);
        let (low, high) = motors(80);
        assert_eq!(f.take(), vec![(7, low, high, 500)]);
        // off in the settings: the guest keeps asking, the pad is stopped and stays quiet
        want.percent = 0;
        d.tick(t0 + ms(20), &want, &mut f);
        assert_eq!(f.take(), vec![(7, STOP, STOP, 0)]);
        d.tick(t0 + ms(400), &want, &mut f);
        assert!(f.take().is_empty());
    }

    #[test]
    fn losing_the_focus_or_opening_the_overlay_stops_the_pad_and_regaining_resumes_while_the_guest_asks(
    ) {
        let (mut d, mut f, t0, mut want) = ready();
        want.motor = true;
        d.tick(t0, &want, &mut f);
        f.take();
        // focus lost (the controls publish it): stopped at once
        want.game_ok = false;
        d.tick(t0 + ms(5), &want, &mut f);
        assert_eq!(f.take(), vec![(7, STOP, STOP, 0)]);
        d.tick(t0 + ms(300), &want, &mut f);
        assert!(
            f.take().is_empty(),
            "no rumble while away, however long the guest asks"
        );
        // the guest stopped meanwhile: regaining the focus starts nothing
        want.motor = false;
        want.game_ok = true;
        d.tick(t0 + ms(400), &want, &mut f);
        assert!(f.take().is_empty());
        // the guest asks again after the regain: it plays
        want.motor = true;
        d.tick(t0 + ms(500), &want, &mut f);
        assert_eq!(f.take().len(), 1);
    }

    #[test]
    fn an_unplugged_pad_is_stopped_and_the_next_pad_takes_over() {
        let (mut d, mut f, t0, mut want) = ready();
        want.motor = true;
        d.tick(t0, &want, &mut f);
        f.take();
        // the active pad is gone (no pad plays the game): its stop is sent (a pad that left ignores it)
        want.pad = None;
        d.tick(t0 + ms(5), &want, &mut f);
        assert_eq!(f.take(), vec![(7, STOP, STOP, 0)]);
        // another pad becomes the active one while the guest still asks: it vibrates
        want.pad = Some(9);
        d.tick(t0 + ms(10), &want, &mut f);
        assert_eq!(f.take(), vec![(9, 0xFFFF, 0x7FFF, 500)]);
        // the pressed-last rule changes the active pad: the old one is stopped, the new one starts
        want.pad = Some(7);
        d.tick(t0 + ms(20), &want, &mut f);
        assert_eq!(f.take(), vec![(9, STOP, STOP, 0), (7, 0xFFFF, 0x7FFF, 500)]);
    }

    #[test]
    fn keyboard_only_play_never_rumbles() {
        let (mut d, mut f, t0, mut want) = ready();
        want.pad = None;
        want.motor = true;
        for step in 0..100 {
            d.tick(t0 + ms(step * 10), &want, &mut f);
        }
        assert!(f.take().is_empty());
    }

    #[test]
    fn quitting_stops_the_pad_and_keeps_it_stopped() {
        let (mut d, mut f, t0, mut want) = ready();
        want.motor = true;
        d.tick(t0, &want, &mut f);
        f.take();
        want.quit = true;
        d.tick(t0 + ms(5), &want, &mut f);
        assert_eq!(f.take(), vec![(7, STOP, STOP, 0)]);
        d.tick(t0 + ms(300), &want, &mut f);
        assert!(f.take().is_empty());
    }

    #[test]
    fn the_test_pulse_lasts_three_tenths_of_a_second_even_with_the_overlay_open() {
        let (mut d, mut f, t0, mut want) = ready();
        // the overlay is open: the game's rumble is muted, the test is not
        want.game_ok = false;
        want.motor = true;
        d.tick(t0, &want, &mut f);
        assert!(f.take().is_empty());
        want.test_gen = 1;
        want.test_pad = Some(7);
        want.test_percent = 60;
        d.tick(t0 + ms(10), &want, &mut f);
        let (low, high) = motors(60);
        assert_eq!(f.take(), vec![(7, low, high, 500)]);
        d.tick(t0 + ms(220), &want, &mut f);
        assert_eq!(f.take(), vec![(7, low, high, 500)], "renewed");
        // over after 0.3 s, and nothing replaces it
        d.tick(t0 + ms(310), &want, &mut f);
        assert_eq!(f.take(), vec![(7, STOP, STOP, 0)]);
        d.tick(t0 + ms(900), &want, &mut f);
        assert!(f.take().is_empty());
        // the same click is not played twice
        d.tick(t0 + ms(950), &want, &mut f);
        assert!(f.take().is_empty());
    }

    #[test]
    fn a_test_pulse_stops_with_the_focus_and_does_not_start_without_it_or_at_zero() {
        let (mut d, mut f, t0, mut want) = ready();
        want.test_gen = 1;
        want.test_pad = Some(7);
        want.test_percent = 100;
        d.tick(t0, &want, &mut f);
        assert_eq!(f.take().len(), 1);
        want.test_ok = false;
        d.tick(t0 + ms(50), &want, &mut f);
        assert_eq!(f.take(), vec![(7, STOP, STOP, 0)]);
        // a click while the window has no focus, and a click at strength 0, do nothing
        want.test_gen = 2;
        d.tick(t0 + ms(60), &want, &mut f);
        want.test_ok = true;
        want.test_gen = 3;
        want.test_percent = 0;
        d.tick(t0 + ms(70), &want, &mut f);
        assert!(f.take().is_empty());
    }

    #[test]
    fn a_test_pulse_leaves_the_games_rumble_running_when_it_ends() {
        let (mut d, mut f, t0, mut want) = ready();
        want.motor = true;
        d.tick(t0, &want, &mut f);
        f.take();
        want.test_gen = 1;
        want.test_pad = Some(7);
        want.test_percent = 100;
        d.tick(t0 + ms(10), &want, &mut f);
        d.tick(t0 + ms(400), &want, &mut f);
        // the test is over and the game's rumble goes on: no stop in between
        let sent = f.take();
        assert!(
            !sent.is_empty() && sent.iter().all(|s| s.3 != 0),
            "{sent:?}"
        );
    }

    #[test]
    fn the_link_carries_what_the_controls_publish() {
        let link = Link::new();
        let w = link.want(true);
        assert_eq!(
            (w.pad, w.percent, w.game_ok, w.test_ok, w.motor),
            (None, 0, false, false, true)
        );
        link.publish(Some(3), 70, true, true);
        link.test(3, 55);
        let w = link.want(false);
        assert_eq!(
            (w.pad, w.percent, w.game_ok, w.test_ok),
            (Some(3), 70, true, true)
        );
        assert_eq!((w.test_pad, w.test_percent, w.test_gen), (Some(3), 55, 1));
        assert!(!w.quit);
        // without a gamepad thread the shutdown does not wait
        let started = Instant::now();
        link.shutdown();
        assert!(link.want(false).quit && started.elapsed() < ms(100));
    }
}
