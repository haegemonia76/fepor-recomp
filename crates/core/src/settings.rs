//! Player settings: video and audio options edited in the in-game overlay (ADR 0020) and kept in
//! `<data>/settings.toml`. Input bindings live in `input.toml` (crate `fepor-input`).
//!
//! A [`SettingsHandle`] is shared by the overlay (which edits), the renderer and the audio thread (which
//! read): readers compare `generation()` with the last value they saw to notice a change cheaply.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

pub use crate::speed::{Speed, SpeedAudio};

/// How the picture is made and fitted into the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Aspect {
    /// Letterboxed at the frame's own 4:3.
    #[default]
    Fit,
    /// Fills the window.
    Stretch,
    /// The 4:3 picture stretched into a 16:9 box.
    Wide16x9,
    /// The 4:3 picture stretched into a 21:9 box.
    Wide21x9,
    /// A real 16:9 picture: the 3D world is drawn wider (ADR 0087), the 2D interface stays 4:3.
    Widescreen16x9,
    /// A real 21:9 picture.
    Widescreen21x9,
    /// A real widescreen picture in the shape of the window (4:3 to 21:9).
    Auto,
}

impl Aspect {
    pub const ALL: [Aspect; 7] = [
        Aspect::Fit,
        Aspect::Widescreen16x9,
        Aspect::Widescreen21x9,
        Aspect::Auto,
        Aspect::Stretch,
        Aspect::Wide16x9,
        Aspect::Wide21x9,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Aspect::Fit => "Original 4:3",
            Aspect::Widescreen16x9 => "Widescreen 16:9",
            Aspect::Widescreen21x9 => "Widescreen 21:9",
            Aspect::Auto => "Auto (window)",
            Aspect::Stretch => "Fill the window",
            Aspect::Wide16x9 => "Stretched to 16:9",
            Aspect::Wide21x9 => "Stretched to 21:9",
        }
    }

    /// Whether the renderer makes a wider picture (the 3D world widened), as opposed to stretching the 4:3 one.
    pub fn is_widescreen(self) -> bool {
        matches!(
            self,
            Aspect::Widescreen16x9 | Aspect::Widescreen21x9 | Aspect::Auto
        )
    }

    /// The shape the window shows the renderer's picture in. A widescreen picture already has the wanted shape;
    /// with `widen` off (the per-scene fallback) the 4:3 picture is stretched to it instead.
    pub fn window_shape(self, widen: bool) -> Aspect {
        match (self, widen) {
            (Aspect::Widescreen16x9, false) => Aspect::Wide16x9,
            (Aspect::Widescreen21x9, false) => Aspect::Wide21x9,
            (Aspect::Auto, false) => Aspect::Stretch,
            (a, _) if a.is_widescreen() => Aspect::Fit,
            (a, _) => a,
        }
    }

    /// Parse the `FEPOR_ASPECT` environment syntax: `fit`, `stretch`, `16:9` and `21:9` (the 4:3 picture
    /// stretched), `wide:16:9`, `wide:21:9` and `auto` (a real widescreen picture).
    pub fn parse(s: &str) -> Option<Aspect> {
        match s {
            "" | "fit" => Some(Aspect::Fit),
            "stretch" => Some(Aspect::Stretch),
            "16:9" => Some(Aspect::Wide16x9),
            "21:9" => Some(Aspect::Wide21x9),
            "wide:16:9" => Some(Aspect::Widescreen16x9),
            "wide:21:9" => Some(Aspect::Widescreen21x9),
            "auto" => Some(Aspect::Auto),
            _ => None,
        }
    }
}

/// How much of the performance statistics is drawn over the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatsMode {
    #[default]
    Off,
    /// Just the frame rate.
    Fps,
    /// Frame times, CPU, GPU, audio and the rest.
    Full,
}

impl StatsMode {
    pub const ALL: [StatsMode; 3] = [StatsMode::Off, StatsMode::Fps, StatsMode::Full];

    pub fn label(self) -> &'static str {
        match self {
            StatsMode::Off => "Off",
            StatsMode::Fps => "Frame rate only",
            StatsMode::Full => "Full statistics",
        }
    }

    /// Off, frame rate, full, off...
    pub fn next(self) -> StatsMode {
        match self {
            StatsMode::Off => StatsMode::Fps,
            StatsMode::Fps => StatsMode::Full,
            StatsMode::Full => StatsMode::Off,
        }
    }
}

