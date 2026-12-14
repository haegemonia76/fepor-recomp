//! State shared between the threads: the window thread feeds events in, the render thread draws the UI.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::stats::StatsSnapshot;
use fepor_core::settings::SettingsHandle;
use fepor_input::{Action, Controls};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::keyboard::{KeyCode, PhysicalKey};

/// A held navigation key repeats like a keyboard's: after this delay, then at this interval.
const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(70);
/// Strength at which a stick counts as pushed (it counts as released below half of it).
const STICK_ON: f32 = 0.6;

/// The device the player used last: the hint line speaks its language.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Input {
    Pad,
    #[default]
    Keyboard,
    Mouse,
}

impl Input {
    fn code(self) -> u8 {
        self as u8
    }
    fn from_code(c: u8) -> Input {
        match c {
            0 => Input::Pad,
            2 => Input::Mouse,
            _ => Input::Keyboard,
        }
    }
}

#[derive(Default)]
struct Queue {
    events: Vec<egui::Event>,
    pointer: Option<egui::Pos2>,
    /// Gamepad inputs currently held as navigation keys, with the time of their next repeat.
    held: HashMap<&'static str, (egui::Key, Instant)>,
    /// The keyboard's modifier keys (Shift+Tab walks the widgets backwards, Shift-click and so on).
    mods: egui::Modifiers,
}

/// How long the not-verified alert stays on screen at the start.
pub const UNVERIFIED_NOTICE_SECS: f32 = 15.0;

pub struct Shared {
    open: AtomicBool,
    queue: Mutex<Queue>,
    /// Pending group change requested by the shoulder buttons, Page Up / Page Down or the mouse's side buttons.
    group_step: AtomicI32,
    last_input: AtomicU8,
    pub settings: SettingsHandle,
    pub controls: Arc<Mutex<Controls>>,
    /// The controls' window focus flags (ADR 0075): read here without locking the controls.
    focus: Arc<fepor_input::Focus>,
    pub data_dir: PathBuf,
    /// The memory watcher's channel to the guest thread (ADR 0048).
    pub memory: Arc<fepor_core::memwatch::Link>,
    /// The cheat list of the running game, applied by the guest thread (ADR 0026).
    pub cheats: Arc<fepor_core::cheats::CheatStore>,
    /// The memory card in slot A, once the game opened it.
    pub card_path: Mutex<Option<PathBuf>>,
    /// The alert for a disc outside the version table (ADR 0096), and when it first went on screen.
    unverified: Mutex<Option<(String, Option<Instant>)>>,
    /// The region of that card (`EUR`, `USA`, `JAP`), which a Dolphin card must match.
    pub card_region: Mutex<&'static str>,
    display_millihz: AtomicU32,
    ui_ppp_x100: AtomicU32,
    guest_fps_x100: AtomicU32,
    playtime_secs: AtomicU64,
    /// Names of the playback devices, kept up to date by the audio thread.
    pub audio_devices: Arc<Mutex<Vec<String>>>,
    /// Screenshots and video recording (F12, F10, the Capture page).
    pub capture: Arc<fepor_core::capture::Capture>,
    stats: Mutex<StatsSnapshot>,
    speed_keys: crate::speed::SpeedKeys,
    report_request: AtomicBool,
    report_message: Mutex<String>,
    report_hook: Mutex<Option<ReportHook>>,
    /// Pad inputs that were pressed while an input was being captured and are still down: the overlay does not
    /// take them as navigation until they are released (a stick or a trigger held for the capture goes on
    /// reporting, and must not move the menu).
    captured: Mutex<HashSet<String>>,
    /// What the Quit button did in a test (the real one ends the process).
    #[cfg(test)]
    pub quit_called: AtomicBool,
}

/// Builds the `(title, text)` sections of a bug report that only the running game can fill.
pub type ReportHook = Box<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

fn key_of(code: KeyCode) -> Option<egui::Key> {
    Some(match code {
        KeyCode::ArrowUp => egui::Key::ArrowUp,
        KeyCode::ArrowDown => egui::Key::ArrowDown,
        KeyCode::ArrowLeft => egui::Key::ArrowLeft,
        KeyCode::ArrowRight => egui::Key::ArrowRight,
        KeyCode::Enter | KeyCode::NumpadEnter => egui::Key::Enter,
        KeyCode::Space => egui::Key::Space,
        KeyCode::Tab => egui::Key::Tab,
        KeyCode::Backspace => egui::Key::Backspace,
        KeyCode::Delete => egui::Key::Delete,
        KeyCode::Home => egui::Key::Home,
        KeyCode::End => egui::Key::End,
        _ => return None,
    })
}

