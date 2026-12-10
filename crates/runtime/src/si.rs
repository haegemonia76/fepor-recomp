//! Serial Interface (0xCC006400): one GameCube controller on port 1.
//!
//! The SDK probes the port with a transfer (command 0x00/0xFF returns the device ID, 0x40 the pad
//! status), then enables automatic polling; the SI hardware then refreshes `SIC0INBUF` every few
//! scanlines and raises the read-status interrupt. Here polling happens once per retrace.
//!
//! Input comes from [`PadState`]. Until a front end feeds it, `FEPOR_PAD=<button>@<frame>+<frames>[,...]`
//! scripts presses by retrace count (buttons: A B X Y START Z L R UP DOWN LEFT RIGHT), e.g.
//! `FEPOR_PAD=A@300+6`.
//!
//! `FEPOR_PAD_RECORD=<file>` writes the state the guest sees, one line `<retrace> <buttons> <stick x> <stick y>
//! <c-stick x> <c-stick y> <L> <R>` (decimal) at each change; `FEPOR_PAD_REPLAY=<file>` plays such a file back
//! (the last line at or before the retrace count holds). Retraces follow the wall clock, so a replay drifts
//! when loads take a different time: it is for repeating a play-through on another machine, not a test.
//!
//! Output: the pad command (`0x40`, analog mode, motor) carries the rumble motor: 0 stop, 1 rumble, 2 hard
//! stop. [`motor`] publishes the latest one for the input layer, which drives the real pad's motor from it
//! (ADR 0085). `FEPOR_TRACE=rumble` prints every change with the retrace count.

const C0_IN_H: u32 = 0x04;
const SIPOLL: u32 = 0x30;
const SICOMCSR: u32 = 0x34;
const SISR: u32 = 0x38;
const SIBUF: u32 = 0x80;

const CSR_TSTART: u32 = 1;
const CSR_RDSTINTMSK: u32 = 1 << 27;
const CSR_RDSTINT: u32 = 1 << 28;
const CSR_COMERR: u32 = 1 << 29;
const CSR_TCINTMSK: u32 = 1 << 30;
const CSR_TCINT: u32 = 1 << 31;

const SR_WR: u32 = 1 << 31;
/// Per-channel status bits in SISR (channel 0 in the top byte).
const SR_RDST0: u32 = 1 << 29;
const SR_NOREP0: u32 = 1 << 27;

const POLL_EN0: u32 = 1 << 7;

/// Button bits as in the SDK's `PAD_BUTTON_*`.
pub mod button {
    pub const LEFT: u16 = 0x0001;
    pub const RIGHT: u16 = 0x0002;
    pub const DOWN: u16 = 0x0004;
    pub const UP: u16 = 0x0008;
    pub const Z: u16 = 0x0010;
    pub const R: u16 = 0x0020;
    pub const L: u16 = 0x0040;
    pub const A: u16 = 0x0100;
    pub const B: u16 = 0x0200;
    pub const X: u16 = 0x0400;
    pub const Y: u16 = 0x0800;
    pub const START: u16 = 0x1000;
}

/// What the controller reports.
#[derive(Clone, Copy, Debug)]
pub struct PadState {
    pub buttons: u16,
    pub stick: (u8, u8),
    pub c_stick: (u8, u8),
    pub triggers: (u8, u8),
}

impl Default for PadState {
    fn default() -> Self {
        PadState {
            buttons: 0,
            stick: (128, 128),
            c_stick: (128, 128),
            triggers: (0, 0),
        }
    }
}

impl PadState {
    /// The two status words the hardware reads from a polled controller.
    fn words(&self) -> (u32, u32) {
        let b = self.buttons;
        let hi = (((b >> 8) as u32) << 24)
            | ((0x80 | (b & 0x7F) as u32) << 16)
            | ((self.stick.0 as u32) << 8)
            | self.stick.1 as u32;
        let lo = ((self.c_stick.0 as u32) << 24)
            | ((self.c_stick.1 as u32) << 16)
            | ((self.triggers.0 as u32) << 8)
            | self.triggers.1 as u32;
        (hi, lo)
    }
}