/// The phosphor mask of a CRT, drawn over the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mask {
    #[default]
    Off,
    /// Vertical red, green and blue stripes (aperture grille).
    Grille,
    /// Red, green and blue dots in staggered rows (shadow mask).
    Dots,
}

impl Mask {
    pub const ALL: [Mask; 3] = [Mask::Off, Mask::Grille, Mask::Dots];

    pub fn label(self) -> &'static str {
        match self {
            Mask::Off => "Off",
            Mask::Grille => "Stripes (aperture grille)",
            Mask::Dots => "Dots (shadow mask)",
        }
    }
}

/// Post-processing of the presented image (ADR 0039). The defaults leave the picture untouched.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    /// Darkness of the gaps between the game's scanlines, 0.0 (none) ..= 1.0 (black).
    pub scanlines: f32,
    /// Display gamma: above 1.0 brightens the mid-tones, below darkens them. 0.5..=2.0.
    pub gamma: f32,
    /// 0.0 (grey) ..= 2.0; 1.0 is the original colours.
    pub saturation: f32,
    /// 0.5 ..= 1.5; 1.0 is the original contrast.
    pub contrast: f32,
    /// -0.5 ..= 0.5; 0.0 is the original brightness.
    pub brightness: f32,
    pub mask: Mask,
    /// How strongly the mask darkens the two colours a sub-pixel does not show, 0.0 ..= 1.0.
    pub mask_strength: f32,
}

impl Default for Filters {
    fn default() -> Self {
        Filters {
            scanlines: 0.0,
            gamma: 1.0,
            saturation: 1.0,
            contrast: 1.0,
            brightness: 0.0,
            mask: Mask::Off,
            mask_strength: 0.5,
        }
    }
}

impl Filters {
    /// Whether the picture is shown exactly as the game drew it.
    pub fn is_identity(&self) -> bool {
        self.scanlines <= 0.0
            && self.gamma == 1.0
            && self.saturation == 1.0
            && self.contrast == 1.0
            && self.brightness == 0.0
            && (self.mask == Mask::Off || self.mask_strength <= 0.0)
    }

    pub fn clamp(&mut self) {
        let fix = |v: &mut f32, lo: f32, hi: f32, default: f32| {
            *v = if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                default
            };
        };
        fix(&mut self.scanlines, 0.0, 1.0, 0.0);
        fix(&mut self.gamma, 0.5, 2.0, 1.0);
        fix(&mut self.saturation, 0.0, 2.0, 1.0);
        fix(&mut self.contrast, 0.5, 1.5, 1.0);
        fix(&mut self.brightness, -0.5, 0.5, 0.0);
        fix(&mut self.mask_strength, 0.0, 1.0, 0.5);
    }
}

/// How far AMD FSR 1 upscales: the ratio of the output size to the internal render size (ADR 0042).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FsrQuality {
    /// No upscaling pass; the internal resolution setting applies.
    #[default]
    Off,
    /// 1.5x.
    Quality,
    /// 1.7x.
    Balanced,
    /// 2x.
    Performance,
    /// 3x.
    Ultra,
}

impl FsrQuality {
    pub const ALL: [FsrQuality; 5] = [
        FsrQuality::Off,
        FsrQuality::Quality,
        FsrQuality::Balanced,
        FsrQuality::Performance,
        FsrQuality::Ultra,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FsrQuality::Off => "Off",
            FsrQuality::Quality => "Quality (1.5x)",
            FsrQuality::Balanced => "Balanced (1.7x)",
            FsrQuality::Performance => "Performance (2x)",
            FsrQuality::Ultra => "Ultra performance (3x)",
        }
    }

    /// Output size over internal size (1.0 when off).
    pub fn ratio(self) -> f32 {
        match self {
            FsrQuality::Off => 1.0,
            FsrQuality::Quality => 1.5,
            FsrQuality::Balanced => 1.7,
            FsrQuality::Performance => 2.0,
            FsrQuality::Ultra => 3.0,
        }
    }
}

/// AMD FSR 1 spatial upscaling of the presented image (ADR 0042).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fsr {
    pub quality: FsrQuality,
    /// Strength of the sharpening that follows the upscale, 0.0 (weakest) ..= 1.0 (sharpest).
    pub sharpness: f32,
}

impl Default for Fsr {
    fn default() -> Self {
        Fsr {
            quality: FsrQuality::Off,
            sharpness: 0.9,
        }
    }
}

impl Fsr {
    pub fn is_on(&self) -> bool {
        self.quality != FsrQuality::Off
    }

