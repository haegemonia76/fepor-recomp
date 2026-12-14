//! Everything the front end needs at run time: configuration, live state of the virtual pad, the gamepads
//! plugged in and the remapping dialog.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fepor_runtime::si;

use crate::rumble::Link;
use crate::{
    Action, Bindings, Focus, GlyphSet, InputConfig, InputState, RemapStep, Remapper, Tuning,
};

/// How long a gamepad input is waited for when one action is being changed, before it gives up.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long Guide is held to stop a remapping.
const STOP_HOLD: Duration = Duration::from_secs(1);

/// What the overlay needs to draw a remapping in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct RemapView {
    /// The keyboard (`true`) or the gamepad is being captured.
    pub keyboard: bool,
    pub action: Action,
    /// Every action in turn (the guided setup) rather than one.
    pub guided: bool,
    /// Position of the action asked, from 0, and how many there are.
    pub index: usize,
    pub total: usize,
    /// Why the last input was refused.
    pub warning: Option<String>,
    /// For one gamepad action: the part of the waiting time that is left (1 = all of it).
    pub time_left: Option<f32>,
    /// How far Guide has been held to stop (0..1).
    pub stopping: f32,
}

/// How long a hot-plug notice stays on screen.
const NOTICE_FOR: Duration = Duration::from_secs(5);

/// A gamepad as the SDL layer reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// SDL's instance id: different for every plug-in, so it names the device while it stays plugged in.
    pub id: u32,
    /// SDL's GUID string: the same for every pad of one model, it selects the profile.
    pub guid: String,
    pub name: String,
}

impl DeviceInfo {
    /// The name to show: the pad's own, or a generic one when it reports none.
    pub fn display_name(&self) -> &str {
        match self.name.trim() {
            "" => "Unknown gamepad",
            n => n,
        }
    }
}

/// Where an input event comes from.
#[derive(Clone, Copy)]
enum Origin {
    Keyboard,
    Pad(u32),
}

/// Strength at which an input counts as a press (it makes its pad the active one).
const PRESS: f32 = 0.6;

/// Below this strength a pad input is released: the level at which an input held when the window regains
/// the focus is applied at once, and above which it waits for its release (ADR 0075).
const RELEASED: f32 = 0.3;

pub struct Controls {
    pub(crate) cfg: InputConfig,
    /// Live state of the virtual pad: the keyboard and the active gamepad feed it.
    pub(crate) state: InputState,
    pads: Vec<DeviceInfo>,
    /// GUIDs of the models plugged in so far, in order of first plug (numbers the profiles of pads that
    /// report no name).
    models: Vec<String>,
    /// The gamepad that drives the game: the one plugged in last or pressed last (the first one when that
    /// one is gone).
    active: Option<u32>,
    /// The pad the player picked in the overlay to edit the profile of.
    selected: Option<u32>,
    remap: Option<Remapper>,
    path: PathBuf,
    /// A message for the player (shown in the window title) after a hotkey or remapping step.
    pub message: Option<String>,
    /// The latest hot-plug notice, shown over the game for a few seconds.
    notice: Option<(String, Instant)>,
    /// Sources of the device being remapped that are currently held down.
    held: HashSet<String>,
    suspended: bool,
    generation: u64,
    /// Window focus and the `input.ignore_when_unfocused` setting, shared with the overlay.
    focus: Arc<Focus>,
    /// What the gamepad thread plays on the active pad's motor.
    rumble: Arc<Link>,
    /// The latest strength of every pad input that is not at rest, whatever the focus (names what is held
    /// when the window regains the focus).
    raw: HashMap<(u32, String), f32>,
    /// Pad inputs that were held when the window regained the focus: ignored until they are released.
    latched: HashSet<(u32, String)>,
    /// When Guide went down during a gamepad remapping (it acts on release, or stops when held).
    guide_down: Option<Instant>,
    /// A guided setup just ran to its end (the overlay shows its summary).
    setup_done: bool,
}

impl Controls {
    pub fn new(path: PathBuf) -> Controls {
        Controls {
            cfg: InputConfig::load_or_create(&path),
            state: InputState::default(),
            pads: Vec::new(),
            models: Vec::new(),
            active: None,
            selected: None,
            remap: None,
            path,
            message: None,
            notice: None,
            held: Default::default(),
            suspended: false,
            generation: 1,
            focus: Arc::default(),
            raw: HashMap::new(),
            latched: HashSet::new(),
            guide_down: None,
            setup_done: false,
            rumble: Link::new(),
        }
    }

    /// The window focus flags, to read without locking the controls.
    pub fn focus(&self) -> &Arc<Focus> {
        &self.focus
    }

    /// The window gained or lost the focus. While input is ignored on a window without focus (the default),
    /// losing it releases everything the pad was holding, and regaining it applies the rule of ADR 0075: the
    /// pad's real state counts from then on, except that a button or stick already held does not count as a
    /// new press: it waits until it is released.
    pub fn set_window_focused(&mut self, focused: bool) {
        let before = self.focus.blocked();
        self.focus.set_focused(focused);
        if !focused {
            // key releases are not delivered to a window that lost the focus: never leave a key held
            self.release_keyboard();
        }
        self.gate_changed(before);
    }

    /// Apply `input.ignore_when_unfocused` (live: the change counts at once, also on an unfocused window).
    pub fn set_ignore_unfocused(&mut self, ignore: bool) {
        let before = self.focus.blocked();
        self.focus.set_ignoring(ignore);
        self.gate_changed(before);
    }

    fn gate_changed(&mut self, was_blocked: bool) {
        match (was_blocked, self.focus.blocked()) {
            (false, true) => {
                self.state.release_all(true);
                self.state.release_all(false);
                self.held.clear();
                self.publish();
            }
            (true, false) => self.regain(),
            _ => {}
        }
    }