/// The controller state set by the front end (window or gamepad thread), packed so it can be shared
/// with the guest thread without locking: buttons, stick x/y, c-stick x/y, triggers L/R.
static LIVE_PAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Publish the controller state the guest sees from the next retrace on.
pub fn set_pad(p: PadState) {
    let v = p.buttons as u64
        | (p.stick.0 as u64) << 16
        | (p.stick.1 as u64) << 24
        | (p.c_stick.0 as u64) << 32
        | (p.c_stick.1 as u64) << 40
        | (p.triggers.0 as u64) << 48
        | (p.triggers.1 as u64) << 56;
    LIVE_PAD.store(v, std::sync::atomic::Ordering::Relaxed);
}

fn live_pad() -> PadState {
    let v = LIVE_PAD.load(std::sync::atomic::Ordering::Relaxed);
    if v == 0 {
        return PadState::default();
    }
    PadState {
        buttons: v as u16,
        stick: ((v >> 16) as u8, (v >> 24) as u8),
        c_stick: ((v >> 32) as u8, (v >> 40) as u8),
        triggers: ((v >> 48) as u8, (v >> 56) as u8),
    }
}

/// What the guest asked of the pad's rumble motor (the last byte of the pad command `0x40`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Motor {
    /// Motor off (command 0).
    #[default]
    Stop,
    /// Motor running (command 1).
    Rumble,
    /// Motor braked (command 2): off, for a pad that cannot brake.
    Hard,
}

impl Motor {
    /// Whether the motor spins.
    pub fn on(self) -> bool {
        self == Motor::Rumble
    }

    fn name(self) -> &'static str {
        match self {
            Motor::Stop => "stop",
            Motor::Rumble => "rumble",
            Motor::Hard => "hard stop",
        }
    }
}

/// The motor command of a pad command, `None` for any other command. The command is three bytes: `cmd`
/// (`0x40` for the status poll), the analog mode, and `motor`; `SIC0OUTBUF` holds them as `0x00CCAAMM` and a
/// one-shot transfer sends them in this order.
pub fn decode_motor(cmd: u8, motor: u8) -> Option<Motor> {
    (cmd == 0x40).then_some(match motor & 3 {
        1 => Motor::Rumble,
        2 => Motor::Hard,
        _ => Motor::Stop,
    })
}

/// The motor state set by the guest, for the input layer to read without locking.
static MOTOR: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The latest motor command of the guest for the pad on port 1.
pub fn motor() -> Motor {
    match MOTOR.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Motor::Rumble,
        2 => Motor::Hard,
        _ => Motor::Stop,
    }
}

struct Press {
    buttons: u16,
    from: u64,
    frames: u64,
}

pub struct Si {
    regs: [u32; 0x20],
    buf: [u8; 128],
    poll: u32,
    csr: u32,
    sr: u32,
    pub pad: PadState,
    script: Vec<Press>,
    /// `FEPOR_PAD_RECORD`: the file and the last state written.
    record: Option<(std::fs::File, Option<PadState>)>,
    /// `FEPOR_PAD_REPLAY`: states by retrace count, and the next one to apply.
    replay: Vec<(u64, PadState)>,
    replay_next: usize,
    /// Retrace count at the last retrace (names the time of a traced rumble command).
    frame: u64,
    trace_rumble: bool,
}

fn parse_script(spec: &str) -> Vec<Press> {
    let mut out = Vec::new();
    for item in spec.split(',').filter(|s| !s.is_empty()) {
        let (names, when) = item.split_once('@').unwrap_or((item, "0+6"));
        let (from, frames) = when.split_once('+').unwrap_or((when, "6"));
        let mut buttons = 0;
        for n in names.split('|') {
            buttons |= match n.trim().to_ascii_uppercase().as_str() {
                "A" => button::A,
                "B" => button::B,
                "X" => button::X,
                "Y" => button::Y,
                "START" => button::START,
                "Z" => button::Z,
                "L" => button::L,
                "R" => button::R,
                "UP" => button::UP,
                "DOWN" => button::DOWN,
                "LEFT" => button::LEFT,
                "RIGHT" => button::RIGHT,
                other => {
                    eprintln!("fepor: FEPOR_PAD: unknown button {other:?}");
                    0
                }
            };
        }
        out.push(Press {
            buttons,
            from: from.parse().unwrap_or(0),
            frames: frames.parse().unwrap_or(6),
        });
    }
    out
}