/// Gamepad input name to the navigation key it stands for while the overlay is open. X clears the button
/// of the list that has the focus (Delete), Y starts the guided setup of the pad's buttons.
fn nav_key(source: &str) -> Option<(&'static str, egui::Key)> {
    Some(match source {
        "dpup" | "lefty-" => ("up", egui::Key::ArrowUp),
        "dpdown" | "lefty+" => ("down", egui::Key::ArrowDown),
        "dpleft" | "leftx-" => ("left", egui::Key::ArrowLeft),
        "dpright" | "leftx+" => ("right", egui::Key::ArrowRight),
        "a" => ("accept", egui::Key::Enter),
        "x" => ("clear", egui::Key::Delete),
        "y" => ("setup", egui::Key::Y),
        _ => return None,
    })
}

impl Shared {
    pub fn new(
        settings: SettingsHandle,
        controls: Arc<Mutex<Controls>>,
        data_dir: PathBuf,
    ) -> Arc<Shared> {
        let focus = {
            let mut c = controls.lock().unwrap_or_else(|e| e.into_inner());
            c.set_ignore_unfocused(settings.get().input.ignore_when_unfocused);
            c.focus().clone()
        };
        Arc::new(Shared {
            open: AtomicBool::new(false),
            queue: Mutex::new(Queue::default()),
            group_step: AtomicI32::new(0),
            last_input: AtomicU8::new(Input::default().code()),
            settings,
            controls,
            focus,
            cheats: Arc::new(fepor_core::cheats::CheatStore::new(data_dir.clone())),
            capture: Arc::new(fepor_core::capture::Capture::new(data_dir.clone())),
            data_dir,
            memory: Arc::default(),
            card_path: Mutex::new(None),
            unverified: Mutex::new(None),
            card_region: Mutex::new("EUR"),
            display_millihz: AtomicU32::new(0),
            guest_fps_x100: AtomicU32::new(0),
            playtime_secs: AtomicU64::new(0),
            ui_ppp_x100: AtomicU32::new(0),
            audio_devices: Arc::default(),
            stats: Mutex::default(),
            speed_keys: Default::default(),
            report_request: AtomicBool::new(false),
            report_message: Mutex::default(),
            report_hook: Mutex::default(),
            captured: Mutex::default(),
            #[cfg(test)]
            quit_called: AtomicBool::new(false),
        })
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    /// Open or close the overlay. While it is open the game's pad reads neutral.
    pub fn set_open(&self, open: bool) {
        if self.open.swap(open, Ordering::AcqRel) == open {
            return;
        }
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.events.clear();
            q.held.clear();
        }
        self.group_step.store(0, Ordering::Release);
        self.speed_keys.release(&self.settings);
        if let Ok(mut c) = self.controls.lock() {
            if !open {
                c.cancel_remap();
            }
            c.set_suspended(open);
        }
    }

    /// The display's refresh rate in mHz (0 when unknown), published by the renderer.
    pub fn set_display_millihz(&self, mhz: u32) {
        self.display_millihz.store(mhz, Ordering::Relaxed);
    }

    pub fn display_hz(&self) -> f32 {
        self.display_millihz.load(Ordering::Relaxed) as f32 / 1000.0
    }

    /// Game frames per second as the renderer measures them, published by the renderer.
    pub fn set_guest_fps(&self, fps: f32) {
        self.guest_fps_x100
            .store((fps * 100.0) as u32, Ordering::Relaxed);
    }

    pub fn guest_fps(&self) -> f32 {
        self.guest_fps_x100.load(Ordering::Relaxed) as f32 / 100.0
    }

    /// The disc is not a verified version: `text` goes on the Help page and on screen for the first seconds.
    pub fn set_unverified(&self, text: String) {
        *self.unverified.lock().unwrap_or_else(|e| e.into_inner()) = Some((text, None));
    }