    /// Input is accepted again: start from the pads' real state. What is below `RELEASED` is applied; what is
    /// above is latched until it falls below it.
    fn regain(&mut self) {
        self.latched.clear();
        let active = self.active;
        let mut apply = Vec::new();
        for ((id, source), v) in &self.raw {
            if *v >= RELEASED {
                self.latched.insert((*id, source.clone()));
            } else if Some(*id) == active {
                apply.push((source.clone(), *v));
            }
        }
        if self.remap.is_none() && !self.suspended {
            for (source, v) in apply {
                self.state.set(false, &source, v);
            }
        }
        self.publish();
    }

    pub fn config(&self) -> &InputConfig {
        &self.cfg
    }

    /// Bumped whenever the bindings, the glyph family or the active pad changes, so that whoever draws
    /// button icons knows when to redraw them.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn save(&self) {
        let _ = self.cfg.save(&self.path);
    }

    // ---- pads ----

    /// The gamepads plugged in, in the order they were connected.
    pub fn pads(&self) -> &[DeviceInfo] {
        &self.pads
    }

    /// The latest hot-plug notice while it is fresh.
    pub fn notice(&self) -> Option<&str> {
        self.notice
            .as_ref()
            .filter(|(_, at)| at.elapsed() < NOTICE_FOR)
            .map(|(m, _)| m.as_str())
    }

    fn say(&mut self, text: String) {
        self.notice = Some((text.clone(), Instant::now()));
        self.message = Some(text);
    }

    /// How to call the profile of pad `id` next to the pad's own name, and the hover text with the details:
    /// a short wording when the pad's name already says which model it is, `Profile 1`, `Profile 2`... in
    /// order of first plug when the pad reports no name.
    pub fn profile_label(&self, id: u32) -> Option<(String, String)> {
        let pad = self.pads.iter().find(|p| p.id == id)?;
        let sharing = self.pads.iter().filter(|p| p.guid == pad.guid).count();
        let number = self.models.iter().position(|g| *g == pad.guid)? + 1;
        let (text, name) = if pad.name.trim().is_empty() {
            let n = format!("Profile {number}");
            (n.clone(), n)
        } else if sharing > 1 {
            (
                format!("Profile shared by {sharing} pads"),
                format!("Profile: {}", pad.name),
            )
        } else {
            (
                "Profile of this model".to_string(),
                format!("Profile: {}", pad.name),
            )
        };
        Some((text, format!("{name}\nGUID {}", pad.guid)))
    }

    /// The gamepad that drives the game.
    pub fn active_pad(&self) -> Option<&DeviceInfo> {
        self.active
            .and_then(|id| self.pads.iter().find(|p| p.id == id))
            .or_else(|| self.pads.first())
    }

    fn active_key(&self) -> Option<&str> {
        self.active_pad().map(|p| p.guid.as_str())
    }

    fn publish(&self) {
        si::set_pad(self.state.pad(&self.cfg, self.active_key()));
        self.publish_rumble();
    }

    /// Tell the gamepad thread which pad to vibrate, how hard, and whether the game's rumble may play now:
    /// not while the window is ignoring input (no focus, ADR 0075) and not while the overlay is open (the
    /// test pulse of the overlay's own button still plays, with the focus).
    fn publish_rumble(&self) {
        let percent = self.cfg.tuning_of(self.active_key()).rumble_percent();
        let game_ok = !self.focus.blocked() && !self.suspended;
        self.rumble.publish(
            self.active_pad().map(|p| p.id),
            percent,
            game_ok,
            !self.focus.blocked(),
        );
    }

    /// Make `id` the pad that drives the game; what the previous one held is let go.
    fn activate(&mut self, id: u32) {
        if self.active == Some(id) {
            return;
        }
        self.active = Some(id);
        self.state.release_all(false);
        self.generation += 1;
        self.publish();
    }

    /// A gamepad was plugged in (at start, or while the game runs): it gets the profile of its model
    /// (created from the shared bindings the first time) and drives the game from now on.
    pub fn device_added(&mut self, info: DeviceInfo) {
        if self.pads.iter().any(|p| p.id == info.id) {
            return;
        }
        if !self.models.contains(&info.guid) {
            self.models.push(info.guid.clone());
        }
        let created = self.cfg.ensure_profile(&info.guid, &info.name);
        self.save();
        let text = format!(
            "Gamepad connected: {}{}",
            info.display_name(),
            if created { " (new profile)" } else { "" }
        );
        let id = info.id;
        self.pads.push(info);
        self.activate(id);
        self.generation += 1;
        self.say(text);
    }

    /// A gamepad was unplugged: whatever it held is let go.
    pub fn device_removed(&mut self, id: u32) {
        let Some(i) = self.pads.iter().position(|p| p.id == id) else {
            return;
        };
        let pad = self.pads.remove(i);
        self.raw.retain(|(p, _), _| *p != id);
        self.latched.retain(|(p, _)| *p != id);
        if self.active == Some(id) {
            self.active = None;
            self.state.release_all(false);
        }
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.generation += 1;
        self.publish();
        self.say(format!("Gamepad disconnected: {}", pad.display_name()));
    }

    /// Pick the pad whose profile the overlay edits.
    pub fn select_pad(&mut self, id: u32) {
        if self.pads.iter().any(|p| p.id == id) {
            self.selected = Some(id);
        }
    }

    /// The pad whose profile is being edited: the one picked, else the active one.
    pub fn edited_pad(&self) -> Option<&DeviceInfo> {
        self.selected
            .and_then(|id| self.pads.iter().find(|p| p.id == id))
            .or_else(|| self.active_pad())
    }

    fn edit_key(&self) -> Option<&str> {
        self.edited_pad().map(|p| p.guid.as_str())
    }

    /// The button-name family of the profile being edited (the shared one while no pad is plugged in).
    pub fn glyphs(&self) -> GlyphSet {
        self.cfg.glyphs_of(self.edit_key())
    }

    /// The gamepad bindings of the profile being edited.
    pub fn gamepad_bindings(&self) -> &std::collections::BTreeMap<String, Action> {
        self.cfg.gamepad_map(self.edit_key())
    }

    /// Gamepad sources of the profile being edited that do `action`.
    pub fn gamepad_sources_of(&self, action: Action) -> Vec<&str> {
        self.cfg.sources_of(false, self.edit_key(), action)
    }

    /// The button-name family and gamepad input the active pad uses for `action`, for the icons the
    /// game draws.
    pub fn icon_source(&self, action: Action) -> Option<(GlyphSet, String)> {
        let profile = self.active_key();
        let mut sources = self.cfg.sources_of(false, profile, action);
        sources.sort_unstable();
        Some((self.cfg.glyphs_of(profile), sources.first()?.to_string()))
    }

    // ---- remapping and editing ----

    fn prompt(&self) -> Option<String> {
        let r = self.remap.as_ref()?;
        match r.current() {
            RemapStep::Ask(a) => Some(format!(
                "Remapping {}: press the input for {} (Esc: keep, F2/F3: cancel)",
                if r.keyboard() { "keyboard" } else { "gamepad" },
                a.label()
            )),
            RemapStep::Done => None,
        }
    }

    /// Start (or cancel) interactive remapping of the keyboard or the gamepad.
    pub fn toggle_remap(&mut self, keyboard: bool) {
        if self
            .remap
            .as_ref()
            .is_some_and(|r| r.keyboard() == keyboard)
        {
            self.remap = None;
            self.message = Some("Remapping cancelled".into());
            return;
        }
        let profile = self.edit_key().map(String::from);
        self.begin_remap(Remapper::new(keyboard, profile));
    }

    fn begin_remap(&mut self, remapper: Remapper) {
        let keyboard = remapper.keyboard();
        // inputs already held when remapping starts must be released before they can count
        let prefix = if keyboard { "kb:" } else { "pad:" };
        self.held = self
            .state
            .sources
            .keys()
            .filter_map(|k| k.strip_prefix(prefix).map(String::from))
            .collect();
        self.state.release_all(true);
        self.state.release_all(false);
        self.publish();
        self.guide_down = None;
        self.remap = Some(remapper);
        self.message = self.prompt();
    }

    /// Start the guided setup of the gamepad being edited: every GameCube button in turn.
    pub fn start_setup(&mut self) {
        let profile = self.edit_key().map(String::from);
        self.begin_remap(Remapper::new(false, profile));
    }

    /// Whether a guided setup ran to its end since the last call.
    pub fn take_setup_done(&mut self) -> bool {
        std::mem::take(&mut self.setup_done)
    }

    /// What the overlay draws while an input is being captured.
    pub fn remap_view(&self) -> Option<RemapView> {
        let r = self.remap.as_ref()?;
        let RemapStep::Ask(action) = r.current() else {
            return None;
        };
        let (index, total) = r.position();
        let single_pad = !r.keyboard() && !r.guided();
        Some(RemapView {
            keyboard: r.keyboard(),
            action,
            guided: r.guided(),
            index,
            total,
            warning: r.warning().map(String::from),
            time_left: single_pad
                .then(|| 1.0 - (r.elapsed().as_secs_f32() / CAPTURE_TIMEOUT.as_secs_f32()).min(1.0)),
            stopping: self
                .guide_down
                .map_or(0.0, |t| (t.elapsed().as_secs_f32() / STOP_HOLD.as_secs_f32()).min(1.0)),
        })
    }

    /// Time passes during a remapping: waiting for one gamepad input gives up after a while, and Guide held
    /// long enough stops it. Called by the overlay on every frame.
    pub fn tick(&mut self) {
        if self.guide_down.is_some_and(|t| t.elapsed() >= STOP_HOLD) {
            self.cancel_remap();
            return;
        }
        if self
            .remap
            .as_ref()
            .is_some_and(|r| !r.keyboard() && !r.guided() && r.elapsed() >= CAPTURE_TIMEOUT)
        {
            self.cancel_remap();
        }
    }

    /// Leave this action as it is and ask for the next (a guided setup).
    pub fn skip_remap(&mut self) {
        let Some(r) = &mut self.remap else {
            return;
        };
        let guided = r.guided() && !r.keyboard();
        let step = r.feed(&mut self.cfg, None);
        self.after_step(step, guided);
    }

    /// Ask for the action before again (a guided setup).
    pub fn previous_remap(&mut self) {
        if let Some(r) = &mut self.remap {
            r.previous();
            self.message = self.prompt();
        }
    }

    fn after_step(&mut self, step: RemapStep, guided: bool) {
        self.generation += 1;
        match step {
            RemapStep::Done => {
                let _ = self.cfg.save(&self.path);
                self.remap = None;
                self.guide_down = None;
                self.message = Some("Controls saved".into());
                self.setup_done = guided;
            }
            RemapStep::Ask(_) => self.message = self.prompt(),
        }
    }

    /// Switch to the next button-glyph family and save the choice.
    pub fn cycle_glyphs(&mut self) {
        let next = match self.glyphs() {
            GlyphSet::GameCube => GlyphSet::Xbox,
            GlyphSet::Xbox => GlyphSet::Nintendo,
            GlyphSet::Nintendo => GlyphSet::PlayStation,
            GlyphSet::PlayStation => GlyphSet::GameCube,
        };
        self.set_glyphs(next);
        self.message = Some(format!("Button glyphs: {next:?}"));
    }

    /// Rebind one action of the keyboard or of the gamepad profile being edited: the next input becomes its
    /// binding (Esc on the keyboard keeps the current one). Saved when done.
    pub fn rebind(&mut self, keyboard: bool, action: Action) {
        let profile = self.edit_key().map(String::from);
        self.begin_remap(Remapper::single(keyboard, profile, action));
    }

    /// Whether the next input is being captured as a binding.
    pub fn is_remapping(&self) -> bool {
        self.remap.is_some()
    }

    /// The device (`true` = keyboard) and action being captured, if any.
    pub fn remap_target(&self) -> Option<(bool, Action)> {
        let r = self.remap.as_ref()?;
        match r.current() {
            RemapStep::Ask(a) => Some((r.keyboard(), a)),
            RemapStep::Done => None,
        }
    }

    pub fn cancel_remap(&mut self) {
        self.guide_down = None;
        if self.remap.take().is_some() {
            self.message = Some("Remapping cancelled".into());
        }
    }

    /// While suspended (the overlay is open) inputs no longer reach the game: the pad reads neutral.
    /// Remapping still receives them.
    pub fn set_suspended(&mut self, suspended: bool) {
        self.suspended = suspended;
        if suspended {
            self.state.release_all(true);
            self.state.release_all(false);
            self.publish();
        }
        self.publish_rumble();
    }

    /// Set the button-name family of the profile being edited and save it.
    pub fn set_glyphs(&mut self, glyphs: GlyphSet) {
        let key = self.edit_key().map(String::from);
        self.cfg.set_glyphs_of(key.as_deref(), glyphs);
        self.generation += 1;
        self.save();
    }

    /// The finer settings of the profile being edited (the shared ones while no pad is plugged in).
    pub fn tuning(&self) -> Tuning {
        *self.cfg.tuning_of(self.edit_key())
    }

    /// Change the finer settings of the profile being edited, save them, and apply them at once (a stick
    /// held while the dead zone changes, a rumble in progress).
    pub fn set_tuning(&mut self, tuning: Tuning) {
        let key = self.edit_key().map(String::from);
        if self.cfg.tuning_of(key.as_deref()) == &tuning.clamped() {
            return;
        }
        self.cfg.set_tuning_of(key.as_deref(), tuning);
        self.save();
        self.publish();
    }

    /// Vibrate the pad being edited for a third of a second at its rumble strength (the Test rumble button).
    /// Does nothing without a pad or with the rumble off. Returns whether a pulse was started.
    pub fn test_rumble(&self) -> bool {
        let percent = self.tuning().rumble_percent();
        let Some(pad) = self.edited_pad().map(|p| p.id) else {
            return false;
        };
        if percent == 0 || self.focus.blocked() {
            return false;
        }
        self.rumble.test(pad, percent);
        true
    }

    /// What the gamepad thread needs to vibrate the active pad.
    pub fn rumble_link(&self) -> &Arc<Link> {
        &self.rumble
    }

    /// Back to the default bindings: the keyboard's and those of the profile being edited (glyph family and
    /// dead zone kept).
    pub fn reset_bindings(&mut self) {
        let key = self.edit_key().map(String::from);
        let defaults = Bindings::default();
        self.cfg.bindings.keyboard = defaults.keyboard;
        match key.as_deref().and_then(|g| self.cfg.profiles.get_mut(g)) {
            Some(p) => p.gamepad = defaults.gamepad,
            None => self.cfg.bindings.gamepad = defaults.gamepad,
        }
        self.generation += 1;
        self.save();
    }

    /// Bind the input `source` of the keyboard or of the gamepad profile being edited to `action` (the
    /// action's earlier source on that device is released, as is the action the source had). Saved at once.
    pub fn assign(&mut self, keyboard: bool, source: &str, action: Action) {
        let key = self.edit_key().map(String::from);
        self.cfg.bind(keyboard, key.as_deref(), source, action);
        self.generation += 1;
        self.save();
    }

    /// Leave `source` unbound.
    pub fn unassign(&mut self, keyboard: bool, source: &str) {
        let key = self.edit_key().map(String::from);
        if self.cfg.unbind(keyboard, key.as_deref(), source) {
            self.generation += 1;
            self.save();
        }
    }

    // ---- input events ----

    /// A key went down (`value` 1) or up (0); `source` is winit's `KeyCode` name.
    pub fn keyboard_input(&mut self, source: &str, value: f32) {
        self.input(Origin::Keyboard, source, value);
    }

    /// An input of the pad `id` changed; `source` is SDL's name for it and `value` its strength.
    pub fn pad_input(&mut self, id: u32, source: &str, value: f32) {
        self.input(Origin::Pad(id), source, value);
    }

    fn input(&mut self, from: Origin, source: &str, value: f32) {
        let keyboard = match from {
            Origin::Keyboard => {
                if self.focus.blocked() {
                    return;
                }
                true
            }
            Origin::Pad(id) => {
                if !self.pads.iter().any(|p| p.id == id) {
                    return;
                }
                // what a pad holds is remembered whatever the focus: it is the state to start from when
                // the window regains it
                if value > 0.0 {
                    self.raw.insert((id, source.to_string()), value);
                } else {
                    self.raw.remove(&(id, source.to_string()));
                }
                if self.focus.blocked() {
                    return;
                }
                if !self.latched.is_empty() {
                    let key = (id, source.to_string());
                    if self.latched.contains(&key) {
                        if value >= RELEASED {
                            return;
                        }
                        self.latched.remove(&key);
                    }
                }
                // pressing a pad makes it the active one; the others are ignored until they are pressed
                if self.remap.is_none() && !self.suspended && value >= PRESS {
                    self.activate(id);
                }
                if self.remap.is_none() && self.active_pad().map(|p| p.id) != Some(id) {
                    return;
                }
                false
            }
        };
        if self.remap.as_ref().is_some_and(|r| !r.keyboard()) && !keyboard && matches!(source, "back" | "guide") {
            self.remap_system_key(source, value);
            return;
        }
        if let Some(r) = &mut self.remap {
            // Only the device being remapped counts, and only on the press edge: an analog trigger keeps
            // reporting values while it is held, and must not bind every following action to itself.
            // A source is "held" from 0.6 until it falls below 0.3 (hysteresis against axis jitter).
            if r.keyboard() == keyboard {
                if value < 0.3 {
                    self.held.remove(source);
                } else if value >= 0.6 && self.held.insert(source.to_string()) {
                    let summary = r.guided() && !keyboard;
                    let step = if keyboard && source == "Escape" {
                        r.feed(&mut self.cfg, None)
                    } else {
                        r.feed(&mut self.cfg, Some(source))
                    };
                    self.after_step(step, summary);
                }
            }
            return;
        }
        if self.suspended {
            return;
        }
        self.state.set(keyboard, source, value);
        self.publish();
    }

    /// Back and Guide are the overlay's own buttons: a gamepad capture never takes them as a binding. Back
    /// leaves the action as it is (the next one is asked in a guided setup; a single action is given up);
    /// Guide goes back to the action before, or gives the single action up, when released, and stops the
    /// whole remapping when held (see `tick`).
    fn remap_system_key(&mut self, source: &str, value: f32) {
        let guided = self.remap.as_ref().is_some_and(Remapper::guided);
        if source == "back" {
            if value < RELEASED {
                self.held.remove(source);
            } else if value >= PRESS && self.held.insert(source.to_string()) {
                if guided {
                    self.skip_remap();
                } else {
                    self.cancel_remap();
                }
            }
            return;
        }
        if value >= PRESS {
            self.guide_down.get_or_insert_with(Instant::now);
        } else if value < RELEASED {
            if let Some(at) = self.guide_down.take() {
                if at.elapsed() < STOP_HOLD {
                    if guided {
                        self.previous_remap();
                    } else {
                        self.cancel_remap();
                    }
                }
            }
        }
    }

    fn release_keyboard(&mut self) {
        self.state.release_all(true);
        self.publish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fepor_runtime::si::button;

    fn info(id: u32, guid: &str) -> DeviceInfo {
        DeviceInfo {
            id,
            guid: guid.into(),
            name: format!("Pad {guid}"),
        }
    }

    fn controls() -> (Controls, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let c = Controls::new(dir.path().join("input.toml"));
        (c, dir)
    }

    /// What the game sees right now.
    fn game_pad(c: &Controls) -> fepor_runtime::si::PadState {
        c.state.pad(&c.cfg, c.active_key())
    }

    #[test]
    fn interactive_remap_saves_and_the_new_binding_drives_the_pad() {
        let (mut c, dir) = controls();
        c.device_added(info(7, "model-a"));
        c.toggle_remap(false);
        assert!(c
            .message
            .as_deref()
            .unwrap()
            .contains("press the input for A"));
        // action A takes the "y" button; a press needs its release before the next action is asked
        c.pad_input(7, "y", 1.0);
        c.pad_input(7, "y", 0.0);
        // inputs from the other device are ignored while remapping
        c.keyboard_input("KeyZ", 1.0);
        for n in 1..Action::ALL.len() {
            let source = format!("extra{n}");
            c.pad_input(7, &source, 1.0);
            c.pad_input(7, &source, 0.0);
        }
        assert_eq!(c.message.as_deref(), Some("Controls saved"));
        let saved = InputConfig::load_or_create(&dir.path().join("input.toml"));
        // the binding went to the profile of the pad, not to the shared bindings
        assert_eq!(saved.profiles["model-a"].gamepad.get("y"), Some(&Action::A));
        assert_eq!(saved.bindings.gamepad.get("a"), Some(&Action::A));
        assert_eq!(saved.bindings.keyboard.get("KeyZ"), Some(&Action::A));
        // after remapping the new binding presses A
        c.pad_input(7, "y", 1.0);
        assert_eq!(game_pad(&c).buttons & button::A, button::A);
    }

    #[test]
    fn a_held_analog_trigger_binds_one_action_until_it_is_released() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "model-a"));
        c.toggle_remap(false);
        // the trigger keeps reporting while held: A takes it, B and the rest must not
        for v in [0.7, 0.9, 1.0, 1.0, 0.95] {
            c.pad_input(1, "lefttrigger", v);
        }
        assert_eq!(c.gamepad_bindings().get("lefttrigger"), Some(&Action::A));
        assert!(
            c.message
                .as_deref()
                .unwrap()
                .contains("press the input for B"),
            "{:?}",
            c.message
        );
        // released, the next press goes to B
        c.pad_input(1, "lefttrigger", 0.0);
        c.pad_input(1, "righttrigger", 1.0);
        assert_eq!(c.gamepad_bindings().get("righttrigger"), Some(&Action::B));
        // axis jitter between 0.3 and 0.6 neither releases nor presses
        c.pad_input(1, "righttrigger", 0.5);
        c.pad_input(1, "righttrigger", 0.8);
        assert!(c
            .message
            .as_deref()
            .unwrap()
            .contains("press the input for X"));
    }

    #[test]
    fn a_pad_plugged_in_drives_the_game_and_unplugging_lets_go() {
        let (mut c, _dir) = controls();
        assert!(c.active_pad().is_none());
        c.device_added(info(1, "a"));
        assert_eq!(c.notice(), Some("Gamepad connected: Pad a (new profile)"));
        c.pad_input(1, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, button::A);
        c.device_removed(1);
        assert_eq!(c.notice(), Some("Gamepad disconnected: Pad a"));
        assert_eq!(game_pad(&c).buttons, 0, "a held button is let go");
        // late events of an unplugged pad do nothing; plugging it in again (new id, same model) finds the
        // profile it already has
        c.pad_input(1, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, 0);
        c.device_added(info(2, "a"));
        assert_eq!(c.notice(), Some("Gamepad connected: Pad a"));
        c.pad_input(2, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, button::A);
    }

    #[test]
    fn with_several_pads_the_one_plugged_in_or_pressed_last_drives_the_game() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        c.device_added(info(2, "b"));
        assert_eq!(c.active_pad().unwrap().id, 2, "the newcomer is active");
        // pad 1 is ignored until it is pressed; model b has "a" doing GameCube B
        c.select_pad(2);
        c.assign(false, "a", Action::B);
        c.pad_input(2, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, button::B);
        c.pad_input(2, "a", 0.0);
        c.pad_input(1, "a", 0.3);
        assert_eq!(c.active_pad().unwrap().id, 2);
        // pressing pad 1 takes over, with its own profile, and what pad 2 held is let go
        c.pad_input(2, "a", 1.0);
        c.pad_input(1, "a", 1.0);
        assert_eq!(c.active_pad().unwrap().id, 1);
        assert_eq!(game_pad(&c).buttons, button::A);
        c.pad_input(2, "a", 0.0);
        assert_eq!(game_pad(&c).buttons, button::A);
        // the keyboard always works
        c.keyboard_input("KeyX", 1.0);
        assert_eq!(game_pad(&c).buttons, button::A | button::B);
        // unplugging the active pad hands over to the one left
        c.device_removed(1);
        assert_eq!(c.active_pad().unwrap().id, 2);
        assert_eq!(game_pad(&c).buttons, button::B);
    }

    #[test]
    fn the_overlay_edits_the_profile_of_the_selected_pad_only() {
        let (mut c, dir) = controls();
        c.device_added(info(1, "a"));
        c.device_added(info(2, "b"));
        // without a pick, the active pad (the last plugged in)
        c.set_glyphs(GlyphSet::PlayStation);
        c.select_pad(1);
        assert_eq!(c.glyphs(), GlyphSet::GameCube);
        c.set_glyphs(GlyphSet::Xbox);
        c.reset_bindings();
        let saved = InputConfig::load_or_create(&dir.path().join("input.toml"));
        assert_eq!(saved.profiles["b"].glyphs, GlyphSet::PlayStation);
        assert_eq!(saved.profiles["a"].glyphs, GlyphSet::Xbox);
        // the icons the game draws follow the active pad
        assert_eq!(c.icon_source(Action::A).unwrap().0, GlyphSet::PlayStation);
    }

    #[test]
    fn profile_labels_are_short_and_numbered_for_unnamed_pads() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        assert_eq!(c.profile_label(1).unwrap().0, "Profile of this model");
        assert_eq!(c.profile_label(1).unwrap().1, "Profile: Pad a\nGUID a");
        c.device_added(info(2, "a"));
        assert_eq!(c.profile_label(2).unwrap().0, "Profile shared by 2 pads");
        // no name: the pad is called generically and its profile numbered in order of first plug
        let unnamed = |id, guid: &str| DeviceInfo {
            id,
            guid: guid.into(),
            name: "  ".into(),
        };
        c.device_added(unnamed(3, "x"));
        c.device_added(unnamed(4, "y"));
        assert_eq!(c.pads()[2].display_name(), "Unknown gamepad");
        assert_eq!(
            c.notice(),
            Some("Gamepad connected: Unknown gamepad (new profile)")
        );
        assert_eq!(c.profile_label(3).unwrap().0, "Profile 2");
        assert_eq!(c.profile_label(4).unwrap().0, "Profile 3");
        assert!(c.profile_label(99).is_none());
    }

    #[test]
    fn nothing_reaches_the_game_while_the_overlay_has_the_pads() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        c.pad_input(1, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, button::A);
        c.set_suspended(true);
        assert_eq!(game_pad(&c).buttons, 0);
        c.pad_input(1, "b", 1.0);
        assert_eq!(game_pad(&c).buttons, 0);
    }

    // ---- window focus (ADR 0075) ----

    fn unfocused() -> (Controls, tempfile::TempDir) {
        let (mut c, dir) = controls();
        c.device_added(info(1, "a"));
        c.set_window_focused(false);
        (c, dir)
    }

    #[test]
    fn a_window_that_never_reports_a_focus_gets_input_as_before() {
        // headless runs: no window, no focus event, nothing ignored
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        assert!(c.focus().focused() && !c.focus().blocked());
        c.pad_input(1, "a", 1.0);
        c.keyboard_input("KeyX", 1.0);
        assert_eq!(game_pad(&c).buttons & button::A, button::A);
    }

    #[test]
    fn an_unfocused_window_sees_a_neutral_pad_from_the_pad_and_the_keyboard() {
        let (mut c, _dir) = unfocused();
        c.pad_input(1, "a", 1.0);
        c.pad_input(1, "leftx+", 1.0);
        c.pad_input(1, "righttrigger", 1.0);
        c.keyboard_input("KeyZ", 1.0);
        c.keyboard_input("ArrowUp", 1.0);
        let p = game_pad(&c);
        assert_eq!(p.buttons, 0);
        assert_eq!(p.stick, fepor_runtime::si::PadState::default().stick);
        assert_eq!(p.triggers, (0, 0));
    }

    #[test]
    fn losing_the_focus_releases_what_was_held() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        c.pad_input(1, "a", 1.0);
        c.pad_input(1, "leftx+", 1.0);
        c.keyboard_input("KeyZ", 1.0);
        assert_ne!(game_pad(&c).buttons, 0);
        c.set_window_focused(false);
        let p = game_pad(&c);
        assert_eq!(p.buttons, 0);
        assert_eq!(p.stick, fepor_runtime::si::PadState::default().stick);
        // the key-up that never reaches an unfocused window leaves nothing stuck either
        c.set_window_focused(true);
        assert_eq!(game_pad(&c).buttons, 0);
    }

    #[test]
    fn a_button_held_when_the_window_regains_the_focus_waits_for_its_release() {
        let (mut c, _dir) = unfocused();
        c.pad_input(1, "a", 1.0);
        c.pad_input(1, "b", 1.0);
        c.pad_input(1, "b", 0.0);
        c.set_window_focused(true);
        // A is still held: it is not a new press...
        assert_eq!(game_pad(&c).buttons, 0);
        c.pad_input(1, "a", 1.0);
        assert_eq!(
            game_pad(&c).buttons,
            0,
            "the repeated report of a held input"
        );
        // ...until it is released and pressed again; the pad's b (the GameCube X), released while away, works at once
        c.pad_input(1, "a", 0.0);
        c.pad_input(1, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, button::A);
        c.pad_input(1, "b", 1.0);
        assert_eq!(game_pad(&c).buttons, button::A | button::X);
    }

    #[test]
    fn a_stick_resting_slightly_off_centre_counts_at_once_on_regain() {
        let (mut c, _dir) = unfocused();
        c.pad_input(1, "leftx+", 0.2);
        c.set_window_focused(true);
        let centred = fepor_runtime::si::PadState::default().stick;
        assert_ne!(game_pad(&c).stick, centred);
        // a stick pushed far stays ignored until it returns
        c.set_window_focused(false);
        c.pad_input(1, "lefty+", 1.0);
        c.set_window_focused(true);
        assert_eq!(
            game_pad(&c).stick.1,
            fepor_runtime::si::PadState::default().stick.1
        );
        c.pad_input(1, "lefty+", 0.1);
        c.pad_input(1, "lefty+", 1.0);
        assert_ne!(game_pad(&c).stick.1, centred.1);
    }

    #[test]
    fn with_the_setting_off_an_unfocused_window_plays_as_before() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        c.set_ignore_unfocused(false);
        c.set_window_focused(false);
        c.pad_input(1, "a", 1.0);
        c.keyboard_input("KeyX", 1.0);
        assert!(!c.focus().blocked());
        assert_eq!(game_pad(&c).buttons & button::A, button::A);
    }

    #[test]
    fn the_setting_applies_live_to_an_unfocused_window() {
        let (mut c, _dir) = unfocused();
        c.pad_input(1, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, 0);
        // turned off while away: the pad counts, the held button follows the regain rule
        c.set_ignore_unfocused(false);
        c.pad_input(1, "b", 1.0);
        assert_eq!(game_pad(&c).buttons, button::X);
        // turned on again: neutral at once
        c.set_ignore_unfocused(true);
        assert_eq!(game_pad(&c).buttons, 0);
    }

    #[test]
    fn a_pad_plugged_in_while_unfocused_is_noticed_but_its_input_is_ignored() {
        let (mut c, _dir) = unfocused();
        c.device_added(info(2, "b"));
        assert_eq!(c.pads().len(), 2);
        assert_eq!(c.notice(), Some("Gamepad connected: Pad b (new profile)"));
        c.pad_input(2, "a", 1.0);
        assert_eq!(game_pad(&c).buttons, 0);
        c.device_removed(2);
        assert_eq!(c.notice(), Some("Gamepad disconnected: Pad b"));
    }

    #[test]
    fn an_unfocused_window_does_not_take_part_in_a_remapping() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        c.toggle_remap(false);
        c.set_window_focused(false);
        let said = c.message.clone();
        c.pad_input(1, "y", 1.0);
        assert_eq!(c.message, said);
        c.set_window_focused(true);
        c.pad_input(1, "y", 0.0);
        c.pad_input(1, "y", 1.0);
        assert_ne!(c.message, said);
    }

    // ---- rumble and the finer settings (ticket #85) ----

    use crate::rumble::Want;

    fn want(c: &Controls) -> Want {
        c.rumble_link().want(true)
    }

    #[test]
    fn the_active_pad_and_its_strength_are_what_the_rumble_follows() {
        let (mut c, _dir) = controls();
        // keyboard only: no pad to vibrate
        assert_eq!(want(&c).pad, None);
        c.device_added(info(1, "a"));
        let w = want(&c);
        assert_eq!((w.pad, w.percent, w.game_ok, w.test_ok), (Some(1), 100, true, true));
        // a second pad plugged in takes over, and pressing the first takes it back
        c.device_added(info(2, "b"));
        assert_eq!(want(&c).pad, Some(2));
        c.pad_input(1, "a", 1.0);
        assert_eq!(want(&c).pad, Some(1));
        // unplugging the active pad: the other one, then none
        c.device_removed(1);
        assert_eq!(want(&c).pad, Some(2));
        c.device_removed(2);
        assert_eq!(want(&c).pad, None);
    }

    #[test]
    fn rumble_settings_are_per_profile_and_apply_to_the_pad_that_plays() {
        let (mut c, dir) = controls();
        c.device_added(info(1, "a"));
        c.device_added(info(2, "b"));
        // pad 2 plays the game; the overlay edits pad 1's profile
        c.select_pad(1);
        c.set_tuning(Tuning {
            rumble_strength: 0.4,
            ..c.tuning()
        });
        assert_eq!(want(&c).percent, 100, "the active pad's profile is untouched");
        c.select_pad(2);
        c.set_tuning(Tuning {
            rumble: false,
            ..c.tuning()
        });
        assert_eq!(want(&c).percent, 0, "off in the active pad's profile");
        c.pad_input(1, "a", 1.0);
        assert_eq!(want(&c).percent, 40, "pad 1 plays now, with its own strength");
        let saved = InputConfig::load_or_create(&dir.path().join("input.toml"));
        assert_eq!(saved.profiles["a"].tuning.rumble_strength, 0.4);
        assert!(!saved.profiles["b"].tuning.rumble);
        assert!(saved.tuning.is_default());
    }

    #[test]
    fn rumble_waits_for_the_focus_and_the_overlay() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        // the overlay opens: the game's rumble is muted, a test pulse still plays
        c.set_suspended(true);
        let w = want(&c);
        assert!(!w.game_ok && w.test_ok);
        c.set_suspended(false);
        assert!(want(&c).game_ok);
        // the focus is lost: nothing plays, and it comes back with the focus
        c.set_window_focused(false);
        let w = want(&c);
        assert!(!w.game_ok && !w.test_ok);
        c.set_window_focused(true);
        let w = want(&c);
        assert!(w.game_ok && w.test_ok);
        // with the setting off an unfocused window rumbles as it plays
        c.set_ignore_unfocused(false);
        c.set_window_focused(false);
        assert!(want(&c).game_ok);
        c.set_ignore_unfocused(true);
        assert!(!want(&c).game_ok);
    }

    #[test]
    fn the_test_button_vibrates_the_edited_pad_unless_there_is_nothing_to_vibrate() {
        let (mut c, _dir) = controls();
        assert!(!c.test_rumble(), "no pad");
        c.device_added(info(1, "a"));
        c.device_added(info(2, "b"));
        c.select_pad(1);
        c.set_tuning(Tuning {
            rumble_strength: 0.3,
            ..c.tuning()
        });
        assert!(c.test_rumble());
        let w = want(&c);
        assert_eq!((w.test_gen, w.test_pad, w.test_percent), (1, Some(1), 30));
        // the overlay is open when it is clicked: still plays
        c.set_suspended(true);
        assert!(c.test_rumble());
        assert_eq!(want(&c).test_gen, 2);
        // off: nothing
        c.set_tuning(Tuning {
            rumble: false,
            ..c.tuning()
        });
        assert!(!c.test_rumble());
        c.set_tuning(Tuning {
            rumble: true,
            ..c.tuning()
        });
        // no focus: nothing
        c.set_window_focused(false);
        assert!(!c.test_rumble());
        assert_eq!(want(&c).test_gen, 2);
    }

    #[test]
    fn a_changed_dead_zone_counts_at_once_for_a_held_stick() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "a"));
        c.pad_input(1, "leftx+", 0.3);
        let before = game_pad(&c).stick.0;
        assert!(before > 128);
        c.set_tuning(Tuning {
            deadzone_left: Some(0.5),
            ..c.tuning()
        });
        assert_eq!(game_pad(&c).stick.0, 128);
        assert_eq!(c.tuning().deadzone_left, Some(0.5));
    }

    fn press(c: &mut Controls, id: u32, source: &str) {
        c.pad_input(id, source, 1.0);
        c.pad_input(id, source, 0.0);
    }

    #[test]
    fn a_guided_setup_refuses_an_input_it_already_gave() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "m"));
        c.start_setup();
        press(&mut c, 1, "x");
        // "x" now does A in this run: B must not take it, and is still asked
        press(&mut c, 1, "x");
        let v = c.remap_view().unwrap();
        assert_eq!((v.action, v.index), (Action::B, 1));
        assert!(v.warning.unwrap().contains("already does A"));
        press(&mut c, 1, "y");
        let v = c.remap_view().unwrap();
        assert_eq!((v.action, v.index, v.warning), (Action::X, 2, None));
        assert_eq!(c.gamepad_bindings().get("x"), Some(&Action::A));
        assert_eq!(c.gamepad_bindings().get("y"), Some(&Action::B));
    }

    #[test]
    fn back_skips_and_guide_goes_back_in_a_guided_setup_and_neither_is_bound() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "m"));
        let before = c.gamepad_bindings().clone();
        c.start_setup();
        press(&mut c, 1, "back");
        assert_eq!(c.remap_view().unwrap().action, Action::B);
        press(&mut c, 1, "guide");
        assert_eq!(c.remap_view().unwrap().action, Action::A);
        // A is asked again and takes "y", which B (skipped, keeping its binding "x") never gave away
        press(&mut c, 1, "y");
        assert_eq!(c.remap_view().unwrap().action, Action::B);
        assert_eq!(c.gamepad_bindings().get("y"), Some(&Action::A));
        assert_eq!(c.gamepad_bindings().get("x"), before.get("x"));
        assert!(!c.gamepad_bindings().contains_key("back"));
        assert!(!c.gamepad_bindings().contains_key("guide"));
    }

    #[test]
    fn guide_held_stops_the_setup_and_keeps_what_was_done() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "m"));
        c.start_setup();
        press(&mut c, 1, "y");
        c.pad_input(1, "guide", 1.0);
        assert!(c.remap_view().is_some());
        c.guide_down = Some(Instant::now() - Duration::from_secs(2));
        c.tick();
        assert!(c.remap_view().is_none());
        assert!(!c.take_setup_done());
        c.pad_input(1, "guide", 0.0);
        assert_eq!(c.gamepad_bindings().get("y"), Some(&Action::A));
    }

    #[test]
    fn changing_one_button_gives_up_with_back_and_after_a_while() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "m"));
        let before = c.gamepad_bindings().clone();
        c.rebind(false, Action::Z);
        assert!(c.remap_view().unwrap().time_left.unwrap() > 0.9);
        press(&mut c, 1, "back");
        assert!(c.remap_view().is_none());
        c.rebind(false, Action::Z);
        c.remap.as_mut().unwrap().started = Instant::now() - Duration::from_secs(11);
        c.tick();
        assert!(c.remap_view().is_none());
        assert_eq!(c.gamepad_bindings(), &before);
    }

    #[test]
    fn a_guided_setup_that_runs_to_its_end_asks_for_its_summary_once() {
        let (mut c, _dir) = controls();
        c.device_added(info(1, "m"));
        c.start_setup();
        for n in 0..Action::ALL.len() {
            press(&mut c, 1, &format!("extra{n}"));
        }
        assert!(c.remap_view().is_none());
        assert!(c.take_setup_done());
        assert!(!c.take_setup_done());
    }
}