fn parse_recording(path: &str) -> Vec<(u64, PadState)> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("fepor: FEPOR_PAD_REPLAY: cannot read {path}: {e}");
        String::new()
    });
    let mut out: Vec<(u64, PadState)> = Vec::new();
    for line in text.lines() {
        let n: Vec<u64> = line.split_whitespace().filter_map(|w| w.parse().ok()).collect();
        if n.len() == 8 {
            out.push((
                n[0],
                PadState {
                    buttons: n[1] as u16,
                    stick: (n[2] as u8, n[3] as u8),
                    c_stick: (n[4] as u8, n[5] as u8),
                    triggers: (n[6] as u8, n[7] as u8),
                },
            ));
        }
    }
    out.sort_by_key(|e| e.0);
    out
}

impl Si {
    pub fn new() -> Si {
        let script = std::env::var("FEPOR_PAD")
            .map(|s| parse_script(&s))
            .unwrap_or_default();
        Si {
            regs: [0; 0x20],
            buf: [0; 128],
            poll: 0,
            csr: 0,
            sr: 0,
            pad: PadState::default(),
            script,
            record: std::env::var("FEPOR_PAD_RECORD").ok().and_then(|p| {
                std::fs::File::create(&p)
                    .map_err(|e| eprintln!("fepor: FEPOR_PAD_RECORD: cannot write {p}: {e}"))
                    .ok()
                    .map(|f| (f, None))
            }),
            replay: std::env::var("FEPOR_PAD_REPLAY")
                .map(|p| parse_recording(&p))
                .unwrap_or_default(),
            replay_next: 0,
            frame: 0,
            trace_rumble: std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "rumble" || x == "all")),
        }
    }

    /// The guest's motor command changed or repeated: publish it.
    fn set_motor(&mut self, m: Motor) {
        let old = motor();
        MOTOR.store(m as u8, std::sync::atomic::Ordering::Relaxed);
        if self.trace_rumble && old != m {
            eprintln!("rumble: retrace {} SI motor {} -> {}", self.frame, old.name(), m.name());
        }
    }

    /// One retrace: apply scripted input and, when polling is on, refresh channel 0.
    pub fn retrace(&mut self, frame: u64) {
        self.frame = frame;
        self.pad = live_pad();
        if !self.script.is_empty() {
            self.pad.buttons |= self
                .script
                .iter()
                .filter(|p| frame >= p.from && frame < p.from + p.frames)
                .fold(0, |a, p| a | p.buttons);
        }
        if !self.replay.is_empty() {
            while self.replay_next < self.replay.len() && self.replay[self.replay_next].0 <= frame {
                self.replay_next += 1;
            }
            self.pad = match self.replay_next {
                0 => PadState::default(),
                n => self.replay[n - 1].1,
            };
        }
        if let Some((file, last)) = &mut self.record {
            let p = self.pad;
            let same = last.is_some_and(|l| {
                (l.buttons, l.stick, l.c_stick, l.triggers) == (p.buttons, p.stick, p.c_stick, p.triggers)
            });
            if !same {
                use std::io::Write;
                let _ = writeln!(
                    file,
                    "{frame} {} {} {} {} {} {} {}",
                    p.buttons, p.stick.0, p.stick.1, p.c_stick.0, p.c_stick.1, p.triggers.0, p.triggers.1
                );
                *last = Some(p);
            }
        }
        if self.poll & POLL_EN0 != 0 {
            let (hi, lo) = self.pad.words();
            self.regs[(C0_IN_H / 4) as usize] = hi;
            self.regs[(C0_IN_H / 4) as usize + 1] = lo;
            self.sr |= SR_RDST0;
        }
    }

    fn refresh_csr(&mut self) {
        if self.sr & (SR_RDST0 | SR_RDST0 >> 8 | SR_RDST0 >> 16 | SR_RDST0 >> 24) != 0 {
            self.csr |= CSR_RDSTINT;
        } else {
            self.csr &= !CSR_RDSTINT;
        }
    }

    pub fn interrupt_pending(&self) -> bool {
        (self.csr & CSR_TCINT != 0 && self.csr & CSR_TCINTMSK != 0)
            || (self.csr & CSR_RDSTINT != 0 && self.csr & CSR_RDSTINTMSK != 0)
    }

    pub fn read(&mut self, off: u32, size: u32) -> u32 {
        let v = match off & !3 {
            SIPOLL => self.poll,
            SICOMCSR => self.csr,
            SISR => self.sr,
            o if o >= SIBUF => {
                u32::from_be_bytes(self.buf[(o - SIBUF) as usize..][..4].try_into().unwrap())
            }
            o => self.regs[(o / 4) as usize & 0x1F],
        };
        if off & !3 == C0_IN_H {
            // reading the status word acknowledges the poll
            self.sr &= !SR_RDST0;
            self.refresh_csr();
        }
        match size {
            4 => v,
            2 => (v >> (16 - 8 * (off & 2))) & 0xFFFF,
            _ => (v >> (24 - 8 * (off & 3))) & 0xFF,
        }
    }

    pub fn write(&mut self, off: u32, value: u32, size: u32) {
        if size != 4 {
            // the SDK only uses word accesses on SI
            return;
        }
        match off {
            SIPOLL => self.poll = value,
            SICOMCSR => {
                let keep = self.csr & (CSR_RDSTINT | CSR_COMERR | CSR_TCINT);
                let cleared = keep & !(value & (CSR_COMERR | CSR_TCINT));
                self.csr = (value & !(CSR_RDSTINT | CSR_COMERR | CSR_TCINT | CSR_TSTART)) | cleared;
                if value & CSR_TSTART != 0 {
                    self.transfer(value);
                }
                self.refresh_csr();
            }
            SISR => {
                // error bits clear when written with 1; WR is consumed immediately
                self.sr &= !(value & 0x0F0F_0F0F);
                self.sr &= !(value & SR_WR);
            }
            o if o >= SIBUF => {
                self.buf[(o - SIBUF) as usize..][..4].copy_from_slice(&value.to_be_bytes())
            }
            o => {
                self.regs[(o / 4) as usize & 0x1F] = value;
                if o == 0 {
                    // SIC0OUTBUF: the command the SI polls the pad with
                    if let Some(m) = decode_motor((value >> 16) as u8, value as u8) {
                        self.set_motor(m);
                    }
                }
            }
        }
    }

    /// A one-shot transfer on the channel in `csr`.
    fn transfer(&mut self, csr: u32) {
        let channel = (csr >> 1) & 3;
        let in_len = match (csr >> 8) & 0x7F {
            0 => 128,
            n => n as usize,
        };
        if channel != 0 {
            self.sr |= SR_NOREP0 >> (8 * channel);
            self.csr |= CSR_COMERR;
        } else {
            let cmd = self.buf[0];
            if let Some(m) = decode_motor(cmd, self.buf[2]) {
                self.set_motor(m);
            }
            let mut reply = [0u8; 8];
            let n = match cmd {
                0x00 | 0xFF => {
                    reply[..4].copy_from_slice(&0x0900_0000u32.to_be_bytes());
                    4
                }
                0x40 | 0x42 => {
                    let (hi, lo) = self.pad.words();
                    reply[..4].copy_from_slice(&hi.to_be_bytes());
                    reply[4..].copy_from_slice(&lo.to_be_bytes());
                    8
                }
                0x41 => {
                    // origin: neutral sticks
                    let (hi, lo) = PadState::default().words();
                    reply[..4].copy_from_slice(&(hi & 0x00FF_FFFF).to_be_bytes());
                    reply[4..].copy_from_slice(&lo.to_be_bytes());
                    8
                }
                _ => 0,
            };
            let n = n.min(in_len);
            self.buf[..n].copy_from_slice(&reply[..n]);
        }
        self.csr |= CSR_TCINT;
    }
}