    /// The alert text, for the Help page (always, once set).
    pub fn unverified(&self) -> Option<String> {
        self.unverified.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(t, _)| t.clone())
    }

    /// The alert while it is on screen: [`UNVERIFIED_NOTICE_SECS`] from the first frame that asks for it.
    pub fn unverified_notice(&self) -> Option<String> {
        let mut g = self.unverified.lock().unwrap_or_else(|e| e.into_inner());
        let (text, since) = g.as_mut()?;
        let since = *since.get_or_insert_with(Instant::now);
        (since.elapsed().as_secs_f32() < UNVERIFIED_NOTICE_SECS).then(|| text.clone())
    }

    /// Seconds played (this data folder, this game), published by the playtime counter in the game.
    pub fn set_playtime_secs(&self, secs: u64) {
        self.playtime_secs.store(secs, Ordering::Relaxed);
    }

    pub fn playtime_secs(&self) -> u64 {
        self.playtime_secs.load(Ordering::Relaxed)
    }

    /// The Help page asks for a bug report; the renderer makes it at its next frame, so that the picture
    /// on screen is in it.
    pub fn request_report(&self) {
        *self
            .report_message
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = "Making the bug report...".into();
        self.report_request.store(true, Ordering::Release);
    }

    /// Whether a report was asked for since the last call (renderer).
    pub fn take_report_request(&self) -> bool {
        self.report_request.swap(false, Ordering::AcqRel)
    }

    /// Where the report went or why it failed, for the Help page.
    pub fn set_report_message(&self, message: String) {
        *self
            .report_message
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = message;
    }

    pub fn report_message(&self) -> String {
        self.report_message
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The game process tells what the report should say about its state (threads, patches, ...).
    /// The Quit button: memory card writes already went to the file; a recording in progress is completed.
    pub fn quit(&self) {
        self.capture.finish();
        #[cfg(test)]
        self.quit_called.store(true, Ordering::SeqCst);
        #[cfg(not(test))]
        fepor_core::applog::exit(0);
    }

    pub fn set_report_hook(&self, hook: ReportHook) {
        *self.report_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// The sections the game's hook adds to a report.
    pub fn report_sections(&self) -> Vec<(String, String)> {
        self.report_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or_else(Vec::new, |hook| hook())
    }

    /// The renderer publishes the statistics here a few times per second.
    pub fn set_stats(&self, stats: StatsSnapshot) {
        *self.stats.lock().unwrap_or_else(|e| e.into_inner()) = stats;
    }

    pub fn stats(&self) -> StatsSnapshot {
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The overlay's points-to-pixels factor, once it has painted.
    fn ui_ppp(&self) -> Option<f64> {
        match self.ui_ppp_x100.load(Ordering::Relaxed) {
            0 => None,
            v => Some(v as f64 / 100.0),
        }
    }

    pub(crate) fn set_ui_ppp(&self, ppp: f32) {
        self.ui_ppp_x100
            .store((ppp * 100.0) as u32, Ordering::Relaxed);
    }

    /// Changes whenever the bindings or the button-name family change: icons made before are stale.
    pub fn icon_generation(&self) -> u64 {
        self.controls.lock().map_or(0, |c| c.generation())
    }

    /// The image to draw in place of the game's icon for GameCube button `action`, `w` x `h` pixels of
    /// straight-alpha RGBA: the gamepad button it is bound to, in the style of the chosen family. `None`
    /// when the game's own art should stay (GameCube family, or nothing bound on the gamepad).
    pub fn button_icon(
        &self,
        action: Action,
        w: u32,
        h: u32,
        shape: crate::glyphs::Shape,
    ) -> Option<Vec<u8>> {
        let (family, source) = self.bound(action)?;
        crate::glyphs::render(family, &source, w, h, shape)
    }

    /// Where the game's icon of `action` goes in the face-button diamond of the chosen family, relative to
    /// the cluster's centre in the game's pixels; `None` when it keeps the GameCube layout.
    pub fn button_slot(&self, action: Action) -> Option<(f32, f32)> {
        let (family, source) = self.bound(action)?;
        crate::glyphs::diamond_slot(family, &source)
    }

    /// The button-name family and the gamepad input `action` is bound to (the first by name).
    fn bound(&self, action: Action) -> Option<(fepor_input::GlyphSet, String)> {
        self.controls.lock().ok()?.icon_source(action)
    }

    /// The latest gamepad hot-plug notice, while it is fresh.
    pub fn notice(&self) -> Option<String> {
        self.controls.lock().ok()?.notice().map(String::from)
    }

    pub fn toggle(&self) {
        self.set_open(!self.is_open());
    }

    /// The window gained or lost the focus (ADR 0075): the one place that tells the controls and the
    /// overlay. Losing it lets go of every held key, speed key and rewind; while input is ignored on an
    /// unfocused window the overlay also drops what it had queued, and `window_event` and `gamepad_input`
    /// take no input until the focus is back.
    pub fn set_window_focused(&self, focused: bool) {
        if let Ok(mut c) = self.controls.lock() {
            c.set_window_focused(focused);
        }
        if focused {
            return;
        }
        self.speed_keys.release(&self.settings);
        fepor_core::states::set_rewind_held(false);
        if self.focus.blocked() {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.events.clear();
            q.held.clear();
            q.mods = Default::default();
            self.group_step.store(0, Ordering::Release);
        }
    }

    fn remapping(&self) -> bool {
        self.controls
            .lock()
            .map(|c| c.is_remapping())
            .unwrap_or(false)
    }

    fn push(&self, e: egui::Event) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .events
            .push(e);
    }

    fn key(&self, key: egui::Key, pressed: bool, repeat: bool) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let modifiers = q.mods;
        q.events.push(egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers,
        });
    }

    /// A window event, with the window's scale factor. Returns whether the overlay took it: when it did,
    /// the game must not see it.
    pub fn window_event(&self, event: &WindowEvent, scale: f64) -> bool {
        // pointer positions are in the overlay's points, whose size the overlay chose (see `Overlay::paint`)
        let scale = self.ui_ppp().unwrap_or(scale);
        // an unfocused window takes no pointer input while input is ignored (keys: `key_event`)
        let live = self.is_open() && !self.focus.blocked();
        match event {
            // winit replays the keys held when the window gains the focus as synthetic presses: a key already
            // held is not a new press (the same rule as for the pad, ADR 0075)
            WindowEvent::KeyboardInput {
                is_synthetic: true,
                event:
                    KeyEvent {
                        state: ElementState::Pressed,
                        ..
                    },
                ..
            } => true,
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        text,
                        state,
                        repeat,
                        ..
                    },
                ..
            } => self.key_event(
                *code,
                text.as_deref(),
                *state == ElementState::Pressed,
                *repeat,
            ),
            WindowEvent::Focused(focused) => {
                self.set_window_focused(*focused);
                false
            }
            WindowEvent::CursorMoved { position, .. } if live => {
                let p = egui::pos2((position.x / scale) as f32, (position.y / scale) as f32);
                let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.pointer = Some(p);
                q.events.push(egui::Event::PointerMoved(p));
                false
            }
            WindowEvent::CursorLeft { .. } if live => {
                let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.pointer = None;
                q.events.push(egui::Event::PointerGone);
                false
            }
            WindowEvent::MouseInput { state, button, .. } if live => {
                if *state == ElementState::Pressed {
                    self.note_input(Input::Mouse);
                }
                let b = match button {
                    MouseButton::Left => egui::PointerButton::Primary,
                    MouseButton::Right => egui::PointerButton::Secondary,
                    MouseButton::Middle => egui::PointerButton::Middle,
                    // the side buttons of a mouse page through the tabs
                    MouseButton::Back | MouseButton::Forward => {
                        if *state == ElementState::Pressed {
                            let step = if *button == MouseButton::Back { -1 } else { 1 };
                            self.step_group(step);
                        }
                        return true;
                    }
                    _ => return true,
                };
                let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                let modifiers = q.mods;
                if let Some(pos) = q.pointer {
                    q.events.push(egui::Event::PointerButton {
                        pos,
                        button: b,
                        pressed: *state == ElementState::Pressed,
                        modifiers,
                    });
                }
                true
            }
            WindowEvent::MouseWheel { delta, .. } if live => {
                self.note_input(Input::Mouse);
                let (unit, d) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        (egui::MouseWheelUnit::Line, egui::vec2(*x, *y))
                    }
                    MouseScrollDelta::PixelDelta(p) => (
                        egui::MouseWheelUnit::Point,
                        egui::vec2((p.x / scale) as f32, (p.y / scale) as f32),
                    ),
                };
                self.push(egui::Event::MouseWheel {
                    unit,
                    delta: d,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: Default::default(),
                });
                true
            }
            WindowEvent::ModifiersChanged(m) => {
                let m = m.state();
                self.queue.lock().unwrap_or_else(|e| e.into_inner()).mods = egui::Modifiers {
                    alt: m.alt_key(),
                    ctrl: m.control_key(),
                    shift: m.shift_key(),
                    mac_cmd: false,
                    command: m.control_key(),
                };
                false
            }
            _ => false,
        }
    }

    /// A key of the window (hotkeys, the overlay's navigation, text); `true` when it was taken. An
    /// unfocused window takes no key (ADR 0075).
    pub(crate) fn key_event(
        &self,
        code: KeyCode,
        text: Option<&str>,
        pressed: bool,
        repeat: bool,
    ) -> bool {
        if self.focus.blocked() {
            return false;
        }
        let open = self.is_open();
        if code == KeyCode::F1 {
            if pressed && !repeat {
                self.toggle();
            }
            return true;
        }
        if code == KeyCode::F2 {
            if pressed && !repeat {
                self.settings
                    .update(|s| s.video.stats = s.video.stats.next());
            }
            return true;
        }
        // Tab (fast-forward) and ` (slow motion) are held; a release always counts, a press only
        // while the menu is closed
        if matches!(code, KeyCode::Tab | KeyCode::Backquote) && (!pressed || !open) {
            if !repeat {
                self.speed_keys
                    .hold(&self.settings, code == KeyCode::Tab, pressed);
            }
            return !open;
        }
        // save states: F5 save, F7 load, F6 next slot, F8 held rewinds (ADR 0035)
        if matches!(code, KeyCode::F5 | KeyCode::F6 | KeyCode::F7 | KeyCode::F8) {
            use fepor_core::states;
            match code {
                KeyCode::F8 => states::set_rewind_held(pressed),
                _ if !pressed || repeat => {}
                KeyCode::F5 => states::post(states::Command::Save(states::slot())),
                KeyCode::F7 => states::post(states::Command::Load(states::slot())),
                _ => {
                    states::set_slot(states::slot() + 1);
                    states::set_message(format!("State slot {}", states::slot() + 1));
                }
            }
            return true;
        }
        if code == KeyCode::F12 || code == KeyCode::F10 {
            if pressed && !repeat {
                if code == KeyCode::F12 {
                    self.capture.request_screenshot();
                } else {
                    self.capture.toggle_recording();
                }
            }
            return true;
        }
        // a key being captured as a binding goes to the controls, not to the menu; Escape also
        // abandons a gamepad capture (the keyboard cannot be captured then)
        if let Some((keyboard, _)) = self.controls.lock().ok().and_then(|c| c.remap_target()) {
            if code == KeyCode::Escape && !keyboard && pressed {
                if let Ok(mut c) = self.controls.lock() {
                    c.cancel_remap();
                }
                return true;
            }
            return false;
        }
        if !open {
            return false;
        }
        self.note_input(Input::Keyboard);
        match code {
            KeyCode::Escape => {
                if pressed && !repeat {
                    self.set_open(false);
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                if pressed {
                    let step = if code == KeyCode::PageUp { -1 } else { 1 };
                    self.step_group(step);
                }
            }
            c => {
                if let Some(k) = key_of(c) {
                    self.key(k, pressed, repeat);
                }
                // typed characters for the text fields (the keys above carry no text of their own)
                if pressed {
                    if let Some(t) = text.filter(|t| t.chars().all(|c| !c.is_control())) {
                        if !t.is_empty() {
                            self.push(egui::Event::Text(t.to_owned()));
                        }
                    }
                }
            }
        }
        true
    }

    /// A gamepad input (SDL's name, strength 0..1). Returns whether the overlay took it. The guide or back
    /// button opens and closes the overlay.
    pub fn gamepad_input(&self, source: &str, value: f32) -> bool {
        // an unfocused window takes nothing: the overlay's keys and the hotkeys are for the focused window,
        // and the controls remember the pad's state for the moment the focus is back (ADR 0075)
        if self.focus.blocked() {
            return false;
        }
        {
            let mut held = self.captured.lock().unwrap_or_else(|e| e.into_inner());
            if self.remapping() {
                if value >= STICK_ON {
                    held.insert(source.to_string());
                } else {
                    held.remove(source);
                }
                return false;
            }
            if held.contains(source) {
                if value < STICK_ON / 2.0 {
                    held.remove(source);
                }
                return true;
            }
        }
        let pressed = value >= STICK_ON;
        if matches!(source, "guide" | "back") {
            if pressed {
                self.toggle();
            }
            return true;
        }
        // right stick pressed: fast-forward, left stick pressed: slow motion (held; GameCube pads have no
        // stick buttons, so the default bindings leave them free)
        if matches!(source, "rightstick" | "leftstick") && (!pressed || !self.is_open()) {
            self.speed_keys
                .hold(&self.settings, source == "rightstick", pressed);
            return true;
        }
        if !self.is_open() {
            return false;
        }
        if pressed {
            self.note_input(Input::Pad);
        }
        match source {
            "b" => {
                if pressed {
                    self.set_open(false);
                }
            }
            "leftshoulder" | "rightshoulder" => {
                if pressed {
                    let step = if source == "leftshoulder" { -1 } else { 1 };
                    self.step_group(step);
                }
            }
            s => {
                if let Some((name, key)) = nav_key(s) {
                    let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                    let down = q.held.contains_key(name);
                    if pressed && !down {
                        q.held.insert(name, (key, Instant::now() + REPEAT_DELAY));
                        q.events.push(egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: true,
                            repeat: false,
                            modifiers: Default::default(),
                        });
                    } else if value < STICK_ON / 2.0 && down {
                        q.held.remove(name);
                        q.events.push(egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: false,
                            repeat: false,
                            modifiers: Default::default(),
                        });
                    }
                }
            }
        }
        true
    }

    /// The events to give egui for this frame (including key repeats of held pad directions). While an input
    /// is captured the pad's keys are let go: the A that started the capture is released into the controls
    /// (which take it as a pad input), and must not go on repeating on the row that asked for it.
    pub(crate) fn take_events(&self) -> Vec<egui::Event> {
        let capturing = self.remapping();
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut out = std::mem::take(&mut q.events);
        if capturing {
            for (_, (key, _)) in q.held.drain() {
                out.push(egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: false,
                    repeat: false,
                    modifiers: Default::default(),
                });
            }
        }
        for (key, next) in q.held.values_mut() {
            if now >= *next {
                *next = now + REPEAT_EVERY;
                out.push(egui::Event::Key {
                    key: *key,
                    physical_key: Some(*key),
                    pressed: true,
                    repeat: true,
                    modifiers: Default::default(),
                });
            }
        }
        out
    }

    /// Remember which device the player is using, for the hint line.
    pub(crate) fn note_input(&self, input: Input) {
        self.last_input.store(input.code(), Ordering::Relaxed);
    }

    pub(crate) fn last_input(&self) -> Input {
        Input::from_code(self.last_input.load(Ordering::Relaxed))
    }

    /// Ask for a change of group (the shoulder buttons, Page Up / Page Down, the mouse's side buttons).
    pub(crate) fn step_group(&self, step: i32) {
        self.group_step.fetch_add(step, Ordering::AcqRel);
    }

    pub(crate) fn take_group_step(&self) -> i32 {
        self.group_step.swap(0, Ordering::AcqRel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> (Arc<Shared>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let controls = Arc::new(Mutex::new(Controls::new(dir.path().join("input.toml"))));
        (
            Shared::new(SettingsHandle::default(), controls, dir.path().into()),
            dir,
        )
    }

    #[test]
    fn the_unverified_alert_is_silent_until_set_and_stays_on_the_help_page() {
        let (s, _dir) = shared();
        assert!(s.unverified().is_none() && s.unverified_notice().is_none());
        s.set_unverified("This build is not a verified version and may not work.".into());
        assert!(s.unverified_notice().unwrap().starts_with("This build is not a verified version"));
        assert!(s.unverified().is_some());
        // the notice counts from its first frame and then goes; the Help page keeps the line
        s.unverified.lock().unwrap().as_mut().unwrap().1 =
            Some(Instant::now() - Duration::from_secs_f32(UNVERIFIED_NOTICE_SECS + 1.0));
        assert!(s.unverified_notice().is_none());
        assert!(s.unverified().is_some());
    }

    #[test]
    fn guide_toggles_and_pad_navigates_only_while_open() {
        let (s, _dir) = shared();
        assert!(
            !s.gamepad_input("dpdown", 1.0),
            "the game gets the pad while the overlay is closed"
        );
        assert!(s.gamepad_input("guide", 1.0));
        assert!(s.is_open());
        assert!(s.gamepad_input("dpdown", 1.0));
        let keys: Vec<_> = s.take_events();
        assert!(matches!(
            keys[..],
            [egui::Event::Key {
                key: egui::Key::ArrowDown,
                pressed: true,
                ..
            }]
        ));
        assert!(s.gamepad_input("dpdown", 0.0));
        assert!(s.gamepad_input("b", 1.0));
        assert!(!s.is_open());
    }

    #[test]
    fn a_pad_input_being_captured_as_a_binding_is_left_to_the_controls() {
        let (s, _dir) = shared();
        s.set_open(true);
        s.controls.lock().unwrap().rebind(false, Action::A);
        assert!(
            !s.gamepad_input("x", 1.0),
            "captured inputs must reach the controls"
        );
        assert!(!s.gamepad_input("guide", 1.0));
        assert!(s.is_open());
    }

    #[test]
    fn keyboard_events_carry_the_modifier_keys() {
        let (s, _dir) = shared();
        s.set_open(true);
        s.queue.lock().unwrap().mods.shift = true;
        s.key(egui::Key::Tab, true, false);
        let events = s.take_events();
        assert!(matches!(
            events[..],
            [egui::Event::Key {
                key: egui::Key::Tab,
                modifiers: egui::Modifiers { shift: true, .. },
                ..
            }]
        ));
    }

    #[test]
    fn typed_text_reaches_a_text_field() {
        let (s, _dir) = shared();
        s.set_open(true);
        s.push(egui::Event::Text("0x80".into()));
        let ctx = egui::Context::default();
        let mut value = String::new();
        let mut raw = egui::RawInput {
            focused: true,
            ..Default::default()
        };
        let frame = |ctx: &egui::Context, raw: egui::RawInput, value: &mut String| {
            let mut out = ctx.run_ui(raw, |ui| {
                let r = ui.add(egui::TextEdit::singleline(value));
                if ui.ctx().memory(|m| m.focused()).is_none() {
                    r.request_focus();
                }
            });
            out.textures_delta.clear();
        };
        frame(&ctx, raw.clone(), &mut value);
        raw.events = s.take_events();
        frame(&ctx, raw, &mut value);
        assert_eq!(value, "0x80");
    }

    #[test]
    fn closing_abandons_a_capture() {
        let (s, _dir) = shared();
        s.set_open(true);
        s.controls.lock().unwrap().rebind(true, Action::A);
        s.set_open(false);
        assert!(!s.controls.lock().unwrap().is_remapping());
    }

    #[test]
    fn the_shoulder_buttons_and_the_side_buttons_step_through_the_groups() {
        let (s, _dir) = shared();
        // closed: the game gets them
        assert!(!s.gamepad_input("rightshoulder", 1.0));
        assert_eq!(s.take_group_step(), 0);
        s.set_open(true);
        assert!(s.gamepad_input("rightshoulder", 1.0));
        assert!(s.gamepad_input("rightshoulder", 0.0));
        assert!(s.gamepad_input("rightshoulder", 1.0));
        assert!(s.gamepad_input("leftshoulder", 1.0));
        assert_eq!(s.take_group_step(), 1);
        assert_eq!(s.take_group_step(), 0);
        assert_eq!(s.last_input(), Input::Pad);
        // the mouse's Back and Forward buttons
        let device = winit::event::DeviceId::dummy();
        for (button, step) in [(MouseButton::Back, -1), (MouseButton::Forward, 1)] {
            let taken = s.window_event(
                &WindowEvent::MouseInput {
                    device_id: device,
                    state: ElementState::Pressed,
                    button,
                },
                1.0,
            );
            assert!(taken);
            assert_eq!(s.take_group_step(), step);
        }
        assert_eq!(s.last_input(), Input::Mouse);
    }

    #[test]
    fn pad_directions_reach_the_ui_as_arrow_keys_and_a_as_enter() {
        let (s, _dir) = shared();
        s.set_open(true);
        for (source, key) in [
            ("dpleft", egui::Key::ArrowLeft),
            ("dpright", egui::Key::ArrowRight),
            ("dpup", egui::Key::ArrowUp),
            ("dpdown", egui::Key::ArrowDown),
            ("a", egui::Key::Enter),
        ] {
            assert!(s.gamepad_input(source, 1.0));
            let events = s.take_events();
            assert!(
                events.iter().any(
                    |e| matches!(e, egui::Event::Key { key: k, pressed: true, .. } if *k == key)
                ),
                "{source}"
            );
            s.gamepad_input(source, 0.0);
            s.take_events();
        }
    }

    // ---- window focus (ADR 0075) ----

    fn focus_event(s: &Shared, focused: bool) {
        s.window_event(&WindowEvent::Focused(focused), 1.0);
    }

    fn mouse_press(s: &Shared) -> bool {
        s.window_event(
            &WindowEvent::MouseInput {
                device_id: winit::event::DeviceId::dummy(),
                state: ElementState::Pressed,
                button: MouseButton::Back,
            },
            1.0,
        )
    }

    #[test]
    fn an_unfocused_window_takes_no_hotkey_and_no_overlay_navigation() {
        let (s, _dir) = shared();
        focus_event(&s, false);
        // F1 and the pad's guide button would open the menu, F2 changes the statistics
        assert!(!s.key_event(KeyCode::F1, None, true, false));
        assert!(!s.gamepad_input("guide", 1.0));
        assert!(!s.is_open());
        let stats = s.settings.get().video.stats;
        assert!(!s.key_event(KeyCode::F2, None, true, false));
        assert_eq!(s.settings.get().video.stats, stats);
        // the speed keys, from the keyboard and from the stick buttons
        assert!(!s.key_event(KeyCode::Tab, None, true, false));
        assert!(!s.gamepad_input("rightstick", 1.0));
        assert!(!s.speed_keys.fast.load(Ordering::Acquire));
        // an open menu does not navigate
        focus_event(&s, true);
        s.set_open(true);
        focus_event(&s, false);
        assert!(!s.gamepad_input("dpdown", 1.0));
        assert!(!s.key_event(KeyCode::ArrowDown, None, true, false));
        assert!(!s.gamepad_input("rightshoulder", 1.0));
        assert!(!mouse_press(&s));
        assert!(s.take_events().is_empty());
        assert_eq!(s.take_group_step(), 0);
        // the focus is back: the same inputs count again
        focus_event(&s, true);
        assert!(s.gamepad_input("dpdown", 1.0));
        assert!(s.key_event(KeyCode::Escape, None, true, false));
        assert!(!s.is_open());
        assert!(s.key_event(KeyCode::F1, None, true, false));
        assert!(s.is_open());
    }

    #[test]
    fn losing_the_focus_lets_go_of_the_speed_keys_and_of_a_held_direction() {
        let (s, _dir) = shared();
        assert!(s.key_event(KeyCode::Tab, None, true, false));
        assert!(s.speed_keys.fast.load(Ordering::Acquire));
        s.set_open(true);
        assert!(s.gamepad_input("dpdown", 1.0));
        assert!(!s.queue.lock().unwrap().held.is_empty());
        focus_event(&s, false);
        assert!(!s.speed_keys.fast.load(Ordering::Acquire));
        assert!(s.queue.lock().unwrap().held.is_empty());
        assert!(
            s.take_events().is_empty(),
            "no key repeat from the background"
        );
    }

    #[test]
    fn with_the_setting_off_an_unfocused_window_keeps_the_hotkeys_and_the_navigation() {
        let (s, _dir) = shared();
        s.controls.lock().unwrap().set_ignore_unfocused(false);
        focus_event(&s, false);
        assert!(s.gamepad_input("guide", 1.0));
        assert!(s.is_open());
        assert!(s.gamepad_input("dpdown", 1.0));
        assert!(s.key_event(KeyCode::Escape, None, true, false));
        assert!(!s.is_open());
    }

    #[test]
    fn the_setting_is_read_when_the_overlay_starts() {
        let dir = tempfile::tempdir().unwrap();
        let controls = Arc::new(Mutex::new(Controls::new(dir.path().join("input.toml"))));
        let mut off = fepor_core::settings::Settings::default();
        off.input.ignore_when_unfocused = false;
        let s = Shared::new(
            SettingsHandle::new(off, PathBuf::new()),
            controls,
            dir.path().into(),
        );
        focus_event(&s, false);
        assert!(s.gamepad_input("guide", 1.0), "ignoring is off");
        assert!(
            fepor_core::settings::Settings::default()
                .input
                .ignore_when_unfocused
        );
    }
}
