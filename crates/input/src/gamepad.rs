//! SDL3 gamepad reader. Runs on its own thread and reports gamepads being plugged in and out and every input
//! as `(device, source name, strength)`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sdl3::event::Event as SdlEvent;
use sdl3::gamepad::{Axis, Gamepad};
use sdl3::joystick::JoystickId;
use sdl3::GamepadSubsystem;

use crate::rumble::{Backend, Driver, Link};
use crate::DeviceInfo;

/// What the reader reports.
pub enum Event<'a> {
    /// A gamepad is there: found at start, or plugged in while the game runs.
    Added(DeviceInfo),
    /// The gamepad with this id was unplugged.
    Removed(u32),
    /// An input of a gamepad, with SDL's names (`a`, `dpup`, `leftx+`, `lefttrigger`, ...) and a strength
    /// between 0 and 1.
    Input {
        id: u32,
        source: &'a str,
        value: f32,
    },
}

fn info(subsystem: &GamepadSubsystem, id: u32) -> DeviceInfo {
    // the sdl3 crate unwraps the UTF-8 conversion of the name: a device with a broken name must not take the
    // reader thread down
    let name = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        subsystem.name_for_id(JoystickId::new(id)).unwrap_or_default()
    }))
    .unwrap_or_else(|_| "Unknown gamepad".into());
    DeviceInfo {
        id,
        guid: subsystem.guid_for_id(JoystickId::new(id)).string(),
        name,
    }
}

/// Tell the bug report which controllers are connected (name, GUID, SDL index).
fn note_pads(subsystem: &sdl3::GamepadSubsystem, open: &HashMap<u32, Gamepad>) {
    let mut t = format!("SDL {}\n", sdl3::version::version());
    if open.is_empty() {
        t.push_str("no controller detected\n");
    }
    let mut ids: Vec<&u32> = open.keys().collect();
    ids.sort();
    for id in ids {
        t.push_str(&format!(
            "controller: {} (GUID {}, SDL index {:?})\n",
            open[id].name().unwrap_or_default(),
            subsystem.guid_for_id(JoystickId::new(*id)).string(),
            subsystem.player_index_for_id(JoystickId::new(*id))
        ));
    }
    fepor_core::bugreport::note("controllers", t);
}

/// What the pad's motors are told, through SDL.
struct SdlRumble<'a> {
    open: &'a mut HashMap<u32, Gamepad>,
    /// Pads that refused a rumble (reported once: a pad without a motor is no error for the game).
    failed: &'a mut HashSet<u32>,
    trace: bool,
}

impl Backend for SdlRumble<'_> {
    fn rumble(&mut self, pad: u32, low: u16, high: u16, ms: u32) {
        // a pad that was unplugged has nothing to stop
        let Some(gamepad) = self.open.get_mut(&pad) else {
            return;
        };
        if self.trace {
            eprintln!("input: rumble pad {pad} low {low} high {high} for {ms} ms");
        }
        if let Err(e) = gamepad.set_rumble(low, high, ms) {
            if low > 0 && self.failed.insert(pad) {
                eprintln!("input: gamepad {pad} does not rumble: {e}");
            }
        }
    }
}