    /// The internal resolution factor (over the GameCube's EFB height) that gives the chosen quality's
    /// ratio for an output `out_height` pixels tall, rounded to the whole factors the targets support.
    pub fn internal_scale(&self, out_height: u32, efb_height: u32) -> u32 {
        let wanted = out_height as f32 / self.quality.ratio() / efb_height as f32;
        (wanted.round() as u32).clamp(1, 4)
    }

    pub fn clamp(&mut self) {
        self.sharpness = if self.sharpness.is_finite() {
            self.sharpness.clamp(0.0, 1.0)
        } else {
            0.9
        };
    }
}

/// The frame rates the Video page offers above the game's own.
pub const FRAME_RATES: [u32; 9] = [120, 144, 165, 180, 240, 300, 360, 420, 480];

/// The rate the game draws at, from the measured one: 50 for a PAL game, else 60 (a measure taken while
/// fast-forwarding or at a load is not a rate).
pub fn game_rate(measured: f32) -> u32 {
    if (45.0..55.0).contains(&measured) {
        50
    } else {
        60
    }
}

/// The multiplier that shows at least `target` images a second when the game draws `game` frames a second
/// (1..=8): 120 fps is x2 at 60, 144 fps x3 (180 images; the display shows what it can).
pub fn multiplier_for(target: u32, game: u32) -> u32 {
    ((target as f32 / game.max(1) as f32 - 0.02).ceil() as u32).clamp(1, 8)
}

/// The `(frame rate, multiplier)` entries of the Video page's list for a game drawing `game` frames a second.
pub fn frame_rate_entries(game: u32) -> Vec<(u32, u32)> {
    std::iter::once(game)
        .chain(FRAME_RATES.into_iter().filter(|r| *r > game))
        .map(|r| (r, multiplier_for(r, game)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    /// Images shown per game frame (1 = as the game draws them; more are interpolated). 1..=8.
    pub frame_multiplier: u32,
    /// The frame rate the player picked on the Video page (0 = none): `frame_multiplier` is what reaches it
    /// (`multiplier_for`); kept because several rates share a multiplier (144, 165 and 180 fps are x3 at 60).
    pub frame_rate_target: u32,
    /// Internal resolution factor over the GameCube's 640x528. 1..=4.
    pub resolution: u32,
    pub aspect: Aspect,
    /// The per-scene fallback of the widescreen shapes: show the 4:3 picture stretched instead of the widened
    /// one, for a scene that does not look right. Not saved: it lasts until the player turns it off.
    #[serde(skip)]
    pub stretch_scene: bool,
    /// Deinterlace the game's movies (they are interlaced: moving edges comb). On by default.
    pub deinterlace_movies: bool,
    pub fullscreen: bool,
    /// Wait for the display's refresh (no tearing). Off presents at once: lower latency, tearing possible.
    pub vsync: bool,
    /// The performance statistics shown in a corner of the window (F2 cycles).
    pub stats: StatsMode,
    /// Size of the overlay's text and widgets: 0 follows the window height (1x at 720 pixels), otherwise a
    /// multiple of the display's scale factor.
    pub overlay_scale: f32,
    /// Scanlines, colour correction and mask applied to the presented image (not to the overlay).
    pub filters: Filters,
    /// FSR upscaling, applied before the filters; the overlay is never upscaled.
    pub fsr: Fsr,
}

impl Video {
    /// The images a second the player asked for when it still gives `frame_multiplier` (at 60 or 50 game
    /// frames a second), else 0: the renderer then spaces its images by it (144 fps = 2.4 images per game
    /// frame at 60), not by the whole multiplier (x3 = 180 images).
    pub fn interpolation_target(&self) -> u32 {
        let t = self.frame_rate_target;
        if t > 0 && [60, 50].iter().any(|g| multiplier_for(t, *g) == self.frame_multiplier) {
            t
        } else {
            0
        }
    }

    /// The entry of `frame_rate_entries(game)` to show: the player's pick while it still gives the multiplier,
    /// else the first entry with the multiplier (a file edited by hand, `FEPOR_FPS_MULT`), else the nearest.
    pub fn shown_frame_rate(&self, game: u32) -> u32 {
        let entries = frame_rate_entries(game);
        let m = self.frame_multiplier;
        if self.frame_rate_target != 0 && entries.contains(&(self.frame_rate_target, m)) {
            return self.frame_rate_target;
        }
        entries
            .iter()
            .min_by_key(|(_, e)| e.abs_diff(m))
            .map_or(game, |(r, _)| *r)
    }
}

impl Default for Video {
    fn default() -> Self {
        Video {
            frame_multiplier: 1,
            frame_rate_target: 0,
            resolution: 1,
            aspect: Aspect::Fit,
            stretch_scene: false,
            deinterlace_movies: true,
            fullscreen: false,
            vsync: true,
            stats: StatsMode::Off,
            overlay_scale: 0.0,
            filters: Filters::default(),
            fsr: Fsr::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    /// Master volume, 0.0..=1.0.
    pub volume: f32,
    /// Name of the playback device; `None` follows the system default.
    pub device: Option<String>,
    /// The sound while fast-forwarding or in slow motion.
    pub speed: SpeedAudio,
}

impl Default for Audio {
    fn default() -> Self {
        Audio {
            volume: 1.0,
            device: None,
            speed: SpeedAudio::Pitch,
        }
    }
}

/// The language of the game's text, windows and menus. The game reads it from the console's SRAM
/// (`OSGetLanguage`) when it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    English,
    German,
    French,
    Spanish,
    Italian,
}

impl Language {
    pub const ALL: [Language; 5] = [
        Language::English,
        Language::German,
        Language::French,
        Language::Spanish,
        Language::Italian,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::German => "Deutsch",
            Language::French => "Français",
            Language::Spanish => "Español",
            Language::Italian => "Italiano",
        }
    }

    /// The language the game of this disc runs in: only the European disc (fourth letter of the game id `P`) has
    /// one text set per language; the American and Japanese discs have a single set, and another SRAM language
    /// there has no text to select (and no `d_common.m` for the Cheats names), so they always get English (ADR 0072).
    pub fn for_game(self, game_id: &str) -> Language {
        if game_id.as_bytes().get(3) == Some(&b'P') {
            self
        } else {
            Language::English
        }
    }

    /// The value of the SRAM language byte (`OS_LANG_*`).
    pub fn sram_code(self) -> u8 {
        match self {
            Language::English => 0,
            Language::German => 1,
            Language::French => 2,
            Language::Spanish => 3,
            Language::Italian => 4,
        }
    }

    /// The ISO 639-1 code.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::German => "de",
            Language::French => "fr",
            Language::Spanish => "es",
            Language::Italian => "it",
        }
    }

    /// Parse the `FEPOR_LANG` environment syntax: the two-letter code or the English name.
    pub fn parse(s: &str) -> Option<Language> {
        Language::ALL
            .into_iter()
            .find(|l| s.eq_ignore_ascii_case(l.code()) || s.eq_ignore_ascii_case(&format!("{l:?}")))
    }
}