impl Default for Si {
    fn default() -> Self {
        Si::new()
    }
}

impl Si {
    pub fn save(&self, w: &mut fepor_core::snap::W) {
        w.u32s(&self.regs);
        w.buf.extend_from_slice(&self.buf);
        w.u32(self.poll);
        w.u32(self.csr);
        w.u32(self.sr);
    }

    pub fn load(&mut self, r: &mut fepor_core::snap::R) {
        r.u32s_into(&mut self.regs);
        for b in self.buf.iter_mut() {
            *b = r.u8();
        }
        self.poll = r.u32();
        self.csr = r.u32();
        self.sr = r.u32();
        // the motor state is the poll command's: what a state was saved with is what the pad does again
        let word = self.regs[0];
        self.set_motor(decode_motor((word >> 16) as u8, word as u8).unwrap_or(Motor::Stop));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_motor_is_the_last_byte_of_the_pad_command() {
        assert_eq!(decode_motor(0x40, 0), Some(Motor::Stop));
        assert_eq!(decode_motor(0x40, 1), Some(Motor::Rumble));
        assert_eq!(decode_motor(0x40, 2), Some(Motor::Hard));
        // only the low two bits count; the reserved value 3 does not run the motor
        assert_eq!(decode_motor(0x40, 3), Some(Motor::Stop));
        assert_eq!(decode_motor(0x40, 0x05), Some(Motor::Rumble));
        // the origin, the ID and every other command have no motor byte
        for cmd in [0x00, 0x41, 0x42, 0xFF] {
            assert_eq!(decode_motor(cmd, 1), None);
        }
        assert!(Motor::Rumble.on() && !Motor::Stop.on() && !Motor::Hard.on());
    }

    /// One test for everything that touches the process-wide motor state (tests run in parallel).
    #[test]
    fn the_polled_command_and_a_one_shot_transfer_publish_the_motor_and_a_state_restores_it() {
        let mut si = Si::new();
        // what PADControlMotor stores through SISetCommand: analog mode 3, motor 1
        si.write(0x00, 0x0040_0301, 4);
        assert_eq!(motor(), Motor::Rumble);
        si.write(0x00, 0x0040_0300, 4);
        assert_eq!(motor(), Motor::Stop);
        si.write(0x00, 0x0040_0302, 4);
        assert_eq!(motor(), Motor::Hard);
        // another word in the buffer (the second channel's, an offset that is not the command) does nothing
        si.write(0x00, 0x0040_0301, 4);
        si.write(0x0C, 0x0040_0300, 4);
        assert_eq!(motor(), Motor::Rumble);
        // a one-shot transfer of the pad command carries the motor in its third byte; other commands leave it
        si.write(SIBUF, 0x4003_0000, 4);
        si.write(SICOMCSR, CSR_TSTART | (3 << 8), 4);
        assert_eq!(motor(), Motor::Stop);
        si.write(SIBUF, 0x4103_0100, 4);
        si.write(SICOMCSR, CSR_TSTART | (3 << 8), 4);
        assert_eq!(motor(), Motor::Stop);
        // a saved state brings the poll command back, and with it the motor
        si.write(0x00, 0x0040_0301, 4);
        let mut w = fepor_core::snap::W::new();
        si.save(&mut w);
        si.write(0x00, 0x0040_0300, 4);
        assert_eq!(motor(), Motor::Stop);
        let mut r = fepor_core::snap::R::new(&w.buf);
        si.load(&mut r);
        assert_eq!(motor(), Motor::Rumble);
        si.write(0x00, 0x0040_0300, 4);
    }
}