/// Start the reader. `on_event` is called from the reader thread. The same thread plays the guest's rumble
/// commands on the pad that `link` names (the controls keep it up to date); the pad is stopped when the
/// game ends through [`fepor_core::applog::exit`].
pub fn spawn(link: Arc<Link>, mut on_event: impl FnMut(Event<'_>) + Send + 'static) {
    let exit_link = link.clone();
    fepor_core::applog::on_exit(move || exit_link.shutdown());
    let _ = std::thread::Builder::new()
        .name("gamepad".into())
        .spawn(move || {
            sdl3::hint::set("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", "1");
            // Steam Controllers (the original and the 2026 one) are read through SDL's HIDAPI Steam driver,
            // which is off unless asked for; Steam Input, when it runs, exposes them as an Xbox pad instead.
            sdl3::hint::set("SDL_JOYSTICK_HIDAPI_STEAM", "1");
            // What a player sends us when a pad is missing: say why SDL could not start.
            let sdl = match sdl3::init() {
                Ok(sdl) => sdl,
                Err(e) => {
                    eprintln!("input: SDL init failed, no gamepad support: {e}");
                    return;
                }
            };
            let subsystem = match sdl.gamepad() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("input: SDL gamepad subsystem failed, no gamepad support: {e}");
                    return;
                }
            };
            let Ok(mut pump) = sdl.event_pump() else {
                eprintln!("input: SDL event pump unavailable, no gamepad support");
                return;
            };
            let trace = std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "input" || x == "all"));
            let mut open: HashMap<u32, Gamepad> = HashMap::new();
            let add = |id: u32,
                       open: &mut HashMap<u32, Gamepad>,
                       on_event: &mut dyn FnMut(Event<'_>)| {
                match subsystem.open(JoystickId::new(id)) {
                    Ok(g) => {
                        // in every log: a player's report says which pads SDL saw
                        eprintln!("input: gamepad found: {}", g.name().unwrap_or_default());
                        open.insert(id, g);
                        note_pads(&subsystem, &open);
                        on_event(Event::Added(info(&subsystem, id)));
                    }
                    Err(e) => eprintln!("input: cannot open gamepad {id}: {e}"),
                }
            };
            match subsystem.gamepads() {
                Ok(ids) => {
                    eprintln!("input: {} gamepad(s) found at start", ids.len());
                    for id in ids {
                        add(id.into(), &mut open, &mut on_event);
                    }
                }
                Err(e) => eprintln!("input: cannot list gamepads: {e}"),
            }
            note_pads(&subsystem, &open);
            let mut axes_on: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut driver = Driver::default();
            let mut failed: HashSet<u32> = HashSet::new();
            let stopped = link.clone();
            link.set_running();
            loop {
                for event in pump.poll_iter() {
                    match event {
                        SdlEvent::GamepadAdded { which, .. } => {
                            add(which.into(), &mut open, &mut on_event)
                        }
                        SdlEvent::GamepadRemoved { which, .. } => {
                            let which: u32 = which.into();
                            if open.remove(&which).is_some() {
                                if trace {
                                    eprintln!("input: gamepad {which} disconnected");
                                }
                                note_pads(&subsystem, &open);
                                on_event(Event::Removed(which));
                            }
                        }
                        SdlEvent::GamepadButtonDown { which, button, .. } => {
                            if trace {
                                eprintln!("input: gamepad button {} down", button.string());
                            }
                            on_event(Event::Input {
                                id: which.into(),
                                source: &button.string(),
                                value: 1.0,
                            })
                        }
                        SdlEvent::GamepadButtonUp { which, button, .. } => {
                            on_event(Event::Input {
                                id: which.into(),
                                source: &button.string(),
                                value: 0.0,
                            })
                        }
                        SdlEvent::GamepadAxisMotion {
                            which, axis, value, ..
                        } => {
                            let which: u32 = which.into();
                            let v = value as f32 / 32767.0;
                            let name = axis.string();
                            let mut report = |source: &str, value: f32| {
                                if trace {
                                    // one line when an axis passes half travel, none while it stays there: the
                                    // log shows which sticks and triggers work without a line per movement
                                    if value > 0.5 {
                                        if axes_on.insert(source.to_string()) {
                                            eprintln!("input: gamepad axis {source} on");
                                        }
                                    } else if value < 0.2 {
                                        axes_on.remove(source);
                                    }
                                }
                                on_event(Event::Input {
                                    id: which,
                                    source,
                                    value,
                                })
                            };
                            match axis {
                                Axis::TriggerLeft | Axis::TriggerRight => report(&name, v.max(0.0)),
                                _ => {
                                    report(&format!("{name}+"), v.max(0.0));
                                    report(&format!("{name}-"), (-v).max(0.0));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                // what the guest asks of the motor, played on the pad that plays the game
                let want = link.want(fepor_runtime::si::motor().on());
                driver.tick(
                    Instant::now(),
                    &want,
                    &mut SdlRumble {
                        open: &mut open,
                        failed: &mut failed,
                        trace,
                    },
                );
                if want.quit {
                    stopped.set_stopped();
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdl3::sys::gamepad::{
        SDL_GAMEPAD_AXIS_COUNT, SDL_GAMEPAD_BUTTON_COUNT, SDL_GAMEPAD_BUTTON_SOUTH,
    };
    use sdl3::sys::joystick::*;
    use std::sync::mpsc;

    /// Plug a virtual gamepad into SDL, press its south button, unplug it: the reader reports each step.
    /// No hardware involved: SDL's virtual joystick goes through the same device and event machinery as a
    /// USB pad does.
    #[test]
    fn a_virtual_gamepad_is_reported_plugged_used_and_unplugged() {
        let (tx, rx) = mpsc::channel::<String>();
        let link = crate::rumble::Link::new();
        spawn(link.clone(), move |e| {
            let _ = tx.send(match e {
                Event::Added(d) => format!("added {} {}", d.id, d.name),
                Event::Removed(id) => format!("removed {id}"),
                Event::Input { id, source, value } => format!("input {id} {source} {value}"),
            });
        });
        let sdl = sdl3::init().unwrap();
        let _joysticks = sdl.joystick().unwrap();
        let mut desc = SDL_VirtualJoystickDesc::new();
        desc.r#type = SDL_JOYSTICK_TYPE_GAMEPAD.0 as u16;
        desc.naxes = SDL_GAMEPAD_AXIS_COUNT.0 as u16;
        desc.nbuttons = SDL_GAMEPAD_BUTTON_COUNT.0 as u16;
        desc.button_mask = (1 << SDL_GAMEPAD_BUTTON_COUNT.0) - 1;
        desc.axis_mask = (1 << SDL_GAMEPAD_AXIS_COUNT.0) - 1;
        desc.name = c"Virtual test pad".as_ptr();
        desc.Rumble = Some(record_rumble);
        let id = unsafe { SDL_AttachVirtualJoystick(&desc) };
        assert_ne!(id, 0, "{}", sdl3::get_error());

        // a real pad may be plugged in on the machine running the test: its events are skipped
        let wait_for = |want: &str| {
            let end = std::time::Instant::now() + Duration::from_secs(5);
            let mut seen = Vec::new();
            while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
                match rx.recv_timeout(left) {
                    Ok(m) if m == want => return m,
                    Ok(m) => seen.push(m),
                    Err(_) => break,
                }
            }
            panic!("no {want:?}; saw {seen:?}");
        };
        wait_for(&format!("added {id} Virtual test pad"));

        let joystick = unsafe { SDL_OpenJoystick(id) };
        assert!(!joystick.is_null(), "{}", sdl3::get_error());
        unsafe { SDL_SetJoystickVirtualButton(joystick, SDL_GAMEPAD_BUTTON_SOUTH.0, true) };
        wait_for(&format!("input {id} a 1"));

        unsafe { SDL_SetJoystickVirtualButton(joystick, SDL_GAMEPAD_BUTTON_SOUTH.0, false) };
        wait_for(&format!("input {id} a 0"));

        // Rumble through SDL to the virtual pad (nothing real: its callback records what a motor would get).
        // The guest asks for rumble through the SI, the controls say this pad plays the game.
        let wait_rumble = |want: (u16, u16)| {
            let end = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < end {
                if RUMBLED.lock().unwrap().last() == Some(&want) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no {want:?}; got {:?}", RUMBLED.lock().unwrap());
        };
        let mut si = fepor_runtime::si::Si::new();
        let pad: u32 = id.into();
        link.publish(Some(pad), 100, true, true);
        si.write(0, 0x0040_0301, 4);
        wait_rumble((0xFFFF, 0x7FFF));
        si.write(0, 0x0040_0300, 4);
        wait_rumble((0, 0));
        // half strength; a test pulse plays with the guest quiet and ends by itself
        link.publish(Some(pad), 50, true, true);
        link.test(pad, 50);
        wait_rumble(crate::rumble::motors(50));
        wait_rumble((0, 0));
        // the focus is lost while the guest asks: stopped
        si.write(0, 0x0040_0301, 4);
        link.publish(Some(pad), 100, true, true);
        wait_rumble((0xFFFF, 0x7FFF));
        link.publish(Some(pad), 100, false, false);
        wait_rumble((0, 0));
        si.write(0, 0x0040_0300, 4);

        unsafe {
            SDL_CloseJoystick(joystick);
            SDL_DetachVirtualJoystick(id);
        }
        wait_for(&format!("removed {id}"));
        // the game ends: the thread acknowledges having stopped
        link.shutdown();
        assert!(link.want(false).quit);
    }

    static RUMBLED: std::sync::Mutex<Vec<(u16, u16)>> = std::sync::Mutex::new(Vec::new());

    unsafe extern "C" fn record_rumble(_: *mut std::ffi::c_void, low: u16, high: u16) -> bool {
        RUMBLED.lock().unwrap().push((low, high));
        true
    }
}