/// Screenshots and video recordings (ADR 0044).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capture {
    /// Draw the overlay (menu, statistics, messages) into screenshots and videos.
    pub overlay: bool,
}

/// Options of the game itself, applied when it starts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Game {
    pub language: Language,
    /// Backup copies of the memory card kept (ticket #37); 0 turns the backups off.
    pub card_backups: u32,
    /// The speed while the fast-forward key is held (ADR 0036).
    pub fast_forward: Speed,
    /// The speed while the slow-motion key is held.
    pub slow_motion: Speed,
}

impl Default for Game {
    fn default() -> Game {
        Game {
            language: Language::default(),
            card_backups: 5,
            fast_forward: Speed::X4,
            slow_motion: Speed::Half,
        }
    }
}

/// Discord rich presence (ADR 0045). Off unless the player turns it on: until then nothing is sent and no
/// socket is opened.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Presence {
    pub enabled: bool,
    /// The application id of the Discord application whose name and pictures are shown. Discord needs one
    /// to accept an activity; the repository ships none (see ADR 0045), so presence does nothing until it
    /// is set here.
    pub client_id: String,
}

/// Save states (ADR 0035).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct States {
    /// Keep a rewind buffer: a state every second, held while the rewind key is down. Costs memory and a
    /// few milliseconds each second, so it is off until asked for.
    pub rewind: bool,
    /// Seconds of play the rewind buffer keeps (10..=600), within `REWIND_MEMORY_MIB`.
    pub rewind_seconds: u32,
}

impl Default for States {
    fn default() -> Self {
        States {
            rewind: false,
            rewind_seconds: 60,
        }
    }
}

/// Input handling that is not about bindings (those live in `input.toml`, ADR 0016).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Input {
    /// While the game window has no focus, the game and the overlay see no keyboard, mouse or gamepad input
    /// (ADR 0075). Turn it off for a second monitor or a streaming setup. Does not affect runs without a
    /// window.
    pub ignore_when_unfocused: bool,
}

impl Default for Input {
    fn default() -> Self {
        Input {
            ignore_when_unfocused: true,
        }
    }
}

/// The look of the settings overlay (ADR 0020).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    /// Open (`true`) or closed (`false`) sections of the overlay's pages, by section id (`video.fsr`). A
    /// section the player never toggled is absent and starts as its page defines.
    pub sections: std::collections::BTreeMap<String, bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub video: Video,
    pub audio: Audio,
    pub game: Game,
    pub states: States,
    pub capture: Capture,
    pub presence: Presence,
    pub overlay: Overlay,
    pub input: Input,
    /// Developer tools in the overlay (the memory watcher, ADR 0048). `FEPOR_DEVELOPER=1` turns it on for a run.
    pub developer: bool,
}

impl Settings {
    /// Bring every value into its valid range.
    pub fn clamp(&mut self) {
        self.video.frame_multiplier = self.video.frame_multiplier.clamp(1, 8);
        self.video.frame_rate_target = self.video.frame_rate_target.min(1000);
        self.video.resolution = self.video.resolution.clamp(1, 4);
        self.video.overlay_scale = self.video.overlay_scale.clamp(0.0, 4.0);
        self.video.filters.clamp();
        self.video.fsr.clamp();
        self.audio.volume = self.audio.volume.clamp(0.0, 1.0);
        if !Speed::FAST.contains(&self.game.fast_forward) {
            self.game.fast_forward = Game::default().fast_forward;
        }
        if !Speed::SLOW.contains(&self.game.slow_motion) {
            self.game.slow_motion = Game::default().slow_motion;
        }
        self.states.rewind_seconds = self.states.rewind_seconds.clamp(10, 600);
        self.game.card_backups = self.game.card_backups.min(50);
    }

    /// Load `path`; the defaults when it does not exist or cannot be read.
    pub fn load(path: &Path) -> Settings {
        let mut s: Settings = match std::fs::read_to_string(path) {
            Ok(t) => toml::from_str(&t).unwrap_or_else(|e| {
                eprintln!("settings: {}: {e}; using the defaults", path.display());
                Settings::default()
            }),
            Err(_) => Settings::default(),
        };
        s.clamp();
        s
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(
            path,
            toml::to_string_pretty(self).map_err(std::io::Error::other)?,
        )
    }

    /// The environment overrides the debugging tools have always had (`FEPOR_FPS_MULT`, `FEPOR_RES`,
    /// `FEPOR_ASPECT`, `FEPOR_STATS`, `FEPOR_VSYNC=0|1`). They win over the file for this run and are not saved.
    pub fn with_env_overrides(mut self) -> Settings {
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u32>().ok());
        if std::env::var("FEPOR_DEVELOPER").is_ok_and(|v| v != "0") {
            self.developer = true;
        }
        if let Some(v) = std::env::var("FEPOR_STATS").ok() {
            self.video.stats = if v == "fps" {
                StatsMode::Fps
            } else {
                StatsMode::Full
            };
        }
        if let Some(n) = num("FEPOR_FPS_MULT") {
            self.video.frame_multiplier = n;
        }
        if let Some(n) = num("FEPOR_RES") {
            self.video.resolution = n;
        }
        if let Some(a) = std::env::var("FEPOR_ASPECT")
            .ok()
            .and_then(|v| Aspect::parse(&v))
        {
            self.video.aspect = a;
        }
        // the widescreen shapes' per-scene fallback (stretch the 4:3 picture), for a headless check
        if std::env::var("FEPOR_STRETCH_SCENE").is_ok_and(|v| v != "0") {
            self.video.stretch_scene = true;
        }
        if let Ok(v) = std::env::var("FEPOR_DEINTERLACE") {
            self.video.deinterlace_movies = v != "0";
        }
        if let Ok(v) = std::env::var("FEPOR_REWIND") {
            self.states.rewind = v != "0";
        }
        if let Ok(v) = std::env::var("FEPOR_VSYNC") {
            self.video.vsync = v != "0";
        }
        // started from the launcher's Big Picture mode: full screen, for this run
        if std::env::var("RECOMPLAUNCHER_MODE").is_ok_and(|m| m == "bigpicture") {
            self.video.fullscreen = true;
        }
        if let Some(l) = std::env::var("FEPOR_LANG")
            .ok()
            .and_then(|v| Language::parse(&v))
        {
            self.game.language = l;
        }
        self.clamp();
        self
    }
}

/// The settings file of a data folder.
pub fn path_in(data: &Path) -> PathBuf {
    data.join("settings.toml")
}

/// Copy into `file` every value that differs between `before` and `after`. A value that `after` lacks
/// (an `Option` set back to `None` is left out of the TOML) is removed from `file`.
fn apply_changes(file: &mut toml::Value, before: &toml::Value, after: &toml::Value) {
    let (Some(f), Some(b), Some(a)) = (file.as_table_mut(), before.as_table(), after.as_table())
    else {
        return;
    };
    for (k, av) in a {
        match (b.get(k), f.get_mut(k)) {
            (Some(bv), Some(fv)) if av.is_table() => apply_changes(fv, bv, av),
            (Some(bv), _) if bv == av => {}
            _ => {
                f.insert(k.clone(), av.clone());
            }
        }
    }
    for k in b.keys().filter(|k| !a.contains_key(*k)) {
        f.remove(k);
    }
}

/// Settings shared between the overlay (writer) and the renderer / audio thread (readers).
#[derive(Clone)]
pub struct SettingsHandle {
    inner: Arc<Mutex<Settings>>,
    /// The settings as the file holds them.
    file: Arc<Mutex<Settings>>,
    generation: Arc<AtomicU64>,
    path: Arc<PathBuf>,
}

impl SettingsHandle {
    pub fn new(settings: Settings, path: PathBuf) -> SettingsHandle {
        SettingsHandle::with_file(settings.clone(), settings, path)
    }

    /// `file` is what `path` holds, `effective` what this run uses (the file plus overrides).
    pub fn with_file(file: Settings, effective: Settings, path: PathBuf) -> SettingsHandle {
        SettingsHandle {
            inner: Arc::new(Mutex::new(effective)),
            file: Arc::new(Mutex::new(file)),
            generation: Arc::new(AtomicU64::new(1)),
            path: Arc::new(path),
        }
    }

    /// Loaded from `<data>/settings.toml` with the environment overrides applied (for this run only: they
    /// are not written back).
    pub fn load(data: &Path) -> SettingsHandle {
        let path = path_in(data);
        let file = Settings::load(&path);
        SettingsHandle::with_file(file.clone(), file.with_env_overrides(), path)
    }

    pub fn get(&self) -> Settings {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Bumped by every `update`: a reader that saw the previous value has something new to apply.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Edit the settings; saved to disk when the edit changed something.
    pub fn update(&self, edit: impl FnOnce(&mut Settings)) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = g.clone();
        edit(&mut g);
        g.clamp();
        if *g != before {
            // what the player changed goes into the file; what only an environment override set does not
            let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
            if let (Ok(mut f), Ok(b), Ok(a)) = (
                toml::Value::try_from(&*file),
                toml::Value::try_from(&before),
                toml::Value::try_from(&*g),
            ) {
                apply_changes(&mut f, &b, &a);
                if let Ok(s) = f.try_into::<Settings>() {
                    *file = s;
                }
            }
            let _ = file.save(&self.path);
            self.generation.fetch_add(1, Ordering::Release);
        }
    }
}

impl Default for SettingsHandle {
    /// Defaults, never written to disk (tests, tools).
    fn default() -> Self {
        SettingsHandle::new(Settings::default(), PathBuf::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rates_map_to_the_multiplier_that_reaches_them() {
        assert_eq!(multiplier_for(60, 60), 1);
        assert_eq!(multiplier_for(120, 60), 2);
        // 144 is not a multiple of 60: the next one up, 180 images a second
        assert_eq!(multiplier_for(144, 60), 3);
        assert_eq!(multiplier_for(180, 60), 3);
        assert_eq!(multiplier_for(480, 60), 8);
        // a PAL game: 120 is not a multiple of 50 either
        assert_eq!(multiplier_for(100, 50), 2);
        assert_eq!(multiplier_for(120, 50), 3);
        // never beyond the 8 the renderer takes
        assert_eq!(multiplier_for(480, 50), 8);
        assert_eq!(frame_rate_entries(60)[0], (60, 1));
        assert_eq!(frame_rate_entries(60)[2], (144, 3));
        assert_eq!(game_rate(59.9), 60);
        assert_eq!(game_rate(50.0), 50);
        assert_eq!(game_rate(240.0), 60);
        assert_eq!(game_rate(0.0), 60);
    }

    #[test]
    fn the_shown_frame_rate_is_the_pick_while_it_gives_the_multiplier() {
        let mut v = Video::default();
        v.frame_multiplier = 3;
        v.frame_rate_target = 180;
        assert_eq!(v.shown_frame_rate(60), 180);
        // another pick than the multiplier gives (the file was edited): the first entry with it
        v.frame_rate_target = 120;
        assert_eq!(v.shown_frame_rate(60), 144);
        v.frame_multiplier = 1;
        assert_eq!(v.shown_frame_rate(60), 60);
        // a multiplier no entry has at 50 fps: some entry of the list, the nearest
        v.frame_multiplier = 7;
        v.frame_rate_target = 0;
        let r = v.shown_frame_rate(50);
        assert!(frame_rate_entries(50).iter().any(|(f, _)| *f == r));
    }

    #[test]
    fn the_asked_rate_is_used_only_while_it_gives_the_multiplier() {
        let mut v = Video::default();
        v.frame_multiplier = 3;
        v.frame_rate_target = 144;
        assert_eq!(v.interpolation_target(), 144);
        // the multiplier was changed by hand or by FEPOR_FPS_MULT: the whole multiplier counts
        v.frame_multiplier = 4;
        assert_eq!(v.interpolation_target(), 0);
        v.frame_multiplier = 3;
        v.frame_rate_target = 0;
        assert_eq!(v.interpolation_target(), 0);
    }

    #[test]
    fn round_trips_and_clamps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let mut s = Settings::default();
        s.video.frame_multiplier = 3;
        s.video.aspect = Aspect::Wide16x9;
        s.video.filters.scanlines = 0.25;
        s.video.filters.mask = Mask::Dots;
        s.audio.volume = 0.4;
        s.game.language = Language::Italian;
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        std::fs::write(
            &path,
            "[video]\nframe_multiplier = 99\nresolution = 0\n[audio]\nvolume = 7.0\n",
        )
        .unwrap();
        let l = Settings::load(&path);
        assert_eq!(
            (l.video.frame_multiplier, l.video.resolution, l.audio.volume),
            (8, 1, 1.0)
        );
        assert!(Settings::default().video.filters.is_identity());
        std::fs::write(&path, "[video.filters]\ngamma = 9.0\nscanlines = -1.0\n").unwrap();
        let f = Settings::load(&path).video.filters;
        assert_eq!((f.gamma, f.scanlines), (2.0, 0.0));
        std::fs::write(
            &path,
            "[video.fsr]\nquality = \"balanced\"\nsharpness = 4.0\n",
        )
        .unwrap();
        let f = Settings::load(&path).video.fsr;
        assert_eq!((f.quality, f.sharpness), (FsrQuality::Balanced, 1.0));
        assert!(!Settings::default().video.fsr.is_on());
        let fsr = Fsr {
            quality: FsrQuality::Performance,
            ..Fsr::default()
        };
        assert_eq!(
            (
                fsr.internal_scale(1080, 528),
                fsr.internal_scale(2160, 528),
                fsr.internal_scale(100, 528)
            ),
            (1, 2, 1)
        );
    }

    #[test]
    fn aspect_choices_parse_and_map_to_the_window_shape() {
        assert_eq!(Aspect::parse("16:9"), Some(Aspect::Wide16x9));
        assert_eq!(Aspect::parse("wide:16:9"), Some(Aspect::Widescreen16x9));
        assert_eq!(Aspect::parse("wide:21:9"), Some(Aspect::Widescreen21x9));
        assert_eq!(Aspect::parse("auto"), Some(Aspect::Auto));
        assert_eq!(Aspect::parse("nonsense"), None);
        for a in Aspect::ALL {
            // the window shows a widened picture as it is; the stretched shapes stay what they are
            assert_eq!(a.is_widescreen(), a.window_shape(true) == Aspect::Fit && a != Aspect::Fit);
        }
        // the per-scene fallback stretches the 4:3 picture to the wanted shape instead
        assert_eq!(Aspect::Widescreen16x9.window_shape(false), Aspect::Wide16x9);
        assert_eq!(Aspect::Widescreen21x9.window_shape(false), Aspect::Wide21x9);
        assert_eq!(Aspect::Auto.window_shape(false), Aspect::Stretch);
        assert_eq!(Aspect::Fit.window_shape(false), Aspect::Fit);
        assert_eq!(Aspect::Wide16x9.window_shape(true), Aspect::Wide16x9);
    }

    #[test]
    fn widescreen_choice_is_saved_and_the_scene_fallback_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let mut s = Settings::default();
        s.video.aspect = Aspect::Auto;
        s.video.stretch_scene = true;
        s.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("aspect = \"auto\""), "{text}");
        assert!(!text.contains("stretch_scene"), "{text}");
        let l = Settings::load(&path);
        assert_eq!(l.video.aspect, Aspect::Auto);
        assert!(!l.video.stretch_scene);
        // a file from before the widescreen shapes still reads
        std::fs::write(&path, "[video]\naspect = \"wide21x9\"\n").unwrap();
        assert_eq!(Settings::load(&path).video.aspect, Aspect::Wide21x9);
    }

    #[test]
    fn only_the_european_disc_follows_the_language_setting() {
        assert_eq!(Language::German.for_game("GFEP01"), Language::German);
        assert_eq!(Language::German.for_game("GFEE01"), Language::English);
        assert_eq!(Language::French.for_game("GFEJ01"), Language::English);
        assert_eq!(Language::French.for_game(""), Language::English);
    }

    #[test]
    fn language_codes_and_names_parse_and_map_to_distinct_sram_values() {
        assert_eq!(Language::parse("de"), Some(Language::German));
        assert_eq!(Language::parse("French"), Some(Language::French));
        assert_eq!(Language::parse("xx"), None);
        let mut codes: Vec<u8> = Language::ALL.iter().map(|l| l.sram_code()).collect();
        codes.dedup();
        assert_eq!(codes.len(), Language::ALL.len());
        for l in Language::ALL {
            assert_eq!(Language::parse(l.code()), Some(l));
        }
    }

    #[test]
    fn handle_bumps_generation_only_on_change_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let h = SettingsHandle::new(Settings::default(), path.clone());
        let g0 = h.generation();
        h.update(|_| {});
        assert_eq!(h.generation(), g0);
        h.update(|s| s.video.resolution = 3);
        assert_eq!(h.generation(), g0 + 1);
        assert_eq!(Settings::load(&path).video.resolution, 3);
    }

    #[test]
    fn going_back_to_the_system_audio_device_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let h = SettingsHandle::new(Settings::default(), path.clone());
        h.update(|s| s.audio.device = Some("Soundbar".into()));
        assert_eq!(
            Settings::load(&path).audio.device.as_deref(),
            Some("Soundbar")
        );
        h.update(|s| s.audio.device = None);
        assert_eq!(Settings::load(&path).audio.device, None);
    }

    #[test]
    fn values_forced_for_one_run_are_not_written_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let file = Settings::default();
        let mut forced = file.clone();
        forced.video.fullscreen = true;
        forced.video.frame_multiplier = 4;
        let h = SettingsHandle::with_file(file, forced, path.clone());
        h.update(|s| s.audio.volume = 0.5);
        let saved = Settings::load(&path);
        assert_eq!(saved.audio.volume, 0.5);
        assert!(!saved.video.fullscreen);
        assert_eq!(saved.video.frame_multiplier, 1);
        // the run itself keeps what was forced
        assert!(h.get().video.fullscreen);
        // a change the player makes to a forced value does reach the file
        h.update(|s| s.video.frame_multiplier = 2);
        assert_eq!(Settings::load(&path).video.frame_multiplier, 2);
    }

    #[test]
    fn overlay_sections_survive_a_restart_and_a_missing_table_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let h = SettingsHandle::new(Settings::default(), path.clone());
        h.update(|s| {
            s.overlay.sections.insert("video.fsr".into(), true);
            s.overlay.sections.insert("video.picture".into(), false);
        });
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[overlay.sections]"), "{text}");
        let again = SettingsHandle::load(dir.path());
        let sections = again.get().overlay.sections;
        assert_eq!(sections.get("video.fsr"), Some(&true));
        assert_eq!(sections.get("video.picture"), Some(&false));
        // a file from before the table existed loads with no section remembered
        std::fs::write(&path, "[audio]\nvolume = 0.5\n").unwrap();
        assert!(Settings::load(&path).overlay.sections.is_empty());
    }

    #[test]
    fn input_ignored_when_unfocused_by_default_and_read_from_the_file() {
        assert!(Settings::default().input.ignore_when_unfocused);
        let off: Settings = toml::from_str("[input]\nignore_when_unfocused = false\n").unwrap();
        assert!(!off.input.ignore_when_unfocused);
        let none: Settings = toml::from_str("").unwrap();
        assert!(none.input.ignore_when_unfocused);
    }
}
