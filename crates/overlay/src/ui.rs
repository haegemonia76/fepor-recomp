//! The settings pages.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use egui::{Color32, RichText};
use fepor_core::memcard;
use fepor_core::settings::Aspect;
use fepor_input::{Action, Gate, GlyphSet};

use crate::layout::{self, Focus, Group, Kind, Page};
use crate::shared::Shared;

/// What the card page knows about the card image (re-read every couple of seconds while shown).
struct CardView {
    read_at: Instant,
    result: Result<(memcard::CardInfo, Vec<(String, usize)>), String>,
    backups: Vec<memcard::Backup>,
}

/// A tab or a pill that was drawn.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Hit {
    Group(Group),
    Page(Page),
    #[cfg(test)]
    Section(String),
}

pub struct UiState {
    pub page: Page,
    card: Option<CardView>,
    card_message: String,
    memory: crate::memory::MemoryView,
    /// What had the focus at the end of the last frame (the arrow keys mean something else on the tab rows).
    focus: Focus,
    /// Where to put the focus on the next frame: after the player stepped to another group or page.
    want_focus: Option<Focus>,
    /// Steps of the arrow keys on the tab rows, taken from the events before egui moves its focus with them.
    key_group_step: i32,
    key_page_step: i32,
    /// The page last shown in each group, which the group's tab opens again.
    last_page: std::collections::HashMap<Group, Page>,
    /// Where the tabs and pills were drawn on the last frame (the tests click there).
    hits: Vec<(Hit, egui::Rect)>,
    /// The widgets of those tabs and pills, which the Up key goes back to.
    tab_ids: Vec<(Hit, egui::Id)>,
    /// The file chooser, while the player has it open.
    picker: Option<Receiver<Vec<PathBuf>>>,
    /// The chooser of a whole Dolphin card.
    raw_picker: Option<Receiver<Option<PathBuf>>>,
    /// Saves waiting in the imports folder, re-read every couple of seconds.
    pending: Vec<String>,
    pending_at: Option<Instant>,
    /// The INI chooser of the cheats page, and what came of the last import.
    cheat_picker: Option<Receiver<Option<PathBuf>>>,
    cheat_message: Option<Result<String, String>>,
    /// The amount typed for each add/set cheat (by key).
    cheat_amounts: std::collections::HashMap<String, String>,
    /// When each Apply was clicked (by input key), for the short highlight of the new value.
    cheat_flash: std::collections::HashMap<String, Instant>,
    buttons: crate::buttons::ButtonsView,
    /// The widget that had the focus when no drop-down list was open (where the focus goes back to).
    last_focus: Option<egui::Id>,
    mods: crate::mods::ModsView,
}

impl UiState {
    /// Scripted memory-page steps run whether or not the page (or the overlay) is shown.
    pub fn memory_tick(&mut self, shared: &Shared) {
        self.memory.tick(shared);
    }

    pub fn memory_live(&self) -> bool {
        self.memory.live()
    }

    /// Run one frame of the overlay in `ctx`. The arrow keys that mean "another page" or "another group" are
    /// taken out of the events first: egui would use them to move its focus.
    pub fn run(
        &mut self,
        ctx: &egui::Context,
        mut raw: egui::RawInput,
        shared: &Shared,
        open: bool,
        stats: fepor_core::settings::StatsMode,
    ) -> egui::FullOutput {
        let mut vertical = 0;
        // Up and Down are ours (a slider's number box or a field would use them for its value); only an
        // open drop-down list keeps them for its entries
        if open && !egui::Popup::is_any_open(ctx) {
            vertical = take_vertical(&mut raw.events);
        }
        if open {
            self.take_tab_keys(&mut raw.events);
        }
        if vertical != 0 {
            if self.focus == Focus::None {
                // nothing is focused (the menu just opened): the first Up or Down lands on the page pills
                // (the group's tab when it has no pills), from where the pad and the keyboard go on
                self.want_focus = Some(Focus::Page);
            } else {
                self.step_vertically(ctx, vertical);
            }
        }
        // a field (or a number box) keeps Left / Right for its caret, which a pad has no use for: with the pad
        // they go to the next widget of the row, as they do from a button
        if open && self.focus == Focus::Other && shared.last_input() == crate::shared::Input::Pad {
            let text_like = ctx.memory(|m| m.focused()).is_some_and(|f| {
                focusable(ctx).iter().any(|(id, _, s)| *id == f && s.senses_click() && s.senses_drag())
            });
            if text_like {
                let step = take_sideways(&mut raw.events);
                if let Some(from) = ctx.memory(|m| m.focused()).filter(|_| step != 0) {
                    if let Some(id) = row_neighbour(&focusable(ctx), from, step) {
                        ctx.memory_mut(|m| m.request_focus(id));
                    }
                }
            }
        }
        let sideways = if open { sideways_step(&raw.events) } else { 0 };
        let before = ctx.memory(|m| m.focused());
        let list_was_open = egui::Popup::is_any_open(ctx);
        let out = ctx.run_ui(raw, |root| show(root, self, shared, open, stats));
        if sideways != 0 {
            self.keep_to_the_row(ctx, sideways, before);
        }
        // a drop-down list that closed took the focus with it (its entries had it): back to the button the
        // list belongs to, so that the pad goes on from there instead of from the top of the page
        if !egui::Popup::is_any_open(ctx) {
            if list_was_open {
                if let Some(id) = self.last_focus {
                    ctx.memory_mut(|m| m.request_focus(id));
                    ctx.request_repaint();
                }
            }
            if let Some(f) = ctx.memory(|m| m.focused()) {
                self.last_focus = Some(f);
            }
        }
        out
    }

    /// Left (-1) / Right (+1) that egui turned into a move of the focus stay in the row: its cone search may
    /// prefer a widget one row down that is nearer across (the last radio button of a row, a field below it).
    fn keep_to_the_row(&mut self, ctx: &egui::Context, step: i32, before: Option<egui::Id>) {
        let (Some(from), Some(now)) = (before, ctx.memory(|m| m.focused())) else { return };
        if from == now {
            // a slider or a field took the key
            return;
        }
        let widgets = focusable(ctx);
        let rect = |id| widgets.iter().find(|(i, _, _)| *i == id).map(|(_, r, _)| *r);
        let (Some(here), Some(landed)) = (rect(from), rect(now)) else { return };
        if in_row(&here, &landed) {
            return;
        }
        if let Some(id) = row_neighbour(&widgets, from, step) {
            ctx.memory_mut(|m| m.request_focus(id));
            ctx.request_repaint();
        }
    }

    /// Up (-1) / Down (+1): the focus goes to the nearest row above or below, to the widget in it nearest
    /// across. (egui's own search only looks into a 90 degree cone: from the Quit tab at the right edge it
    /// never finds the button at the left.) The tab row means the tab of the group being shown, the pill
    /// row the pill of the page.
    fn step_vertically(&mut self, ctx: &egui::Context, step: i32) {
        let Some(from) = ctx.memory(|m| m.focused()) else { return };
        let widgets: Vec<(egui::Id, egui::Rect)> = focusable(ctx).into_iter().map(|(id, r, _)| (id, r)).collect();
        let Some(&(_, here)) = widgets.iter().find(|(id, _)| *id == from) else { return };
        let gap = |r: &egui::Rect| (r.center().y - here.center().y) * step as f32;
        let ahead: Vec<_> = widgets.iter().filter(|(id, r)| *id != from && gap(r) > 0.5).collect();
        let Some(nearest) = ahead.iter().map(|(_, r)| gap(r)).min_by(f32::total_cmp) else { return };
        let Some(&&(mut target, _)) = ahead
            .iter()
            .filter(|(_, r)| gap(r) <= nearest + 6.0)
            .min_by(|(_, a), (_, b)| {
                let across = |r: &egui::Rect| (r.center().x - here.center().x).abs();
                across(a).total_cmp(&across(b))
            })
        else {
            return;
        };
        if let Some((hit, _)) = self.tab_ids.iter().find(|(_, id)| *id == target) {
            let groups = matches!(hit, Hit::Group(_));
            let shown = |h: &Hit| if groups { *h == Hit::Group(self.page.group()) } else { *h == Hit::Page(self.page) };
            if let Some((_, id)) = self.tab_ids.iter().find(|(h, _)| shown(h)) {
                target = *id;
            }
        }
        ctx.memory_mut(|m| m.request_focus(target));
    }

    /// Left / Right with the focus on the group tabs change the group, on the page pills (or nowhere) the
    /// page; anywhere else they belong to the widget (a slider, a field).
    fn take_tab_keys(&mut self, events: &mut Vec<egui::Event>) {
        if !matches!(self.focus, Focus::Group | Focus::Page | Focus::None) {
            return;
        }
        let mut step = 0;
        events.retain(|e| match e {
            egui::Event::Key {
                key: key @ (egui::Key::ArrowLeft | egui::Key::ArrowRight),
                pressed,
                modifiers,
                ..
            } if modifiers.is_none() => {
                if *pressed {
                    step += if *key == egui::Key::ArrowLeft { -1 } else { 1 };
                }
                false
            }
            _ => true,
        });
        if self.focus == Focus::Group {
            self.key_group_step += step;
        } else {
            self.key_page_step += step;
        }
    }

    /// Show page `page`; the group's tab remembers it.
    pub fn select(&mut self, page: Page) {
        self.page = page;
        self.last_page.insert(page.group(), page);
    }

    pub fn new(page: Page) -> UiState {
        let mut st = UiState {
            page,
            card: None,
            card_message: String::new(),
            memory: crate::memory::MemoryView::new(),
            focus: Focus::None,
            want_focus: None,
            key_group_step: 0,
            key_page_step: 0,
            last_page: Default::default(),
            hits: Vec::new(),
            tab_ids: Vec::new(),
            picker: None,
            raw_picker: None,
            pending: Vec::new(),
            pending_at: None,
            cheat_picker: None,
            cheat_message: None,
            cheat_amounts: Default::default(),
            cheat_flash: Default::default(),
            buttons: Default::default(),
            last_focus: None,
            mods: crate::mods::ModsView::default(),
        };
        st.select(page);
        st
    }
}

/// The widgets that take focus, as the last frame drew them.
fn focusable(ctx: &egui::Context) -> Vec<(egui::Id, egui::Rect, egui::Sense)> {
    ctx.viewport(|v| {
        v.prev_pass
            .widgets
            .layers()
            .flat_map(|(_, rects)| rects)
            .filter(|w| w.enabled && w.visible && w.sense.is_focusable())
            .map(|w| (w.id, w.rect, w.sense))
            .collect()
    })
}

fn in_row(a: &egui::Rect, b: &egui::Rect) -> bool {
    (a.center().y - b.center().y).abs() <= 6.0
}

/// The widget of the same row nearest to `from` on its left (`step` -1) or right (+1).
fn row_neighbour(widgets: &[(egui::Id, egui::Rect, egui::Sense)], from: egui::Id, step: i32) -> Option<egui::Id> {
    let here = widgets.iter().find(|(id, _, _)| *id == from)?.1;
    widgets
        .iter()
        .filter(|(id, r, _)| *id != from && in_row(&here, r) && (r.center().x - here.center().x) * step as f32 > 0.5)
        .min_by(|(_, a, _), (_, b, _)| {
            let d = |r: &egui::Rect| (r.center().x - here.center().x).abs();
            d(a).total_cmp(&d(b))
        })
        .map(|(id, _, _)| *id)
}

/// Take the Left and Right keys out of `events`; the direction of the last press, 0 for none.
fn take_sideways(events: &mut Vec<egui::Event>) -> i32 {
    let mut step = 0;
    events.retain(|e| match e {
        egui::Event::Key { key: key @ (egui::Key::ArrowLeft | egui::Key::ArrowRight), pressed, modifiers, .. }
            if modifiers.is_none() =>
        {
            if *pressed {
                step = if *key == egui::Key::ArrowLeft { -1 } else { 1 };
            }
            false
        }
        _ => true,
    });
    step
}

/// The last Left (-1) or Right (+1) press of the events, 0 for none.
fn sideways_step(events: &[egui::Event]) -> i32 {
    events
        .iter()
        .filter_map(|e| match e {
            egui::Event::Key { key, pressed: true, modifiers, .. } if modifiers.is_none() => match key {
                egui::Key::ArrowLeft => Some(-1),
                egui::Key::ArrowRight => Some(1),
                _ => None,
            },
            _ => None,
        })
        .next_back()
        .unwrap_or(0)
}

/// Take the Up and Down keys out of `events`; the direction of the last press (-1 up, +1 down), 0 for none.
fn take_vertical(events: &mut Vec<egui::Event>) -> i32 {
    let mut step = 0;
    events.retain(|e| match e {
        egui::Event::Key { key: key @ (egui::Key::ArrowUp | egui::Key::ArrowDown), pressed, modifiers, .. }
            if modifiers.is_none() =>
        {
            if *pressed {
                step = if *key == egui::Key::ArrowUp { -1 } else { 1 };
            }
            false
        }
        _ => true,
    });
    step
}

/// Quit page: one button, no confirmation.
fn quit(ui: &mut egui::Ui, shared: &Shared) {
    layout::note(ui, "Leave the game and close the window.");
    let button = egui::Button::new(RichText::new("Quit the game").color(crate::theme::ERROR))
        .stroke(egui::Stroke::new(1.5, crate::theme::ERROR));
    if ui.add(button).clicked() {
        shared.quit();
    }
}

const ACCENT: Color32 = crate::theme::GOLD;

fn read_card(path: &std::path::Path) -> Result<(memcard::CardInfo, Vec<(String, usize)>), String> {
    let image = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let info = memcard::inspect(&image)?;
    let saves = if info.formatted {
        memcard::list(&image)?
    } else {
        Vec::new()
    };
    Ok((info, saves))
}

/// One frame of UI: the settings panel when `open`, the statistics corner per `stats`.
pub fn show(
    root: &mut egui::Ui,
    st: &mut UiState,
    shared: &Shared,
    open: bool,
    stats: fepor_core::settings::StatsMode,
) {
    use fepor_core::settings::StatsMode;
    // the guest thread publishes memory copies only while the page is shown
    shared
        .memory
        .set_active((open && st.page == Page::Memory) || st.memory.live());
    // the statistics go first so that the settings panel, painted after, covers them
    if stats != StatsMode::Off {
        stats_hud(root, &shared.stats(), stats == StatsMode::Full);
    }
    toast(root);
    capture_hud(root, &shared.capture);
    if open {
        settings_panel(root, st, shared);
    } else {
        st.buttons.summary = false;
    }
    if let Some(text) = shared.unverified_notice() {
        let width = (root.max_rect().width() - 40.0).clamp(200.0, 760.0);
        egui::Area::new(egui::Id::unique("unverified notice"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -48.0))
            .interactable(false)
            .show(root.ctx(), |ui| {
                egui::Frame::new()
                    .fill(crate::theme::BAR.gamma_multiply(0.95))
                    .stroke(egui::Stroke::new(1.0, crate::theme::WARN))
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(width);
                        ui.add(egui::Label::new(RichText::new(text).color(crate::theme::WARN)).wrap());
                    });
            });
    }
    if let Some(text) = shared.notice() {
        egui::Area::new(egui::Id::unique("pad notice"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 10.0))
            .interactable(false)
            .show(root.ctx(), |ui| {
                egui::Frame::new()
                    .fill(crate::theme::BAR.gamma_multiply(0.92))
                    .stroke(egui::Stroke::new(1.0, crate::theme::GOLD))
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.label(RichText::new(text).color(Color32::WHITE));
                    });
            });
    }
}

/// Whether the recording indicator or a capture message is on screen.
pub fn capture_hud_shown(capture: &fepor_core::capture::Capture) -> bool {
    capture.is_recording() || capture.toast().is_some()
}

/// The recording indicator and the last capture message, in the top-right corner.
fn capture_hud(root: &mut egui::Ui, capture: &fepor_core::capture::Capture) {
    let mut lines = Vec::new();
    if let Some(s) = capture.recording_secs() {
        lines.push((BAD, format!("REC {}:{:02}", s / 60, s % 60)));
    }
    if let Some(t) = capture.toast() {
        lines.push((Color32::WHITE, t));
    }
    if lines.is_empty() {
        return;
    }
    let screen = root.max_rect();
    let rect = egui::Rect::from_min_size(
        egui::pos2(screen.left() + 6.0, screen.bottom() - 60.0),
        egui::vec2((screen.width() - 12.0).max(100.0), 54.0),
    );
    let ui = &mut root.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::bottom_up(egui::Align::Min)),
    );
    for (color, text) in lines.into_iter().rev() {
        egui::Frame::new()
            .fill(crate::theme::BAR.gamma_multiply(0.85))
            .stroke(egui::Stroke::new(1.0, crate::theme::GOLD_DARK))
            .corner_radius(4.0)
            .inner_margin(4.0)
            .show(ui, |ui| {
                ui.label(RichText::new(text).small().color(color));
            });
    }
}

/// The save state line ("Saved slot 2"), at the bottom left for a few seconds.
fn toast(root: &mut egui::Ui) {
    let Some(text) = fepor_core::states::message() else {
        return;
    };
    let r = root.max_rect();
    let rect = egui::Rect::from_min_size(
        egui::pos2(r.left() + 8.0, r.bottom() - 40.0),
        egui::vec2(520.0, 32.0),
    );
    let ui = &mut root.new_child(egui::UiBuilder::new().max_rect(rect));
    egui::Frame::new()
        .fill(crate::theme::BAR.gamma_multiply(0.9))
        .stroke(egui::Stroke::new(1.0, crate::theme::GOLD_DARK))
        .corner_radius(4.0)
        .inner_margin(6.0)
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(Color32::WHITE));
        });
}

const GOOD: Color32 = Color32::from_rgb(110, 220, 120);
const WARN: Color32 = Color32::from_rgb(240, 200, 70);
const BAD: Color32 = Color32::from_rgb(240, 90, 80);

/// "x4", "x0.5", "uncapped".
fn speed_text(factor: f32) -> String {
    if fepor_core::speed::is_uncapped() {
        format!("uncapped (x{factor:.1})")
    } else {
        format!("x{factor}")
    }
}

fn stats_hud(root: &mut egui::Ui, s: &crate::stats::StatsSnapshot, full: bool) {
    use egui::RichText as T;
    let line = |ui: &mut egui::Ui, color: Color32, text: String| {
        ui.label(T::new(text).monospace().small().color(color));
    };
    {
        // drawn into the root layer before the settings panel, which is painted over it
        let rect = egui::Rect::from_min_size(egui::pos2(6.0, 6.0), egui::vec2(520.0, 700.0));
        let ui = &mut root.new_child(egui::UiBuilder::new().max_rect(rect));
        egui::Frame::new()
            .fill(crate::theme::BAR.gamma_multiply(0.85))
            .stroke(egui::Stroke::new(1.0, crate::theme::GOLD_DARK))
            .corner_radius(4.0)
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if !full {
                    let speed = fepor_core::speed::factor();
                    // faster than real time the renderer shows at most an image every 8 ms (ADR 0036) and
                    // does not interpolate: the game's own rate is the number that means something
                    let fps = if s.shown_fps > 0.0 && speed <= 1.0 {
                        s.shown_fps
                    } else {
                        s.guest_fps
                    };
                    if speed == 1.0 {
                        line(ui, Color32::WHITE, format!("{fps:.0} fps"));
                    } else {
                        line(
                            ui,
                            Color32::WHITE,
                            format!("{fps:.0} fps  {}", speed_text(speed)),
                        );
                    }
                    return;
                }
                line(
                    ui,
                    Color32::WHITE,
                    format!(
                        "Game {:5.1} fps   shown {:5.1}/s   display {:.0} Hz",
                        s.guest_fps, s.shown_fps, s.display_hz
                    ),
                );
                let speed = fepor_core::speed::factor();
                if speed != 1.0 {
                    line(ui, GOOD, format!("Speed {}", speed_text(speed)));
                }
                if let Some((avg, p99, worst)) = s.frame_summary() {
                    let color = if worst > avg * 2.0 { WARN } else { GOOD };
                    line(
                        ui,
                        color,
                        format!("Frame avg {avg:5.1} ms  p99 {p99:5.1}  worst {worst:5.1}"),
                    );
                    let (resp, painter) =
                        ui.allocate_painter(egui::vec2(260.0, 34.0), egui::Sense::hover());
                    let rect = resp.rect;
                    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(120));
                    let top = (avg * 3.0).max(20.0);
                    let w = rect.width() / s.frame_ms.len().max(1) as f32;
                    for (i, ms) in s.frame_ms.iter().enumerate() {
                        let h = (ms / top).min(1.0) * rect.height();
                        let c = if *ms > avg * 2.0 {
                            BAD
                        } else if *ms > avg * 1.3 {
                            WARN
                        } else {
                            GOOD
                        };
                        let x = rect.left() + i as f32 * w;
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(x, rect.bottom() - h),
                                egui::pos2(x + w.max(1.0) - 0.5, rect.bottom()),
                            ),
                            0.0,
                            c,
                        );
                    }
                }
                let budget = |ms: f32| {
                    if ms > 800.0 {
                        BAD
                    } else if ms > 500.0 {
                        WARN
                    } else {
                        GOOD
                    }
                };
                line(
                    ui,
                    budget(s.draw_ms_per_s + s.interp_ms_per_s),
                    format!(
                        "Guest thread: draw {:4.0} ms/s, interp {:3.0} ms/s",
                        s.draw_ms_per_s, s.interp_ms_per_s
                    ),
                );
                line(
                    ui,
                    Color32::WHITE,
                    format!(
                        "Draws/frame {}   target {}x{}",
                        s.draws_per_frame, s.target.0, s.target.1
                    ),
                );
                match (s.cpu_process, s.rss_mib) {
                    (Some(cpu), Some(rss)) => line(
                        ui,
                        Color32::WHITE,
                        format!("CPU process {cpu:4.0} %   memory {rss:.0} MiB"),
                    ),
                    _ => line(
                        ui,
                        Color32::GRAY,
                        "CPU: not available on this system".into(),
                    ),
                }
                for t in s.threads.iter().take(5) {
                    let color = if t.percent > 90.0 {
                        WARN
                    } else {
                        Color32::LIGHT_GRAY
                    };
                    line(ui, color, format!("  {:<14}{:4.0} %", t.name, t.percent));
                }
                let gpu = match s.gpu_busy {
                    Some(b) => {
                        format!("GPU busy {b:3.0} %   latency {:.1} ms", s.gpu_latency_ms)
                    }
                    None => format!(
                        "GPU latency {:.1} ms (utilisation not available)",
                        s.gpu_latency_ms
                    ),
                };
                line(
                    ui,
                    if s.gpu_busy.is_some_and(|b| b > 95.0) {
                        WARN
                    } else {
                        Color32::WHITE
                    },
                    gpu,
                );
                if let Some(ms) = s.scaling_gpu_ms {
                    line(
                        ui,
                        Color32::WHITE,
                        format!("Scaling pass {ms:.2} ms on the GPU (FSR, filters)"),
                    );
                }
                line(
                    ui,
                    Color32::GRAY,
                    format!("  {} ({})", s.gpu_name, s.backend),
                );
                let audio = |v: f32| {
                    if v >= 195.0 {
                        GOOD
                    } else if v >= 150.0 {
                        WARN
                    } else {
                        BAD
                    }
                };
                line(
                    ui,
                    audio(s.ax_per_s.min(s.ai_per_s)),
                    format!(
                        "Audio AX {:3.0}/s   AI {:3.0}/s (200 = real time)",
                        s.ax_per_s, s.ai_per_s
                    ),
                );
            });
    }
}

/// Tab and pill steps wrap around.
fn step_in<T: Copy + PartialEq>(items: &[T], current: T, step: i32) -> T {
    let n = items.len() as i32;
    let i = items.iter().position(|p| *p == current).unwrap_or(0) as i32;
    items[(i + step).rem_euclid(n) as usize]
}

fn settings_panel(root: &mut egui::Ui, st: &mut UiState, shared: &Shared) {
    let developer = shared.settings.get().developer;
    let ctx = root.ctx().clone();
    // a remapping in progress: time passes for it, and a guided setup that just ended shows its summary
    let (setup, capturing) = match shared.controls.lock() {
        Ok(mut c) => {
            c.tick();
            if c.take_setup_done() {
                st.buttons.show_summary();
            }
            let view = c.remap_view();
            let capturing = view.is_some();
            (view.filter(|v| v.guided && !v.keyboard), capturing)
        }
        Err(_) => (None, false),
    };
    // what changes the group or the page this frame: the shoulder buttons, the side buttons, the keys
    let group_step = shared.take_group_step();
    let (key_group, key_page) = (
        std::mem::take(&mut st.key_group_step),
        std::mem::take(&mut st.key_page_step),
    );
    let group = st.page.group();
    if group_step + key_group != 0 {
        let next = step_in(&Group::ALL, group, group_step + key_group);
        let page = st.last_page.get(&next).copied().unwrap_or(next.pages()[0]);
        let pages = next.visible_pages(developer, page);
        st.select(if pages.contains(&page) { page } else { pages[0] });
        st.want_focus = Some(if key_group != 0 { Focus::Group } else { Focus::Page });
    }
    if key_page != 0 {
        let pages = st.page.group().visible_pages(developer, st.page);
        st.select(step_in(&pages, st.page, key_page));
        st.want_focus = Some(Focus::Page);
    }
    st.hits.clear();
    st.tab_ids.clear();
    st.focus = if ctx.memory(|m| m.focused()).is_some() {
        Focus::Other
    } else {
        Focus::None
    };
    layout::take_section_focus(&ctx);
    layout::take_buttons_focus(&ctx);
    // the panel: green gradient, gold frame; its contents sit inside a margin
    crate::theme::paint_panel(root.painter(), root.max_rect());
    let frame = egui::Frame::new().inner_margin(egui::Margin {
        left: 18,
        right: 18,
        top: 18,
        bottom: 18,
    });
    egui::CentralPanel::default().frame(frame).show(root, |ui| {
        let width = ui.available_width();
        // the guided setup and its summary take the whole panel: the pad has nothing else to do meanwhile
        if let Some(v) = &setup {
            if let Ok(mut c) = shared.controls.lock() {
                crate::buttons::assistant(ui, &mut st.buttons, &mut c, v);
            }
            return;
        }
        if st.buttons.summary {
            let leave = match shared.controls.lock() {
                Ok(mut c) => crate::buttons::summary(ui, &mut st.buttons, &mut c),
                Err(_) => true,
            };
            if leave {
                st.buttons.summary = false;
            }
            return;
        }
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Settings").color(crate::theme::GOLD));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new("F1 / Esc: close")
                        .small()
                        .color(crate::theme::DIM),
                );
            });
        });
        // the group tabs: one line, however narrow the window (the padding, then the font, shrink)
        let labels: Vec<&str> = Group::ALL.iter().map(|g| g.label()).collect();
        let gap = 6.0;
        let style = layout::fit(ui, &labels, width, gap, 16.0, 12.0);
        let mut to = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for g in Group::ALL {
                let kind = if g == Group::Quit { Kind::Danger } else { Kind::Tab };
                let selected = g == st.page.group();
                let r = layout::tab(ui, kind, selected, g.label(), style);
                st.hits.push((Hit::Group(g), r.rect));
                st.tab_ids.push((Hit::Group(g), r.id));
                if r.clicked() && !selected {
                    to = Some(st.last_page.get(&g).copied().unwrap_or(g.pages()[0]));
                }
                let single = g.pages().len() == 1;
                if selected && (st.want_focus == Some(Focus::Group) || (single && st.want_focus == Some(Focus::Page))) {
                    r.request_focus();
                }
                if r.has_focus() {
                    st.focus = Focus::Group;
                }
            }
        });
        layout::rule(ui);
        // the pages of the group, after a breadcrumb; a group with one page has no second row
        let pages = st.page.group().visible_pages(developer, st.page);
        if pages.len() > 1 {
            let crumb = format!("{} \u{203a}", st.page.group().label());
            let crumb_w = ui
                .painter()
                .layout_no_wrap(crumb.clone(), egui::FontId::proportional(14.0), Color32::WHITE)
                .size()
                .x;
            let labels: Vec<&str> = pages.iter().map(|p| p.label()).collect();
            let style = layout::fit(ui, &labels, width - crumb_w - gap, gap, 14.0, 12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.label(RichText::new(crumb).size(14.0).color(crate::theme::DIM));
                for p in &pages {
                    let selected = *p == st.page;
                    let r = layout::tab(ui, Kind::Pill, selected, p.label(), style);
                    st.hits.push((Hit::Page(*p), r.rect));
                    st.tab_ids.push((Hit::Page(*p), r.id));
                    if r.clicked() && !selected {
                        to = Some(*p);
                    }
                    if selected && st.want_focus == Some(Focus::Page) {
                        r.request_focus();
                    }
                    if r.has_focus() {
                        st.focus = Focus::Page;
                    }
                }
            });
            ui.add_space(2.0);
        }
        if let Some(p) = to {
            st.select(p);
            st.want_focus = None;
        }
        // the footer is as tall as the longest hint at this width, so the page does not jump
        let hint_font = egui::FontId::proportional(13.0);
        let footer = layout::all_hints()
            .into_iter()
            .map(|h| {
                ui.painter()
                    .layout(h.to_string(), hint_font.clone(), Color32::WHITE, width)
                    .size()
                    .y
            })
            .fold(0.0, f32::max)
            + 10.0;
        let h = (ui.available_height() - footer).max(40.0);
        // FEPOR_OVERLAY_SCROLL=<points>: start the page scrolled (headless frame dumps cannot scroll)
        let start = std::env::var("FEPOR_OVERLAY_SCROLL")
            .ok()
            .and_then(|v| v.parse::<f32>().ok());
        layout::scrolled(ui, st.page, h, start, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            match st.page {
                Page::Video => video(ui, shared),
                Page::Audio => audio(ui, shared),
                Page::Speed => speed(ui, shared),
                Page::Capture => capture(ui, shared),
                Page::Language => language(ui, shared),
                Page::Controls => controls(ui, st, shared),
                Page::Card => card(ui, st, shared),
                Page::Mods => crate::mods::page(ui, &mut st.mods, shared),
                Page::Memory => crate::memory::memory(ui, &mut st.memory, shared),
                Page::Cheats => cheats(ui, st, shared),
                Page::States => states(ui, shared),
                Page::Help => help(ui, shared),
                Page::Quit => quit(ui, shared),
            }
            layout::show_focus(ui, shared.last_input() != crate::shared::Input::Mouse);
        });
        if layout::take_section_focus(ui.ctx()) {
            st.focus = Focus::Section;
        }
        if layout::take_buttons_focus(ui.ctx()) {
            st.focus = Focus::Buttons;
        }
        if capturing {
            st.focus = Focus::Capture;
        }
        #[cfg(test)]
        st.hits.extend(
            layout::take_section_rects(ui.ctx())
                .into_iter()
                .map(|(id, r)| (Hit::Section(id), r)),
        );
        layout::rule(ui);
        ui.add(
            egui::Label::new(
                RichText::new(layout::hint(st.focus, shared.last_input()))
                    .size(13.0)
                    .color(crate::theme::DIM),
            )
            .wrap(),
        );
    });
    st.want_focus = None;
}

fn video(ui: &mut egui::Ui, shared: &Shared) {
    use fepor_core::settings::StatsMode;
    let before = shared.settings.get();
    let mut s = before.clone();
    layout::section(ui, shared, "video.picture", "Picture", true, false, |ui| {
        layout::rows(ui, "video_picture", |ui| {
            layout::row(
                ui,
                "Frame multiplier",
                "Images shown per image the game draws: the extra ones are interpolated.",
                |ui| {
                    // frame rates, not multipliers: the multiplier that reaches the rate is worked out from
                    // the rate the game runs at (the extra images are interpolated)
                    let game = fepor_core::settings::game_rate(shared.guest_fps());
                    let items: Vec<(u32, String)> = fepor_core::settings::frame_rate_entries(game)
                        .into_iter()
                        .map(|(fps, m)| {
                            let label = if m == 1 {
                                format!("{fps} fps (as the game draws)")
                            } else {
                                format!("{fps} fps (x{m}, interpolated)")
                            };
                            (fps, label)
                        })
                        .collect();
                    let shown = s.video.shown_frame_rate(game);
                    let mut rate = shown;
                    layout::dropdown(ui, "frame_rate", &mut rate, &items);
                    if rate != shown {
                        s.video.frame_rate_target = rate;
                        s.video.frame_multiplier = fepor_core::settings::multiplier_for(rate, game);
                    }
                },
            );
            layout::row(
                ui,
                "Internal resolution",
                "The size the game is drawn at, before it is scaled to the window.",
                |ui| {
                    let items: Vec<(u32, String)> =
                        (1..=4).map(|n| (n, format!("x{n}  ({}x{})", 640 * n, 528 * n))).collect();
                    let fsr_on = s.video.fsr.is_on();
                    ui.add_enabled_ui(!fsr_on, |ui| {
                        layout::dropdown(ui, "resolution", &mut s.video.resolution, &items);
                    });
                },
            );
            layout::row(
                ui,
                "Picture shape",
                "Widescreen draws the 3D world wider and keeps the menus and text at 4:3 in the middle. \
                 The Stretched shapes and Fill stretch the 4:3 picture instead.",
                |ui| {
                    egui::ComboBox::from_id_salt("aspect")
                        .width(200.0)
                        .selected_text(s.video.aspect.label())
                        .show_ui(ui, |ui| {
                            for a in Aspect::ALL {
                                layout::choice(ui, &mut s.video.aspect, a, a.label());
                            }
                        });
                },
            );
            layout::row(
                ui,
                "Deinterlace movies",
                "The game's movies are interlaced: moving edges show a comb of shifted lines. This smooths them \
                 (movies only, never the game's own picture).",
                |ui| {
                    ui.checkbox(&mut s.video.deinterlace_movies, "");
                },
            );
            if s.video.aspect.is_widescreen() {
                layout::row(
                    ui,
                    "Stretch this scene",
                    "For a scene that does not look right widened (something cut at the sides): show the \
                     4:3 picture stretched to the same shape. Not saved; turn it off for the next scene.",
                    |ui| {
                        ui.checkbox(&mut s.video.stretch_scene, "");
                    },
                );
            }
        });
        let (hz, fps) = (shared.display_hz(), shared.guest_fps());
        if hz > 0.0 && fps > 0.0 {
            let wanted = fps * before.video.frame_multiplier as f32;
            layout::note(
                ui,
                format!(
                    "The game draws {fps:.0} frames/s, the display refreshes {hz:.0} times/s: {:.0} images/s are seen{}.",
                    wanted.min(hz),
                    if wanted > hz * 1.02 { " (more cannot be shown)" } else { "" }
                ),
            );
        }
        if s.video.fsr.is_on() {
            layout::note(ui, "The internal resolution is set by the FSR preset, from the window's size.");
        }
    });
    layout::section(ui, shared, "video.fsr", "Upscaling (FSR)", false, false, |ui| {
        fsr(ui, &mut s.video.fsr);
    });
    layout::section(ui, shared, "video.filters", "Picture filters", false, false, |ui| {
        filters(ui, &mut s.video.filters);
    });
    layout::section(ui, shared, "video.window", "Window: fullscreen, vsync", false, false, |ui| {
        ui.checkbox(&mut s.video.fullscreen, "Fullscreen");
        ui.checkbox(
            &mut s.video.vsync,
            "Vsync (no tearing; off = lower latency)",
        );
    });
    layout::section(
        ui,
        shared,
        "video.stats",
        "Statistics and overlay size",
        false,
        false,
        |ui| {
            layout::rows(ui, "video_stats", |ui| {
                layout::row(ui, "Statistics (F2)", "The corner display of frame rate and load.", |ui| {
                    egui::ComboBox::from_id_salt("stats_mode")
                        .width(200.0)
                        .selected_text(s.video.stats.label())
                        .show_ui(ui, |ui| {
                            for m in StatsMode::ALL {
                                layout::choice(ui, &mut s.video.stats, m, m.label());
                            }
                        });
                });
                layout::row(ui, "Overlay size", "The size of this menu and the messages.", |ui| {
                    ui.add(
                        egui::Slider::new(&mut s.video.overlay_scale, 0.0..=3.0).custom_formatter(
                            |v, _| {
                                if v < 0.05 {
                                    "Auto (follows the window)".to_string()
                                } else {
                                    format!("x{v:.1}")
                                }
                            },
                        ),
                    );
                });
            });
        },
    );
    if s != before {
        shared.settings.update(|x| *x = s);
    }
}

/// AMD FSR 1 upscaling: while on, it picks the internal resolution from the window's size.
fn fsr(ui: &mut egui::Ui, f: &mut fepor_core::settings::Fsr) {
    use fepor_core::settings::FsrQuality;
    layout::rows(ui, "video_fsr", |ui| {
        layout::row(
            ui,
            "Quality",
            "Renders smaller than the window and upscales to it.",
            |ui| {
                egui::ComboBox::from_id_salt("fsr_quality")
                    .width(200.0)
                    .selected_text(f.quality.label())
                    .show_ui(ui, |ui| {
                        for q in FsrQuality::ALL {
                            layout::choice(ui, &mut f.quality, q, q.label());
                        }
                    });
            },
        );
        if f.is_on() {
            layout::row(ui, "Sharpness", "", |ui| {
                ui.add(
                    egui::Slider::new(&mut f.sharpness, 0.0..=1.0)
                        .custom_formatter(|x, _| format!("{x:.2}")),
                );
            });
        }
    });
    if f.is_on() {
        layout::note(ui, "Renders smaller, upscales to the window.");
    }
}

/// The render filters: they change the picture only, never the overlay.
fn filters(ui: &mut egui::Ui, f: &mut fepor_core::settings::Filters) {
    use fepor_core::settings::{Filters, Mask};
    let slider = |ui: &mut egui::Ui, label: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>| {
        layout::row(ui, label, "", |ui| {
            ui.add(egui::Slider::new(v, range).custom_formatter(|x, _| format!("{x:.2}")));
        });
    };
    layout::rows(ui, "video_filters", |ui| {
        slider(ui, "Scanlines", &mut f.scanlines, 0.0..=1.0);
        slider(ui, "Gamma", &mut f.gamma, 0.5..=2.0);
        slider(ui, "Saturation", &mut f.saturation, 0.0..=2.0);
        slider(ui, "Contrast", &mut f.contrast, 0.5..=1.5);
        slider(ui, "Brightness", &mut f.brightness, -0.5..=0.5);
        layout::row(ui, "Screen mask", "", |ui| {
            egui::ComboBox::from_id_salt("filter_mask")
                .width(200.0)
                .selected_text(f.mask.label())
                .show_ui(ui, |ui| {
                    for m in Mask::ALL {
                        layout::choice(ui, &mut f.mask, m, m.label());
                    }
                });
        });
        if f.mask != Mask::Off {
            slider(ui, "Mask strength", &mut f.mask_strength, 0.0..=1.0);
        }
    });
    if ui.button("Reset filters").clicked() {
        *f = Filters::default();
    }
}

fn audio(ui: &mut egui::Ui, shared: &Shared) {
    let before = shared.settings.get();
    let mut pct = (before.audio.volume * 100.0).round() as u32;
    let devices = shared
        .audio_devices
        .lock()
        .map(|d| d.clone())
        .unwrap_or_default();
    let mut device = before.audio.device.clone();
    layout::section(ui, shared, "audio.output", "Volume and output", true, false, |ui| {
        layout::rows(ui, "audio_rows", |ui| {
            layout::row(ui, "Master volume", "", |ui| {
                ui.add(egui::Slider::new(&mut pct, 0..=100).suffix("%"));
            });
            layout::row(ui, "Output device", "Where the sound plays.", |ui| {
                let shown = device
                    .clone()
                    .unwrap_or_else(|| "System default".to_string());
                egui::ComboBox::from_id_salt("audio_device")
                    .width(300.0)
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        layout::choice(ui, &mut device, None, "System default");
                        for name in devices {
                            layout::choice(ui, &mut device, Some(name.clone()), name);
                        }
                    });
            });
        });
    });
    let volume = pct as f32 / 100.0;
    if (volume - before.audio.volume).abs() > 0.004 {
        shared.settings.update(|x| x.audio.volume = volume);
    }
    if device != before.audio.device {
        shared.settings.update(|x| x.audio.device = device);
    }
}

/// Fast-forward and slow motion (ADR 0036): the speeds of the two held keys and the sound while they are used.
fn speed(ui: &mut egui::Ui, shared: &Shared) {
    use fepor_core::settings::SpeedAudio;
    use fepor_core::speed::Speed;
    let before = shared.settings.get();
    let (mut fast, mut slow, mut sound) = (
        before.game.fast_forward,
        before.game.slow_motion,
        before.audio.speed,
    );
    layout::section(ui, shared, "speed.speeds", "Fast-forward and slow motion", true, false, |ui| {
        layout::rows(ui, "speed_rows", |ui| {
            layout::row(ui, "Fast-forward", "Hold Tab, or press the right stick.", |ui| {
                egui::ComboBox::from_id_salt("fast_forward")
                    .width(240.0)
                    .selected_text(fast.label())
                    .show_ui(ui, |ui| {
                        for s in Speed::FAST {
                            layout::choice(ui, &mut fast, s, s.label());
                        }
                    });
            });
            layout::row(ui, "Slow motion", "Hold `, or press the left stick.", |ui| {
                egui::ComboBox::from_id_salt("slow_motion")
                    .width(240.0)
                    .selected_text(slow.label())
                    .show_ui(ui, |ui| {
                        for s in Speed::SLOW {
                            layout::choice(ui, &mut slow, s, s.label());
                        }
                    });
            });
            layout::row(ui, "Sound at other speeds", "", |ui| {
                egui::ComboBox::from_id_salt("speed_audio")
                    .width(240.0)
                    .selected_text(sound.label())
                    .show_ui(ui, |ui| {
                        for s in SpeedAudio::ALL {
                            layout::choice(ui, &mut sound, s, s.label());
                        }
                    });
            });
        });
        layout::note(
            ui,
            "Hold Tab (right stick pressed) to fast-forward, ` (left stick pressed) for slow motion. The whole game runs at the chosen speed; uncapped runs as fast as this computer keeps up with and is always silent.",
        );
    });
    if (fast, slow, sound)
        != (
            before.game.fast_forward,
            before.game.slow_motion,
            before.audio.speed,
        )
    {
        shared.settings.update(|x| {
            x.game.fast_forward = fast;
            x.game.slow_motion = slow;
            x.audio.speed = sound;
        });
    }
}

/// Screenshots and video recording; the same actions as F12 and F10.
fn capture(ui: &mut egui::Ui, shared: &Shared) {
    let c = &shared.capture;
    layout::section(ui, shared, "capture.actions", "Screenshots and video", true, false, |ui| {
        ui.horizontal(|ui| {
            if ui.button("Take a screenshot (F12)").clicked() {
                c.request_screenshot();
            }
            let label = if c.is_recording() {
                "Stop recording (F10)"
            } else {
                "Record a video (F10)"
            };
            if ui.button(label).clicked() {
                c.toggle_recording();
            }
        });
        let mut overlay = shared.settings.get().capture.overlay;
        if ui
            .checkbox(
                &mut overlay,
                "Include the overlay (menu, statistics, messages)",
            )
            .changed()
        {
            shared.settings.update(|x| x.capture.overlay = overlay);
        }
        layout::note(
            ui,
            "Pictures are taken at the internal resolution (Video page), without the window's borders and bars.",
        );
        if let Some(t) = c.toast() {
            ui.label(t);
        }
    });
    layout::section(ui, shared, "capture.folders", "Folders and ffmpeg", false, false, |ui| {
        ui.label(format!(
            "Screenshots: {}",
            shared.data_dir.join("screenshots").display()
        ));
        ui.label(format!(
            "Videos: {}",
            shared.data_dir.join("videos").display()
        ));
        layout::note(
            ui,
            "Videos need ffmpeg: on the PATH, next to the game, or named by FEPOR_FFMPEG.",
        );
    });
}

/// The language of the game's text. The game reads it once, when it starts.
fn language(ui: &mut egui::Ui, shared: &Shared) {
    use fepor_core::settings::Language;
    let before = shared.settings.get().game.language;
    let mut now = before;
    layout::section(ui, shared, "language.text", "Text and audio language", true, false, |ui| {
        layout::rows(ui, "language_rows", |ui| {
            layout::row(ui, "Text language", "Menus, dialogue and windows.", |ui| {
                egui::ComboBox::from_id_salt("text_language")
                    .width(240.0)
                    .selected_text(now.label())
                    .show_ui(ui, |ui| {
                        for l in Language::ALL {
                            layout::choice(ui, &mut now, l, l.label());
                        }
                    });
            });
        });
        layout::note(ui, "Menus, dialogue and windows. Takes effect the next time the game starts.");
        layout::note(ui, "Only the European disc has several text languages: the American and Japanese discs always run in English.");
        ui.add_space(4.0);
        layout::note(
            ui,
            "Audio language: this disc has one set of voices and movie soundtracks, so there is no other to choose.",
        );
    });
    if now != before {
        shared.settings.update(|x| x.game.language = now);
    }
}

/// The gamepads plugged in: which one drives the game, and which one the sections below edit.
fn pads_section(ui: &mut egui::Ui, st: &mut UiState, c: &mut fepor_input::Controls) {
    let pads = c.pads().to_vec();
    if pads.is_empty() {
        ui.label(
            RichText::new(
                "No gamepad plugged in. Plug one in at any time: it gets the profile of its model \
                 and plays the game at once. The keyboard works too.",
            )
            .small()
            .color(crate::theme::DIM),
        );
        return;
    }
    let edited = c.edited_pad().map(|p| p.id);
    let active = c.active_pad().map(|p| p.id);
    egui::Grid::new("pads")
        .striped(true)
        .num_columns(3)
        .show(ui, |ui| {
            for pad in &pads {
                if ui
                    .radio(edited == Some(pad.id), pad.display_name())
                    .clicked()
                {
                    c.select_pad(pad.id);
                    st.buttons.selected = None;
                }
                ui.label(if active == Some(pad.id) {
                    "plays the game"
                } else {
                    ""
                });
                if let Some((text, hover)) = c.profile_label(pad.id) {
                    ui.label(RichText::new(text).small().color(crate::theme::DIM))
                        .on_hover_text(hover);
                }
                ui.end_row();
            }
        });
    ui.label(
        RichText::new(
            "Every controller model has its own profile (buttons and button names below), picked \
             automatically when it is plugged in. The pad plugged in or pressed last plays the game.",
        )
        .small()
        .color(crate::theme::DIM),
    );
}

fn controls(ui: &mut egui::Ui, st: &mut UiState, shared: &Shared) {
    let Ok(mut c) = shared.controls.lock() else {
        return;
    };
    // a binding being captured keeps its section open
    let remap = c.remap_target();
    if let Some((keyboard, action)) = remap {
        ui.colored_label(
            ACCENT,
            format!(
                "Press the {} input for {}   ({})",
                if keyboard { "keyboard" } else { "gamepad" },
                action.label(),
                if keyboard {
                    "Esc keeps the current binding"
                } else {
                    "Back or Esc gives up"
                }
            ),
        );
        if ui.button("Cancel").clicked() {
            c.cancel_remap();
        }
        ui.separator();
    }
    let cfg = c.config().clone();
    let glyphs = c.glyphs();
    layout::section(ui, shared, "controls.gamepads", "Gamepads and controller", true, false, |ui| {
        pads_section(ui, st, &mut c);
        ui.horizontal_wrapped(|ui| {
            ui.label(crate::theme::caption("Controller"));
            for (g, name) in [
                (GlyphSet::GameCube, "GameCube"),
                (GlyphSet::Xbox, "Xbox"),
                (GlyphSet::Nintendo, "Nintendo"),
                (GlyphSet::PlayStation, "PlayStation"),
            ] {
                if ui.radio(glyphs == g, name).clicked() {
                    c.set_glyphs(g);
                    st.buttons.selected = None;
                }
            }
        });
    });
    // the buttons of the gamepad come first: with the pad alone, every section above is one more press away
    let pad_capture = remap.is_some_and(|(keyboard, _)| !keyboard);
    layout::section(ui, shared, "controls.buttons", "Gamepad buttons", true, pad_capture, |ui| {
        crate::buttons::section(ui, &mut st.buttons, &mut c);
    });
    // the finer settings of the controller being edited (its profile; the shared ones without a pad)
    let tuning = c.tuning();
    let mut t = tuning;
    let percent = |x: f64, _: std::ops::RangeInclusive<usize>| format!("{:.0}%", x * 100.0);
    layout::section(ui, shared, "controls.sticks", "Sticks and triggers", false, false, |ui| {
        layout::rows(ui, "controls_sticks", |ui| {
            layout::row(
                ui,
                "Left stick dead zone",
                "How far the stick must move before it counts. The dead zone is per controller model.",
                |ui| {
                    let mut v = t.deadzone_left.unwrap_or(cfg.deadzone);
                    if ui.add(egui::Slider::new(&mut v, 0.0..=0.9).custom_formatter(percent)).changed() {
                        t.deadzone_left = Some(v);
                    }
                },
            );
            layout::row(
                ui,
                "Right stick dead zone",
                "The same for the C-stick.",
                |ui| {
                    let mut v = t.deadzone_right.unwrap_or(cfg.deadzone);
                    if ui.add(egui::Slider::new(&mut v, 0.0..=0.9).custom_formatter(percent)).changed() {
                        t.deadzone_right = Some(v);
                    }
                },
            );
            layout::row(
                ui,
                "Stick gate",
                "The shape the stick can reach. Square: each direction on its own, a diagonal reaches the corner. \
                 Circle: a diagonal is as long as a straight push. Octagon: the GameCube's own gate.",
                |ui| {
                    ui.horizontal(|ui| {
                        for g in Gate::ALL {
                            if ui.radio(t.gate == g, g.label()).clicked() {
                                t.gate = g;
                            }
                        }
                    });
                },
            );
            layout::row(
                ui,
                "Trigger click",
                "How far L and R must be pressed for the game to feel the click of the button (their analog value \
                 always counts).",
                |ui| {
                    ui.add(egui::Slider::new(&mut t.trigger_click, 0.5..=0.99).custom_formatter(percent));
                },
            );
        });
    });
    let mut test = false;
    layout::section(ui, shared, "controls.rumble", "Rumble", false, false, |ui| {
        let have_pad = c.edited_pad().is_some();
        layout::rows(ui, "controls_rumble", |ui| {
            layout::row(
                ui,
                "Rumble",
                "Vibrate the gamepad when the game asks for it. The game has its own Vibration option in its Options \
                 menu; both must be on.",
                |ui| {
                    ui.checkbox(&mut t.rumble, "");
                },
            );
            layout::row(ui, "Strength", "How hard the gamepad vibrates.", |ui| {
                let mut pct = (t.rumble_strength * 100.0).round() as i32;
                if ui.add_enabled(t.rumble, egui::Slider::new(&mut pct, 0..=100).suffix("%")).changed() {
                    t.rumble_strength = pct as f32 / 100.0;
                }
            });
            layout::row(ui, "Test", "Vibrate the gamepad for a third of a second.", |ui| {
                if ui.add_enabled(have_pad && t.rumble, egui::Button::new("Test rumble")).clicked() {
                    test = true;
                }
            });
        });
        layout::note(
            ui,
            if have_pad {
                "Only the gamepad that plays the game vibrates, never the keyboard."
            } else {
                "Plug in a gamepad to use the rumble."
            },
        );
    });
    if t != tuning {
        c.set_tuning(t);
    }
    if test {
        c.test_rumble();
    }
    layout::section(ui, shared, "controls.focus", "Window focus", false, false, |ui| {
        let mut ignore = shared.settings.get().input.ignore_when_unfocused;
        layout::rows(ui, "controls_focus", |ui| {
            layout::row(
                ui,
                "Ignore input when unfocused",
                "Keyboard, mouse and gamepad do nothing in the game while its window is not the focused one. \
                 Turn it off to play from a second monitor or a streaming setup.",
                |ui| {
                    ui.checkbox(&mut ignore, "");
                },
            );
        });
        if ignore != shared.settings.get().input.ignore_when_unfocused {
            shared.settings.update(|x| x.input.ignore_when_unfocused = ignore);
            c.set_ignore_unfocused(ignore);
        }
    });
    let key_capture = remap.is_some_and(|(keyboard, _)| keyboard);
    layout::section(ui, shared, "controls.keyboard", "Keyboard", false, key_capture, |ui| {
        let mut rebind = None;
        egui::Grid::new("bindings")
            .striped(true)
            .num_columns(3)
            .show(ui, |ui| {
                for a in Action::ALL {
                    ui.label(a.label());
                    let names: Vec<&str> = cfg.sources_of(true, None, a);
                    ui.label(if names.is_empty() {
                        "-".to_string()
                    } else {
                        names.join(", ")
                    });
                    if ui.small_button("Rebind").clicked() {
                        rebind = Some(a);
                    }
                    ui.end_row();
                }
            });
        if let Some(a) = rebind {
            c.rebind(true, a);
        }
    });
    if ui.button("Restore the default bindings").clicked() {
        c.reset_bindings();
        st.buttons.selected = None;
    }
}

fn card(ui: &mut egui::Ui, st: &mut UiState, shared: &Shared) {
    let imports = shared.data_dir.join("imports");
    // the player's answer from the file chooser, if it came in
    if let Some(rx) = &st.picker {
        match rx.try_recv() {
            Ok(files) => {
                st.picker = None;
                st.card_message = queue_imports(&files, &imports);
                st.pending_at = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => st.picker = None,
        }
    }
    if let Some(rx) = &st.raw_picker {
        match rx.try_recv() {
            Ok(file) => {
                st.raw_picker = None;
                if let Some(file) = file {
                    let region = *shared.card_region.lock().unwrap_or_else(|e| e.into_inner());
                    st.card_message = queue_raw_import(&file, &imports, region);
                }
                st.pending_at = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => st.raw_picker = None,
        }
    }
    if st
        .pending_at
        .is_none_or(|t| t.elapsed() > Duration::from_secs(2))
    {
        st.pending = pending_imports(&imports);
        st.pending_at = Some(Instant::now());
    }
    let path = shared.card_path.lock().ok().and_then(|p| p.clone());
    if let Some(path) = &path {
        if st
            .card
            .as_ref()
            .is_none_or(|c| c.read_at.elapsed() > Duration::from_secs(2))
        {
            st.card = Some(CardView {
                read_at: Instant::now(),
                result: read_card(path),
                backups: memcard::list_backups(&memcard::backups_dir(&shared.data_dir), path),
            });
        }
    }
    layout::section(ui, shared, "card.slot", "Memory card in slot A", true, false, |ui| match &path {
        Some(path) => card_info(ui, st, shared, path),
        None => {
            ui.label("No memory card in slot A.");
        }
    });
    if path.is_some() {
        layout::section(ui, shared, "card.backups", "Backups", false, false, |ui| {
            backups(ui, st, shared);
        });
    }
    layout::section(ui, shared, "card.import", "Import saves", false, false, |ui| {
        import_section(ui, st, &imports);
    });
    if let Some(path) = &path {
        layout::section(ui, shared, "card.dolphin", "Whole card (Dolphin .raw)", false, false, |ui| {
            dolphin_section(ui, st, shared, path);
        });
    }
    if !st.card_message.is_empty() {
        ui.add(egui::Label::new(&st.card_message).wrap());
    }
}

fn cheats(ui: &mut egui::Ui, st: &mut UiState, shared: &Shared) {
    if let Some(rx) = &st.cheat_picker {
        match rx.try_recv() {
            Ok(file) => {
                st.cheat_picker = None;
                st.cheat_message = file.map(|f| {
                    shared
                        .cheats
                        .import(&f)
                        .map(|n| format!("{n} code(s) imported from {}.", f.display()))
                });
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => st.cheat_picker = None,
        }
    }
    let Some(game) = shared.cheats.game() else {
        ui.label("Cheats are available once the game has started.");
        return;
    };
    let list = shared.cheats.list();
    layout::section(ui, shared, "cheats.native", "Native cheats", true, false, |ui| {
        if let Some(e) = shared.cheats.native_error() {
            ui.colored_label(Color32::LIGHT_RED, format!("cannot read your cheats file: {e}"));
        }
        let native: Vec<_> = list.iter().filter(|c| c.kind == fepor_core::cheats::Kind::Native).collect();
        if native.is_empty() {
            match no_native_message(&game, shared.cheats.builtin_off()) {
                (text, true) => ui.label(RichText::new(text).color(crate::theme::WARN)),
                (text, false) => ui.label(text),
            };
        }
        for c in native.iter().filter(|c| !c.action.once()) {
            cheat_row(ui, shared, c);
        }
        let once: Vec<_> = native.iter().filter(|c| c.action.once()).collect();
        if !once.is_empty() {
            egui::Grid::new("cheat_once").num_columns(5).spacing([8.0, 3.0]).show(ui, |ui| {
                for c in once {
                    once_row(ui, st, shared, c);
                }
            });
        }
        layout::note(
            ui,
            "Checked: held every frame, put back when unchecked. Apply: written once, never undone. Your own \
             cheats: cheats/<game id>.toml in the data folder.",
        );
    });
    if let Some(ch) = shared.cheats.character() {
        layout::section(ui, shared, "cheats.character", "Character", true, false, |ui| {
            character(ui, st, shared, ch);
        });
    }
    layout::section(ui, shared, "cheats.codes", "Gecko and Action Replay codes", false, false, |ui| {
        let choosing = st.cheat_picker.is_some();
        if ui
            .add_enabled(
                !choosing,
                egui::Button::new(if choosing {
                    "Choosing..."
                } else {
                    "Import a Dolphin game INI..."
                }),
            )
            .clicked()
        {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(
                    rfd::FileDialog::new()
                        .set_title("Choose a Dolphin game INI with Gecko or Action Replay codes")
                        .add_filter("Dolphin game INI", &["ini"])
                        .pick_file(),
                );
            });
            st.cheat_picker = Some(rx);
        }
        match &st.cheat_message {
            Some(Ok(m)) => {
                ui.label(m);
            }
            Some(Err(e)) => {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
            None => {}
        }
        let dolphin: Vec<_> = list.iter().filter(|c| c.kind != fepor_core::cheats::Kind::Native).collect();
        if dolphin.is_empty() {
            ui.label(format!("No codes for {game} yet. Import the game's INI (for example GFEP01.ini from Dolphin)."));
        }
        for c in dolphin {
            cheat_row(ui, shared, c);
        }
        layout::note(
            ui,
            "Gecko and Action Replay codes hold their value every frame while on; turning one off puts the game's \
             value back. Only plain writes to data run: conditionals, loops, pointers and code insertion are listed as not supported.",
        );
    });
}

/// What the typed text means: an integer (digits, `,` and `_` allowed).
fn typed(text: &str) -> Option<i64> {
    text.trim().replace([',', '_'], "").parse::<i64>().ok()
}

/// How long the new value of an Apply stays highlighted.
const FLASH: Duration = Duration::from_millis(1500);

fn flashing(st: &UiState, ui: &egui::Ui, key: &str) -> bool {
    let on = st.cheat_flash.get(key).is_some_and(|t| t.elapsed() < FLASH);
    if on {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
    on
}

/// An add / set cheat, one grid row: name, current value, input, Apply, limit. Nothing is held or reverted.
fn once_row(ui: &mut egui::Ui, st: &mut UiState, shared: &Shared, c: &fepor_core::cheats::CheatView) {
    use fepor_core::cheats::Action;
    let flash = flashing(st, ui, &c.key);
    let text = st.cheat_amounts.entry(c.key.clone()).or_default();
    let amount = typed(text);
    let mut tip = c.notes.join(" ");
    if let Err(why) = &c.supported {
        tip = format!("not supported: {why}");
    }
    let tag = tip.contains("UNCONFIRMED").then_some(" (?)").unwrap_or("");
    ui.label(format!("{}{tag}", c.name)).on_hover_text(tip);
    match c.current {
        Some(v) => ui.label(RichText::new(v.to_string()).color(if flash { crate::theme::GOLD } else { ui.visuals().text_color() })),
        None => ui.label("-"),
    };
    let bad = !text.trim().is_empty() && amount.is_none();
    // add_sized: a Grid cell would otherwise shrink the field to the width of its first frame
    ui.add_sized(
        [104.0, ui.spacing().interact_size.y],
        egui::TextEdit::singleline(text)
            .hint_text(if c.action == Action::Add { "amount" } else { "value" })
            .text_color(if bad { Color32::LIGHT_RED } else { ui.visuals().text_color() }),
    );
    let go = ui.add_enabled(amount.is_some() && c.supported.is_ok(), egui::Button::new("Apply"));
    if let (true, Some(a)) = (go.clicked(), amount) {
        shared.cheats.request(&c.key, a);
        st.cheat_flash.insert(c.key.clone(), Instant::now());
    }
    match &c.result {
        Some(Err(e)) => ui.colored_label(Color32::LIGHT_RED, "refused").on_hover_text(e),
        _ => ui.label(RichText::new(format!("max {}", c.max)).small().weak()),
    };
    ui.end_row();
}

/// What the Native cheats section says when its list is empty, and whether it is the not-verified alert.
fn no_native_message(game: &str, builtin_off: bool) -> (String, bool) {
    if builtin_off {
        ("Built-in cheats are off: this build is not a verified version (see Help).".into(), true)
    } else if fepor_core::native::has_shipped(game) {
        (format!("No native cheats for {game}."), false)
    } else {
        (format!("No built-in cheats for {game} yet."), false)
    }
}

/// The displayed character: a header and one table row per stat, `Base` being the only column that is written.
fn character(
    ui: &mut egui::Ui,
    st: &mut UiState,
    shared: &Shared,
    ch: Result<fepor_core::character::CharView, String>,
) {
    let ch = match ch {
        Ok(c) => c,
        Err(e) => {
            ui.label(RichText::new(e).weak());
            return;
        }
    };
    ui.label(RichText::new(format!("Character: {} ({})", ch.name, ch.class)).strong());
    ui.label(
        RichText::new("Type a new Base; Final is the sheet total (Base + Class + Other, up to the class cap).").small().weak(),
    );
    egui::Grid::new("cheat_character").num_columns(8).spacing([10.0, 3.0]).show(ui, |ui| {
        for h in ["", "Base", "Class", "Other", "New base", "", "Min-max", "Final"] {
            ui.label(RichText::new(h).small().weak());
        }
        ui.end_row();
        for r in &ch.rows {
            let key = format!("char:{}", r.label);
            let flash = flashing(st, ui, &key);
            let tip = if r.note.is_empty() { format!("{} (cap {})", r.label, r.cap) } else { r.note.clone() };
            ui.label(&r.label).on_hover_text(tip);
            ui.label(r.base.to_string());
            let dash = |v: Option<i32>| v.map_or("-".to_string(), |v| v.to_string());
            ui.label(dash(r.class));
            ui.label(dash(r.other));
            let color = if flash { crate::theme::GOLD } else { ui.visuals().text_color() };
            // FEPOR_CHEAT_TYPED="Str=10;HP now=5": text already typed in these fields (headless renders)
            let seed = std::env::var("FEPOR_CHEAT_TYPED").ok().and_then(|v| {
                v.split(';').find_map(|p| p.split_once('=').filter(|(l, _)| *l == r.label).map(|(_, v)| v.to_string()))
            });
            let text = st.cheat_amounts.entry(key.clone()).or_insert_with(|| seed.unwrap_or_default());
            let value = typed(text);
            let ok = value.is_some_and(|v| (r.min as i64..=r.max as i64).contains(&v));
            let new_total = value.filter(|_| ok).map(|v| (v as i32 + r.class.unwrap_or(0) + r.other.unwrap_or(0)).min(r.cap));
            let bad = !text.trim().is_empty() && !ok;
            ui.add_sized(
                [60.0, ui.spacing().interact_size.y],
                egui::TextEdit::singleline(text).text_color(if bad { Color32::LIGHT_RED } else { ui.visuals().text_color() }),
            );
            let go = ui.add_enabled(ok, egui::Button::new("Apply"));
            if let (true, Some(v)) = (go.clicked(), value) {
                shared.cheats.request_stat(&r.label, v);
                st.cheat_flash.insert(key.clone(), Instant::now());
            }
            ui.label(RichText::new(format!("{}-{}", r.min, r.max)).small().weak());
            let final_total = new_total.filter(|_| value != Some(r.base as i64)).unwrap_or(r.total);
            let final_color = if bad { Color32::LIGHT_RED } else { color };
            ui.label(RichText::new(final_total.to_string()).color(final_color).strong());
            ui.end_row();
        }
    });
}

fn cheat_row(ui: &mut egui::Ui, shared: &Shared, c: &fepor_core::cheats::CheatView) {
    let mut on = c.enabled;
    let label = if c.author.is_empty() { c.name.clone() } else { format!("{}  [{}]", c.name, c.author) };
    let mut tip = c.notes.join(" ");
    if let Err(why) = &c.supported {
        tip = format!("not supported: {why}");
    }
    ui.horizontal(|ui| {
        if ui.add_enabled(c.supported.is_ok(), egui::Checkbox::new(&mut on, label)).on_hover_text(tip).changed() {
            shared.cheats.set_enabled(&c.key, on);
        }
        if let Some(s) = &c.status {
            ui.colored_label(Color32::LIGHT_RED, "not applied").on_hover_text(s);
        }
        if c.supported.is_err() {
            ui.label(RichText::new("not supported").small().weak());
        }
    });
}

fn card_info(ui: &mut egui::Ui, st: &mut UiState, shared: &Shared, path: &Path) {
    ui.label(format!("Slot A: {}", path.display()));
    let Some(view) = &st.card else {
        return;
    };
    match &view.result {
        Err(e) => {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        Ok((info, saves)) => {
            if !info.formatted {
                ui.label("The card is not formatted: the game offers to format it.");
            } else {
                ui.label(format!(
                    "{} Mbit, {} blocks free",
                    info.size_mbit, info.free_blocks
                ));
                for (name, _) in saves {
                    ui.label(format!("  {name}"));
                }
                if saves.is_empty() {
                    ui.label("  (no saves)");
                }
                let exports = shared.data_dir.join("exports");
                if ui
                    .button(format!("Export the saves as .gci to {}", exports.display()))
                    .clicked()
                {
                    st.card_message = export(path, &exports);
                }
            }
        }
    }
}

/// The copies of the card kept before each run and while playing, with the keep count and Restore buttons. A
/// restore cannot touch the card the running game has open, so it is queued for the next start.
fn backups(ui: &mut egui::Ui, st: &mut UiState, shared: &Shared) {
    let dir = memcard::backups_dir(&shared.data_dir);
    let mut keep = shared.settings.get().game.card_backups;
    ui.horizontal(|ui| {
        ui.label(crate::theme::caption("Backups kept (0 = off)"));
        // a slider, not a number box: the pad changes a slider with Left / Right and cannot type into a box
        if ui.add(egui::Slider::new(&mut keep, 0..=50)).changed() {
            shared.settings.update(|x| x.game.card_backups = keep);
        }
    });
    let Some(view) = &st.card else {
        return;
    };
    if view.backups.is_empty() {
        ui.label("  (no backups yet)");
    }
    let mut queued = None;
    for b in &view.backups {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("  {}", memcard::format_stamp(b.stamp)));
            if ui.button("Restore").clicked() {
                queued = Some(b.clone());
            }
        });
    }
    if let Some(b) = queued {
        let name = b
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        st.card_message = match memcard::queue_restore(&dir, &name) {
            Ok(()) => format!(
                "The card of {} comes back at the next start (the current one is backed up).",
                memcard::format_stamp(b.stamp)
            ),
            Err(e) => format!("cannot queue the restore: {e}"),
        };
    }
}

/// A `.gci` file is a 0x40-byte directory entry followed by whole 8 KiB blocks.
fn check_gci(bytes: &[u8]) -> Result<(), String> {
    const HEADER: usize = 0x40;
    const BLOCK: usize = 0x2000;
    if bytes.len() < HEADER + BLOCK || (bytes.len() - HEADER) % BLOCK != 0 {
        return Err("not a GameCube save (.gci)".into());
    }
    Ok(())
}

/// Copy the chosen `.gci` files into `dir`, where the game picks them up at its next start. Returns what to
/// tell the player.
pub(crate) fn queue_imports(files: &[PathBuf], dir: &Path) -> String {
    if files.is_empty() {
        return String::new();
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        return format!("Cannot create {}: {e}", dir.display());
    }
    let (mut queued, mut problems) = (0, Vec::new());
    for f in files {
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let done = std::fs::read(f)
            .map_err(|e| e.to_string())
            .and_then(|bytes| check_gci(&bytes).map(|()| bytes))
            .and_then(|bytes| std::fs::write(dir.join(&name), bytes).map_err(|e| e.to_string()));
        match done {
            Ok(()) => queued += 1,
            Err(e) => problems.push(format!("{name}: {e}")),
        }
    }
    let mut msg = String::new();
    if queued > 0 {
        msg = format!("{queued} save(s) queued for the next start.");
    }
    for p in problems {
        msg.push_str(&format!("\n{p}"));
    }
    msg.trim().to_string()
}

/// Save files waiting in `dir` for the next start.
fn pending_imports(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            [".gci", ".gci.failed", ".raw", ".raw.failed"]
                .iter()
                .any(|x| n.ends_with(x))
        })
        .collect();
    names.sort();
    names
}

/// Open the native file chooser on its own thread (it blocks until the player is done) and keep the receiver.
fn start_picker(st: &mut UiState) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let files = rfd::FileDialog::new()
            .set_title("Choose the saves to import")
            .add_filter("GameCube save", &["gci"])
            .pick_files()
            .unwrap_or_default();
        let _ = tx.send(files);
    });
    st.picker = Some(rx);
}

fn import_section(ui: &mut egui::Ui, st: &mut UiState, imports: &Path) {
    let choosing = st.picker.is_some();
    if ui
        .add_enabled(
            !choosing,
            egui::Button::new(if choosing {
                "Choosing..."
            } else {
                "Choose .gci files..."
            }),
        )
        .clicked()
    {
        start_picker(st);
    }
    if st.pending.is_empty() {
        layout::note(ui, "Saves chosen here are put on the card the next time the game starts.");
        return;
    }
    ui.label(format!("In the imports folder ({}):", st.pending.len()));
    let mut remove = None;
    for name in &st.pending {
        // wrapped, so that Remove goes to the next line instead of out of a narrow window
        ui.horizontal_wrapped(|ui| {
            if *name == format!("{}.failed", memcard::RAW_IMPORT) {
                ui.colored_label(Color32::LIGHT_RED, "Dolphin card: not imported")
                    .on_hover_text("The card was refused (see the log for why). The current card was left as it was.");
            } else if name == memcard::RAW_IMPORT {
                ui.label("Dolphin card: replaces the card at the next start")
                    .on_hover_text("The current card is backed up first.");
            } else if let Some(base) = name.strip_suffix(".failed") {
                ui.colored_label(Color32::LIGHT_RED, format!("{base}: not imported"))
                    .on_hover_text("The card already holds a save with this name, or has no room for it.");
            } else {
                ui.label(format!("{name}: imported at the next start"));
            }
            if ui.small_button("Remove").clicked() {
                remove = Some(name.clone());
            }
        });
    }
    if let Some(name) = remove {
        let _ = std::fs::remove_file(imports.join(&name));
        st.pending_at = None;
    }
}

/// Check the Dolphin card the player chose and queue it for the next start (it cannot replace the card of the
/// running game). Returns what to tell the player.
fn queue_raw_import(file: &Path, imports: &Path, region: &str) -> String {
    let run = || -> Result<(), String> {
        let image = std::fs::read(file).map_err(|e| e.to_string())?;
        memcard::validate_raw(&image, region)?;
        std::fs::create_dir_all(imports).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(imports.join(format!("{}.failed", memcard::RAW_IMPORT)));
        std::fs::write(imports.join(memcard::RAW_IMPORT), image).map_err(|e| e.to_string())
    };
    match run() {
        Ok(()) => "Card queued for the next start (the current one is backed up).".into(),
        Err(e) => format!("{}: {e}", file.display()),
    }
}

fn dolphin_section(ui: &mut egui::Ui, st: &mut UiState, shared: &Shared, card: &Path) {
    let choosing = st.raw_picker.is_some();
    if ui
        .add_enabled(!choosing, egui::Button::new(if choosing { "Choosing..." } else { "Import a Dolphin card..." }))
        .clicked()
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let file = rfd::FileDialog::new()
                .set_title("Choose a Dolphin memory card (.raw)")
                .add_filter("Dolphin memory card", &["raw"])
                .pick_file();
            let _ = tx.send(file);
        });
        st.raw_picker = Some(rx);
    }
    let exports = shared.data_dir.join("exports");
    let out = exports.join(card.file_name().unwrap_or_default());
    if ui.button(format!("Export the card as a Dolphin .raw to {}", exports.display())).clicked() {
        let region = *shared.card_region.lock().unwrap_or_else(|e| e.into_inner());
        st.card_message = match std::fs::create_dir_all(&exports)
            .map_err(|e| e.to_string())
            .and_then(|()| memcard::export_raw(card, &out, region))
        {
            Ok(()) => format!("Card exported to {}.", out.display()),
            Err(e) => format!("Export failed: {e}"),
        };
    }
    layout::note(ui, "An imported card replaces the whole card at the next start; the current one is backed up. It must be for the same region.");
}

fn export(card: &std::path::Path, dir: &std::path::Path) -> String {
    let run = || -> Result<usize, String> {
        let image = std::fs::read(card).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let saves = memcard::list(&image)?;
        for (name, entry) in &saves {
            let gci = memcard::export_gci(&image, *entry)?;
            std::fs::write(dir.join(format!("{name}.gci")), gci).map_err(|e| e.to_string())?;
        }
        Ok(saves.len())
    };
    match run() {
        Ok(n) => format!("Exported {n} save(s)."),
        Err(e) => format!("Export failed: {e}"),
    }
}

/// How long ago a slot was written, for the list.
fn ago(t: std::time::SystemTime) -> String {
    let s = t.elapsed().map_or(0, |d| d.as_secs());
    match s {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// Save states (ADR 0035): eight slots, the quick save and load keys, the rewind buffer.
fn states(ui: &mut egui::Ui, shared: &Shared) {
    use fepor_core::states;
    if states::slot_path(0).is_none() {
        ui.label("Save states are not available (the game has not started).");
        return;
    }
    layout::section(
        ui,
        shared,
        "states.slots",
        "Slots   (F5 save, F7 load, F6 next slot, hold F8 to rewind)",
        true,
        false,
        |ui| {
        let current = states::slot();
        let infos = states::list();
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.spacing_mut().button_padding.y = 1.0;
        ui.spacing_mut().interact_size.y = 22.0;
        for (i, info) in infos.iter().enumerate() {
            let n = i as u8;
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(current == n, format!("Slot {}", n + 1))
                    .clicked()
                {
                    states::set_slot(n);
                }
                if ui.button("Save").clicked() {
                    states::set_slot(n);
                    states::post(states::Command::Save(n));
                }
                if ui
                    .add_enabled(info.is_some(), egui::Button::new("Load"))
                    .clicked()
                {
                    states::set_slot(n);
                    states::post(states::Command::Load(n));
                }
                match info {
                    Some(i) => ui.label(format!(
                        "{}   {:.1} MB",
                        ago(i.modified),
                        i.bytes as f64 / 1e6
                    )),
                    None => ui.label(RichText::new("empty").weak()),
                };
            });
        }
        },
    );
    layout::section(ui, shared, "states.rewind", "Rewind, and what a state holds", false, false, |ui| {
        let before = shared.settings.get().states;
        let mut s = before.clone();
        ui.checkbox(&mut s.rewind, "Keep a rewind buffer (a state every second)");
        ui.add_enabled_ui(s.rewind, |ui| {
            ui.add(
                egui::Slider::new(&mut s.rewind_seconds, 10..=600)
                    .suffix(" s")
                    .text("History"),
            );
        });
        if s.rewind {
            layout::note(
                ui,
                format!(
                    "Held now: {} s of play (at most {} MiB).",
                    states::rewind_seconds(),
                    states::REWIND_MEMORY_MIB
                ),
            );
        }
        layout::note(
            ui,
            "A state holds the whole machine, the memory card included: loading one puts the card back as it was when the state was saved. The card as it is now is backed up first (see Saved data, Memory card). Cheats and mods you have switched on are applied again after a load.",
        );
        if s != before {
            shared.settings.update(|x| x.states = s);
        }
    });
}

fn help(ui: &mut egui::Ui, shared: &Shared) {
    if let Some(text) = shared.unverified() {
        ui.add(egui::Label::new(RichText::new(text).color(crate::theme::WARN)).wrap());
        ui.add_space(6.0);
    }
    layout::section(ui, shared, "help.keys", "Keys and navigation", true, false, |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.label("F1 / Guide / Back: open or close this menu; the game sees no input.");
        ui.label("PgUp/PgDn or LB/RB: group.  Left/Right: page.  Up/Down: rows.");
        ui.label("Enter or A: open or press.  Esc or B: close.  Mouse side buttons: group.");
        ui.label("Tab / right stick: fast-forward.  ` / left stick: slow.  F12 shot, F10 video.");
    });
    layout::section(ui, shared, "help.about", "About and playtime", false, false, |ui| {
        ui.label(format!(
            "Playtime: {}",
            fepor_core::playtime::format(shared.playtime_secs())
        ));
        layout::note(ui, "Counted while the game runs with this menu closed.");
        ui.label(format!("Data folder: {}", shared.data_dir.display()));
        ui.label(format!(
            "Settings: {}",
            fepor_core::settings::path_in(&shared.data_dir).display()
        ));
        ui.label(format!(
            "Bindings: {}",
            shared.data_dir.join("input.toml").display()
        ));
        layout::note(
            ui,
            "FEPOR_FPS_MULT, FEPOR_RES and FEPOR_ASPECT override the saved video settings for one run.",
        );
    });
    layout::section(ui, shared, "help.discord", "Discord", false, false, |ui| {
        let before = shared.settings.get().presence;
        let mut on = before.enabled;
        ui.checkbox(&mut on, "Discord rich presence");
        if on != before.enabled {
            shared.settings.update(|x| x.presence.enabled = on);
        }
        layout::note(
            ui,
            if before.client_id.is_empty() {
                "Off by default; nothing is sent. It also needs presence.client_id in settings.toml."
            } else {
                "Shows that you are playing and for how long, to a running Discord client. Nothing else is sent."
            },
        );
    });
    layout::section(ui, shared, "help.developer", "Developer tools", false, false, |ui| {
        let mut developer = shared.settings.get().developer;
        if ui
            .checkbox(
                &mut developer,
                "Developer tools (adds the Memory page under Extras: read, write and search guest RAM)",
            )
            .changed()
        {
            shared.settings.update(|x| x.developer = developer);
        }
    });
    layout::section(ui, shared, "help.report", "Bug report", false, false, |ui| {
        if ui.button("Make bug report").clicked() {
            shared.request_report();
        }
        layout::note(
            ui,
            "A zip with the log, settings, bindings, system and game state and the picture on screen. No saves, no game data; names, paths and addresses are anonymised. Attach it to the report.",
        );
        let message = shared.report_message();
        if !message.is_empty() {
            ui.label(message);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gci(blocks: usize) -> Vec<u8> {
        vec![0u8; 0x40 + 0x2000 * blocks]
    }

    #[test]
    fn only_whole_block_saves_are_queued_and_the_rest_is_reported() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let good = src.path().join("01-GFEP-FIREEMBLEM8.gci");
        let bad = src.path().join("notes.gci");
        std::fs::write(&good, gci(19)).unwrap();
        std::fs::write(&bad, b"hello").unwrap();
        let imports = dst.path().join("imports");
        let msg = queue_imports(&[good, bad], &imports);
        assert!(msg.starts_with("1 save(s) queued"), "{msg}");
        assert!(msg.contains("notes.gci: not a GameCube save"), "{msg}");
        assert_eq!(
            pending_imports(&imports),
            vec!["01-GFEP-FIREEMBLEM8.gci".to_string()]
        );
    }

    #[test]
    fn choosing_nothing_says_nothing() {
        let dst = tempfile::tempdir().unwrap();
        assert_eq!(queue_imports(&[], dst.path()), "");
    }

    // ---- the layout, driven with synthetic input (no window)

    use fepor_core::settings::{Settings, SettingsHandle, StatsMode};
    use fepor_input::Controls;
    use std::sync::{Arc, Mutex};

    struct Harness {
        ctx: egui::Context,
        st: UiState,
        shared: Arc<Shared>,
        size: egui::Vec2,
        dir: tempfile::TempDir,
    }

    impl Harness {
        fn new(width: f32, page: Page) -> Harness {
            let dir = tempfile::tempdir().unwrap();
            let settings =
                SettingsHandle::new(Settings::default(), fepor_core::settings::path_in(dir.path()));
            Harness::with(dir, settings, width, page)
        }

        fn with(dir: tempfile::TempDir, settings: SettingsHandle, width: f32, page: Page) -> Harness {
            let controls = Arc::new(Mutex::new(Controls::new(dir.path().join("input.toml"))));
            let shared = Shared::new(settings, controls, dir.path().into());
            shared.set_open(true);
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut h = Harness {
                ctx,
                st: UiState::new(page),
                shared,
                size: egui::vec2(width, 480.0),
                dir,
            };
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = self.st.run(&self.ctx, raw, &self.shared, true, StatsMode::Off);
            out.textures_delta.clear();
        }

        /// Like the window thread: the shared queue's events (pad, keys) go to the next frame.
        fn frame_with_input(&mut self) {
            let events = self.shared.take_events();
            self.frame(events);
        }

        fn key(&mut self, key: egui::Key) {
            for pressed in [true, false] {
                self.frame(vec![egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers: Default::default(),
                }]);
            }
        }

        fn pad(&mut self, source: &str) {
            self.shared.gamepad_input(source, 1.0);
            self.frame_with_input();
            self.shared.gamepad_input(source, 0.0);
            self.frame_with_input();
        }

        fn rect(&self, hit: &Hit) -> egui::Rect {
            self.st
                .hits
                .iter()
                .find(|(h, _)| h == hit)
                .unwrap_or_else(|| panic!("{hit:?} was not drawn: {:?}", self.st.hits))
                .1
        }

        fn click(&mut self, hit: Hit) {
            let pos = self.rect(&hit).center();
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }]);
            }
            // the page of the new tab is drawn on the next frame
            self.frame(vec![]);
        }

        fn focused(&self) -> Option<egui::Id> {
            self.ctx.memory(|m| m.focused())
        }

        /// Every widget that senses the mouse or takes focus on the page shown, apart from the tabs.
        fn widgets(&self) -> Vec<(egui::Id, egui::Rect, egui::Sense)> {
            let tabs: Vec<egui::Id> = self.st.tab_ids.iter().map(|(_, id)| *id).collect();
            self.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, rects)| rects)
                    .filter(|w| w.enabled && w.visible && (w.sense.interactive() || w.sense.is_focusable()))
                    .filter(|w| !tabs.contains(&w.id))
                    .map(|w| (w.id, w.rect, w.sense))
                    .collect()
            })
        }

        /// Open every section of the page, nested ones too.
        fn open_all_sections(&mut self) {
            for _ in 0..4 {
                let ids: Vec<String> = self
                    .st
                    .hits
                    .iter()
                    .filter_map(|(h, _)| if let Hit::Section(id) = h { Some(id.clone()) } else { None })
                    .collect();
                for id in ids {
                    layout::set_open(&self.shared, &id, true);
                }
                self.frame(vec![]);
                self.frame(vec![]);
            }
        }

        fn section_open(&self, id: &str, default: bool) -> bool {
            layout::is_open(&self.shared, id, default)
        }
    }

    #[test]
    fn the_group_tabs_stay_on_one_line_at_every_window_width() {
        for width in [380.0, 480.0, 608.0, 640.0, 800.0, 1280.0] {
            for page in [Page::Video, Page::Cheats, Page::Memory] {
                let h = Harness::new(width, page);
                let tabs: Vec<_> = h
                    .st
                    .hits
                    .iter()
                    .filter(|(hit, _)| matches!(hit, Hit::Group(_)))
                    .map(|(_, r)| *r)
                    .collect();
                assert_eq!(tabs.len(), 7, "{width}");
                let y = tabs[0].top();
                assert!(tabs.iter().all(|r| r.top() == y), "wrapped at {width}");
                // inside the panel's margin, in order, not overlapping
                assert!(tabs[0].left() >= 17.0, "{width}");
                assert!(tabs[6].right() <= width - 17.0, "{width}: {:?}", tabs[6]);
                assert!(tabs.windows(2).all(|w| w[0].right() < w[1].left()), "{width}");
                // and so are the pills under them
                let pills: Vec<_> = h
                    .st
                    .hits
                    .iter()
                    .filter(|(hit, _)| matches!(hit, Hit::Page(_)))
                    .map(|(_, r)| *r)
                    .collect();
                assert!(pills.iter().all(|r| r.top() == pills[0].top()), "{width}");
                assert!(pills.last().unwrap().right() <= width - 17.0, "{width}");
            }
        }
    }

    #[test]
    fn groups_with_one_page_have_no_pill_row() {
        for page in [Page::Audio, Page::Help, Page::Quit] {
            let h = Harness::new(640.0, page);
            assert!(h.st.hits.iter().all(|(hit, _)| !matches!(hit, Hit::Page(_))));
        }
        let h = Harness::new(640.0, Page::Card);
        let pills: Vec<_> = h.st.hits.iter().filter(|(hit, _)| matches!(hit, Hit::Page(_))).collect();
        assert_eq!(pills.len(), 2);
    }

    #[test]
    fn the_shoulder_buttons_step_through_the_groups_and_the_group_remembers_its_page() {
        let mut h = Harness::new(640.0, Page::Video);
        h.click(Hit::Page(Page::Capture));
        assert_eq!(h.st.page, Page::Capture);
        h.pad("rightshoulder");
        assert_eq!(h.st.page, Page::Audio);
        h.pad("rightshoulder");
        assert_eq!(h.st.page, Page::Controls);
        // and back: Display comes back at the page it was left on
        h.pad("leftshoulder");
        h.pad("leftshoulder");
        assert_eq!(h.st.page, Page::Capture);
        // all the way round: Display -> ... -> Quit -> Display
        let mut seen = vec![h.st.page.group()];
        for _ in 0..7 {
            h.pad("rightshoulder");
            seen.push(h.st.page.group());
        }
        assert_eq!(seen[0], seen[7]);
        for g in Group::ALL {
            assert!(seen.contains(&g), "{g:?}");
        }
        // left from Display is Quit
        let mut h = Harness::new(640.0, Page::Video);
        h.pad("leftshoulder");
        assert_eq!(h.st.page, Page::Quit);
    }

    #[test]
    fn left_and_right_change_the_page_while_the_focus_is_on_the_pills() {
        let mut h = Harness::new(640.0, Page::Video);
        // nothing is focused yet: the arrows go to the pills
        assert_eq!(h.st.focus, Focus::None);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Speed);
        assert_eq!(h.st.focus, Focus::Page, "the new pill has the focus");
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Capture);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Video, "wraps round");
        h.key(egui::Key::ArrowLeft);
        assert_eq!(h.st.page, Page::Capture);
        // a shoulder button puts the focus on the new group's pills
        h.pad("rightshoulder");
        h.pad("rightshoulder");
        assert_eq!(h.st.page, Page::Controls);
        assert_eq!(h.st.focus, Focus::Page);
        h.pad("dpright");
        assert_eq!(h.st.page, Page::Language);
        h.pad("dpleft");
        assert_eq!(h.st.page, Page::Controls);
    }

    #[test]
    fn the_memory_page_is_a_pill_only_with_the_developer_option() {
        let mut h = Harness::new(640.0, Page::Mods);
        h.key(egui::Key::ArrowRight);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Mods, "Mods, Cheats, then round again");
        h.shared.settings.update(|s| s.developer = true);
        h.frame(vec![]);
        h.key(egui::Key::ArrowRight);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Memory);
    }

    #[test]
    fn every_page_can_be_reached_with_the_pad_alone() {
        for developer in [false, true] {
            let mut h = Harness::new(640.0, Page::Video);
            h.shared.settings.update(|s| s.developer = developer);
            h.frame(vec![]);
            let mut seen = std::collections::BTreeSet::new();
            for _ in Group::ALL {
                let first = h.st.page;
                seen.insert(first.label());
                for _ in 0..3 {
                    h.pad("dpright");
                    seen.insert(h.st.page.label());
                }
                h.pad("rightshoulder");
            }
            let expected: std::collections::BTreeSet<_> = Page::ALL
                .iter()
                .filter(|p| **p != Page::Memory || developer)
                .map(|p| p.label())
                .collect();
            assert_eq!(seen, expected, "developer {developer}");
        }
    }

    #[test]
    fn every_page_can_be_reached_with_the_mouse() {
        let mut h = Harness::new(640.0, Page::Video);
        h.shared.settings.update(|s| s.developer = true);
        h.frame(vec![]);
        for g in Group::ALL {
            h.click(Hit::Group(g));
            assert_eq!(h.st.page.group(), g);
            for p in g.pages() {
                if g.pages().len() > 1 {
                    h.click(Hit::Page(*p));
                }
                assert_eq!(h.st.page, *p);
            }
        }
    }

    #[test]
    fn the_arrows_belong_to_the_widget_once_the_focus_is_in_the_page() {
        let mut h = Harness::new(640.0, Page::Video);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Speed);
        h.key(egui::Key::ArrowLeft);
        assert_eq!(h.st.page, Page::Video);
        // down: the first section header; down again: the frame rate dropdown
        h.key(egui::Key::ArrowDown);
        assert_eq!(h.st.focus, Focus::Section);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Video, "Right on a section does not change the page");
        h.key(egui::Key::ArrowDown);
        assert_eq!(h.st.focus, Focus::Other);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Video);
        assert_eq!(h.shared.settings.get().video.frame_multiplier, 2, "the dropdown took it: 120 fps");
        // up to the pills again, where Right is a page
        h.key(egui::Key::ArrowUp);
        h.key(egui::Key::ArrowUp);
        assert_eq!(h.st.focus, Focus::Page);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page, Page::Speed);
    }

    #[test]
    fn up_from_the_pills_reaches_the_group_tabs_where_left_and_right_change_the_group() {
        let mut h = Harness::new(640.0, Page::Video);
        h.key(egui::Key::ArrowRight);
        h.key(egui::Key::ArrowUp);
        assert_eq!(h.st.focus, Focus::Group);
        h.key(egui::Key::ArrowRight);
        assert_eq!(h.st.page.group(), Group::Sound);
        assert_eq!(h.st.focus, Focus::Group, "the focus stays on the tabs");
        h.key(egui::Key::ArrowLeft);
        h.key(egui::Key::ArrowLeft);
        assert_eq!(h.st.page.group(), Group::Quit);
    }

    #[test]
    fn enter_and_the_pad_a_button_open_and_close_the_focused_section_and_it_is_remembered() {
        let mut h = Harness::new(640.0, Page::Video);
        assert!(h.section_open("video.picture", true));
        assert!(!h.section_open("video.fsr", false));
        h.key(egui::Key::ArrowDown);
        assert_eq!(h.st.focus, Focus::Page, "the first Down enters at the pills");
        h.key(egui::Key::ArrowDown);
        assert_eq!(h.st.focus, Focus::Section);
        h.key(egui::Key::Enter);
        assert!(!h.section_open("video.picture", true), "Enter closed the focused section");
        h.pad("a");
        assert!(h.section_open("video.picture", true), "A opened it again");
        h.key(egui::Key::Enter);
        // the next one down: the FSR section (the Picture section has no focusable rows left when closed)
        h.key(egui::Key::ArrowDown);
        h.pad("a");
        assert!(h.section_open("video.fsr", false));
        // what was chosen is in settings.toml: a new run starts with it
        let again = SettingsHandle::load(h.dir.path());
        let sections = again.get().overlay.sections;
        assert_eq!(sections.get("video.picture"), Some(&false));
        assert_eq!(sections.get("video.fsr"), Some(&true));
    }

    #[test]
    fn clicking_a_section_header_toggles_it_and_the_choice_survives_a_restart() {
        let mut h = Harness::new(640.0, Page::Video);
        h.click(Hit::Section("video.filters".into()));
        assert!(h.section_open("video.filters", false));
        h.click(Hit::Section("video.picture".into()));
        assert!(!h.section_open("video.picture", true));
        // "restart": a new settings handle, new overlay state
        let Harness { dir, .. } = h;
        let settings = SettingsHandle::load(dir.path());
        let mut h = Harness::with(dir, settings, 640.0, Page::Video);
        assert!(h.section_open("video.filters", false));
        assert!(!h.section_open("video.picture", true));
        // and the page draws them so: the filters section shows its rows, which push the next header down
        let before = h.rect(&Hit::Section("video.window".into())).top();
        h.click(Hit::Section("video.filters".into()));
        let after = h.rect(&Hit::Section("video.window".into())).top();
        assert!(after < before, "closing the filters section pulls the next one up");
    }

    #[test]
    fn a_page_is_not_scrolled_at_the_default_size_with_its_sections_collapsed() {
        // the Video page, 640x480: every section header is on screen without scrolling
        let h = Harness::new(640.0, Page::Video);
        for id in ["video.picture", "video.fsr", "video.filters", "video.window", "video.stats"] {
            let r = h.rect(&Hit::Section(id.into()));
            assert!(r.bottom() < 480.0 - 40.0, "{id} at {r:?}");
        }
    }

    #[test]
    fn tab_moves_the_focus_through_the_rows() {
        let mut h = Harness::new(640.0, Page::Video);
        assert_eq!(h.st.focus, Focus::None);
        h.key(egui::Key::Tab);
        assert_ne!(h.st.focus, Focus::None);
    }

    #[test]
    fn the_pad_alone_reaches_and_presses_the_quit_button() {
        let mut h = Harness::new(640.0, Page::Video);
        // LB from Display: the Quit group
        h.pad("leftshoulder");
        assert_eq!(h.st.page, Page::Quit);
        let button = |h: &Harness| h.ctx.memory(|m| m.focused());
        let mut reached = false;
        for _ in 0..4 {
            h.pad("dpdown");
            if h.st.focus == Focus::Other {
                reached = true;
                break;
            }
        }
        assert!(reached, "Down never left the tab row: focus {:?}", h.st.focus);
        assert!(button(&h).is_some());
        assert!(!h.shared.quit_called.load(std::sync::atomic::Ordering::SeqCst));
        h.pad("a");
        assert!(h.shared.quit_called.load(std::sync::atomic::Ordering::SeqCst), "A did not quit");
    }

    /// What the pad does on the page shown, widget by widget: Down from the tabs, then every widget with
    /// Left / Right / Up / Down from the ones reached, as the player would.
    struct Walk {
        /// The widgets of the page that can take focus, in screen order.
        widgets: Vec<(egui::Id, egui::Rect, egui::Sense)>,
        /// What Down from the tabs reached, in order (ids of the page's widgets).
        down: Vec<egui::Id>,
        reached: std::collections::HashSet<egui::Id>,
    }

    impl Harness {
        fn focus_on(&mut self, id: egui::Id) {
            self.ctx.memory_mut(|m| m.request_focus(id));
            self.frame(vec![]);
        }

        fn walk(&mut self) -> Walk {
            self.size.y = 4000.0;
            self.open_all_sections();
            let mut widgets: Vec<_> = self
                .widgets()
                .into_iter()
                .filter(|(_, _, s)| s.is_focusable())
                                .collect();
            widgets.sort_by(|a, b| (a.1.top(), a.1.left()).partial_cmp(&(b.1.top(), b.1.left())).unwrap());
            let on_page: std::collections::HashSet<_> = widgets.iter().map(|w| w.0).collect();
            // Down from the tabs, as the player does after opening the menu
            if let Some(id) = self.focused() {
                self.ctx.memory_mut(|m| m.surrender_focus(id));
            }
            self.frame(vec![]);
            let mut down = Vec::new();
            let mut last = None;
            for _ in 0..400 {
                self.pad("dpdown");
                let now = self.focused();
                if now == last {
                    break;
                }
                last = now;
                if let Some(id) = now.filter(|id| on_page.contains(id)) {
                    down.push(id);
                }
            }
            let mut reached: std::collections::HashSet<_> = down.iter().copied().collect();
            // and sideways / back up from each widget reached
            let mut todo: Vec<_> = down.clone();
            while let Some(from) = todo.pop() {
                for dir in ["dpright", "dpleft", "dpup", "dpdown"] {
                    self.focus_on(from);
                    self.pad(dir);
                    if let Some(id) = self.focused().filter(|id| on_page.contains(id)) {
                        if reached.insert(id) {
                            todo.push(id);
                        }
                    }
                }
            }
            Walk { widgets, down, reached }
        }
    }

    /// Put something in every list of every page: cheats, the character, backups, imports, states, mods.
    fn fill_the_lists(h: &Harness) {
        let data = h.dir.path();
        // the card, its backups and the imports waiting
        let card = data.join("memcards").join("slot_a.raw");
        std::fs::create_dir_all(card.parent().unwrap()).unwrap();
        std::fs::write(&card, vec![0u8; 0x80000]).unwrap();
        let backups = memcard::backups_dir(data);
        std::fs::create_dir_all(&backups).unwrap();
        for stamp in [1_700_000_000u64, 1_700_000_100] {
            std::fs::write(backups.join(format!("slot_a.{stamp:010}.raw")), vec![0u8; 0x80000]).unwrap();
        }
        let imports = data.join("imports");
        std::fs::create_dir_all(&imports).unwrap();
        for name in ["one.gci", "two.gci.failed", memcard::RAW_IMPORT] {
            std::fs::write(imports.join(name), b"x").unwrap();
        }
        *h.shared.card_path.lock().unwrap() = Some(card);
        // the save states
        fepor_core::states::set_dir(data.join("states"));
        fepor_core::states::write_file(&fepor_core::states::slot_path(1).unwrap(), b"GFEE01\0\0", b"state").unwrap();
        // two mods and a broken one
        for (name, extra) in [("alpha", ""), ("beta", "")] {
            let dir = data.join("mods").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("mod.toml"),
                format!("name = \"{name}\"\nversion = \"1\"\nauthor = \"me\"\ngame_id = \"GFEE01\"\n{extra}"),
            )
            .unwrap();
        }
        // the cheats of the running game, and a character sheet
        h.shared.cheats.set_game("GFEP01", true, vec![]);
        h.shared.cheats.run_requests(&mut vec![0u8; 0x0200_0000]);
    }

    #[test]
    fn every_widget_of_every_page_takes_pad_focus_in_a_sensible_order() {
        let mut h = Harness::new(640.0, Page::Video);
        h.shared.settings.update(|s| s.developer = true);
        fill_the_lists(&h);
        // what a player typed: the Apply buttons and the memory writer are only enabled then
        for c in h.shared.cheats.list() {
            h.st.cheat_amounts.insert(c.key, "5".into());
        }
        h.st.memory.type_address_and_value("0x80001000", "5");
        {
            use fepor_core::memwatch::{Hit, Published, ScanInfo, Width};
            let hit = |addr| Hit { addr, at_scan: 1, now: 2 };
            h.shared.memory.publish(Published {
                game: Some("GFEE01".into()),
                scan: Some(ScanInfo { width: Some(Width::U32), count: 2, hits: vec![hit(0x8000_1000), hit(0x8000_1004)] }),
                watches: vec![(0x8000_1000, Width::U32, Some(2)), (0x8000_1004, Width::U32, None)],
                ..Default::default()
            });
        }
        let mut problems = Vec::new();
        for page in Page::ALL {
            h.st.select(page);
            h.frame(vec![]);
            h.frame(vec![]);
            let w = h.walk();
            assert!(!w.widgets.is_empty(), "{page:?} has no widget");
            for (id, r, s) in &w.widgets {
                if !w.reached.contains(id) {
                    problems.push(format!("{page:?}: {r:?} {s:?} cannot take the pad focus"));
                }
                if !s.senses_click() && !s.senses_drag() {
                    problems.push(format!("{page:?}: {r:?} takes focus but does nothing ({s:?})"));
                }
            }
            // top to bottom: every Down goes lower
            let rect = |id: &egui::Id| w.widgets.iter().find(|x| x.0 == *id).unwrap().1;
            for pair in w.down.windows(2) {
                if rect(&pair[1]).center().y <= rect(&pair[0]).center().y {
                    problems.push(format!("{page:?}: Down went from {:?} to {:?}", rect(&pair[0]), rect(&pair[1])));
                }
            }
        }
        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    }

    /// The Controls page with a gamepad plugged in: the pad alone reaches every setting, the rumble's
    /// strength and its Test button included, and they leave the walk when the rumble is turned off.
    #[test]
    fn the_pad_alone_reaches_every_controller_setting_and_the_rumble_test() {
        let mut h = Harness::new(640.0, Page::Controls);
        let walk = |h: &mut Harness| {
            h.st.select(Page::Controls);
            h.frame(vec![]);
            h.frame(vec![]);
            let w = h.walk();
            let missed: Vec<_> = w.widgets.iter().filter(|(id, ..)| !w.reached.contains(id)).collect();
            assert!(missed.is_empty(), "the pad cannot reach {missed:?}");
            w.widgets.len()
        };
        let without_pad = walk(&mut h);
        h.shared.controls.lock().unwrap().device_added(fepor_input::DeviceInfo {
            id: 1,
            guid: "model".into(),
            name: "Test pad".into(),
        });
        let with_pad = walk(&mut h);
        // the pad list adds a radio, the enabled Test button one more
        assert!(with_pad >= without_pad + 2, "{without_pad} -> {with_pad}");
        {
            let mut c = h.shared.controls.lock().unwrap();
            let t = c.tuning();
            c.set_tuning(fepor_input::Tuning { rumble: false, ..t });
        }
        let rumble_off = walk(&mut h);
        // no strength slider (the bar and its value box) and no Test button while the rumble is off
        assert!(rumble_off + 2 <= with_pad, "{with_pad} -> {rumble_off}");
        // the settings themselves took effect
        let c = h.shared.controls.lock().unwrap();
        assert!(!c.tuning().rumble && c.tuning().gate == Gate::Square);
    }

    fn plug_in_a_pad(h: &Harness) {
        h.shared.controls.lock().unwrap().device_added(fepor_input::DeviceInfo {
            id: 1,
            guid: "model".into(),
            name: "Test pad".into(),
        });
    }

    /// The game loop gives the controls what the overlay leaves (it takes nothing while one input is captured).
    fn press_on_the_pad(h: &Harness, source: &str) {
        assert!(!h.shared.gamepad_input(source, 1.0), "{source} must reach the controls");
        let mut c = h.shared.controls.lock().unwrap();
        c.pad_input(1, source, 1.0);
        c.pad_input(1, source, 0.0);
    }

    /// A capture by a press that is not released yet.
    fn press_held_on_the_pad(h: &Harness, source: &str) {
        assert!(!h.shared.gamepad_input(source, 1.0));
        h.shared.controls.lock().unwrap().pad_input(1, source, 1.0);
    }

    #[test]
    fn the_pad_alone_changes_one_button_clears_another_and_gives_up_with_back() {
        use fepor_input::Action;
        let mut h = Harness::new(640.0, Page::Controls);
        plug_in_a_pad(&h);
        h.size.y = 4000.0;
        h.frame(vec![]);
        h.frame(vec![]);
        let row = |a: Action| egui::Id::unique(("pad row", a.label()));
        let sources = |h: &Harness, a: Action| {
            h.shared.controls.lock().unwrap().gamepad_sources_of(a).into_iter().map(String::from).collect::<Vec<_>>()
        };
        h.focus_on(row(Action::Z));
        assert_eq!(h.st.focus, Focus::Buttons, "the hint line speaks of the list");
        // A on the row listens for the next input of the pad
        h.pad("a");
        h.frame(vec![]);
        assert_eq!(h.shared.controls.lock().unwrap().remap_target(), Some((false, Action::Z)));
        assert_eq!(h.st.focus, Focus::Capture);
        press_on_the_pad(&h, "y");
        assert_eq!(sources(&h, Action::Z), ["y"]);
        // X clears the button that has the focus
        h.frame(vec![]);
        h.focus_on(row(Action::Z));
        h.pad("x");
        assert!(sources(&h, Action::Z).is_empty());
        // Back gives up and leaves the binding as it was
        let before = sources(&h, Action::B);
        h.focus_on(row(Action::B));
        h.pad("a");
        h.frame(vec![]);
        assert!(h.shared.controls.lock().unwrap().is_remapping());
        press_on_the_pad(&h, "back");
        assert!(!h.shared.controls.lock().unwrap().is_remapping());
        assert_eq!(sources(&h, Action::B), before);
    }

    #[test]
    fn an_input_held_for_a_capture_does_not_move_the_menu_until_it_is_released() {
        use fepor_input::Action;
        let mut h = Harness::new(640.0, Page::Controls);
        plug_in_a_pad(&h);
        h.size.y = 4000.0;
        h.frame(vec![]);
        h.frame(vec![]);
        h.focus_on(egui::Id::unique(("pad row", Action::Z.label())));
        h.pad("a");
        h.frame(vec![]);
        // the stick pushed down is captured, and goes on reporting while it is held
        press_held_on_the_pad(&h, "lefty+");
        assert!(!h.shared.controls.lock().unwrap().is_remapping());
        for v in [0.9, 1.0, 0.8] {
            assert!(h.shared.gamepad_input("lefty+", v), "taken, not given to the game");
            assert!(h.shared.take_events().is_empty(), "no navigation key from a held capture");
        }
        // released, it navigates again
        assert!(h.shared.gamepad_input("lefty+", 0.0));
        h.shared.gamepad_input("lefty+", 1.0);
        assert!(!h.shared.take_events().is_empty());
    }

    #[test]
    fn giving_b_to_a_button_does_not_close_the_overlay() {
        use fepor_input::Action;
        let mut h = Harness::new(640.0, Page::Controls);
        plug_in_a_pad(&h);
        h.size.y = 4000.0;
        h.frame(vec![]);
        h.frame(vec![]);
        h.focus_on(egui::Id::unique(("pad row", Action::Z.label())));
        h.pad("a");
        h.frame(vec![]);
        press_held_on_the_pad(&h, "b");
        assert_eq!(h.shared.controls.lock().unwrap().gamepad_bindings().get("b"), Some(&Action::Z));
        // the press shows up again and the release follows: neither closes the menu
        assert!(h.shared.gamepad_input("b", 1.0));
        assert!(h.shared.gamepad_input("b", 0.0));
        assert!(h.shared.is_open());
        // a later press of B closes it as before
        h.shared.gamepad_input("b", 1.0);
        assert!(!h.shared.is_open());
    }

    #[test]
    fn the_guided_setup_runs_from_the_pad_and_ends_on_a_summary_left_with_a() {
        use fepor_input::Action;
        let mut h = Harness::new(640.0, Page::Controls);
        plug_in_a_pad(&h);
        h.size.y = 4000.0;
        h.frame(vec![]);
        h.frame(vec![]);
        // Y from the list starts it, and the panel shows the steps instead of the page
        h.focus_on(egui::Id::unique(("pad row", Action::A.label())));
        h.pad("y");
        h.frame(vec![]);
        let v = h.shared.controls.lock().unwrap().remap_view().expect("the setup started");
        assert!((v.guided, v.index, v.total) == (true, 0, Action::ALL.len()));
        assert!(h.st.hits.is_empty(), "no tabs while the setup asks");
        for n in 0..Action::ALL.len() {
            press_on_the_pad(&h, &format!("extra{n}"));
            h.frame(vec![]);
        }
        assert!(h.st.buttons.summary, "the summary follows the last button");
        assert!(h.shared.controls.lock().unwrap().remap_view().is_none());
        // Done has the focus: A leaves the summary for the page
        h.pad("a");
        h.frame(vec![]);
        assert!(!h.st.buttons.summary);
        assert!(!h.st.hits.is_empty(), "the tabs are back");
    }

    /// The page's focusable widgets in screen order, with every section open and a tall window.
    fn page_in_order(h: &mut Harness, page: Page) -> Vec<(egui::Id, egui::Rect, egui::Sense)> {
        h.st.select(page);
        h.size.y = 4000.0;
        h.frame(vec![]);
        h.open_all_sections();
        let mut w: Vec<_> = h.widgets().into_iter().filter(|(_, _, s)| s.is_focusable()).collect();
        w.sort_by(|a, b| (a.1.top(), a.1.left()).partial_cmp(&(b.1.top(), b.1.left())).unwrap());
        w
    }

    #[test]
    fn the_empty_native_list_never_claims_the_eu_game_has_no_cheats() {
        let (t, warn) = no_native_message("GFEP01", true);
        assert!(warn && t == "Built-in cheats are off: this build is not a verified version (see Help).");
        assert_eq!(no_native_message("GFEE01", false), ("No built-in cheats for GFEE01 yet.".into(), false));
        assert!(!no_native_message("GFEP01", false).0.contains("not a verified"));
        let h = Harness::new(640.0, Page::Cheats);
        h.shared.cheats.set_game("GFEP01", false, vec![]);
        assert!(h.shared.cheats.builtin_off());
        h.shared.cheats.set_game("GFEP01", true, vec![]);
        assert!(!h.shared.cheats.builtin_off());
        h.shared.cheats.set_game("GFEE01", false, vec![]);
        assert!(!h.shared.cheats.builtin_off(), "nothing shipped, nothing switched off");
    }

    #[test]
    fn a_on_the_pad_presses_buttons_and_flips_checkboxes() {
        let mut h = Harness::new(640.0, Page::Help);
        fill_the_lists(&h);
        // Help: four section headers, the Discord box, the developer box, the report button
        let w = page_in_order(&mut h, Page::Help);
        assert_eq!(w.len(), 8);
        assert!(!h.shared.settings.get().presence.enabled);
        h.focus_on(w[3].0);
        h.pad("a");
        assert!(h.shared.settings.get().presence.enabled, "A ticked the Discord checkbox");
        h.pad("a");
        assert!(!h.shared.settings.get().presence.enabled, "and unticked it");
        h.focus_on(w[7].0);
        h.pad("a");
        assert!(h.shared.take_report_request(), "A pressed Make bug report");
        // the Mods page: Down on the first mod moves it below the second
        let w = page_in_order(&mut h, Page::Mods);
        let names = |h: &Harness| {
            fepor_core::mods::ModList::load(h.dir.path()).entries.iter().map(|e| e.m.manifest.name.clone()).collect::<Vec<_>>()
        };
        let before = names(&h);
        // header, box 1, Down 1, box 2, Up 2
        assert_eq!(w.len(), 5);
        h.focus_on(w[2].0);
        h.pad("a");
        h.frame(vec![]);
        let mut after = names(&h);
        after.reverse();
        assert_eq!(before, after, "A on the first mod's Down button swapped the two");
    }

    #[test]
    fn a_text_field_takes_the_focus_from_the_pad_and_then_the_typing_of_the_keyboard() {
        let mut h = Harness::new(640.0, Page::Cheats);
        fill_the_lists(&h);
        let w = page_in_order(&mut h, Page::Cheats);
        // the fields are the widgets that sense click and drag but are not sliders
        let field = w.iter().find(|(_, _, s)| s.senses_click() && s.senses_drag()).expect("a field").0;
        h.focus_on(field);
        h.frame(vec![egui::Event::Text("7".into())]);
        assert!(h.st.cheat_amounts.values().any(|v| v == "7"), "{:?}", h.st.cheat_amounts);
        h.frame(vec![]);
        // the pad leaves the field sideways and up or down
        h.pad("dpright");
        assert_ne!(h.focused(), Some(field), "Right moved on to the Apply button");
        h.pad("dpleft");
        assert_eq!(h.focused(), Some(field), "and Left came back");
        h.pad("dpdown");
        assert_ne!(h.focused(), Some(field), "Down left the field");
    }

    #[test]
    fn a_drop_down_opens_with_a_and_takes_its_choice_with_down_and_a() {
        let mut h = Harness::new(640.0, Page::Language);
        h.shared.settings.update(|s| s.game.language = fepor_core::settings::Language::ALL[0]);
        let w = page_in_order(&mut h, Page::Language);
        h.focus_on(w[1].0);
        h.pad("a");
        assert!(egui::Popup::is_any_open(&h.ctx), "A opened the list");
        // the first entry has the focus (the language shown), the next one is below it
        h.pad("dpdown");
        h.pad("dpdown");
        h.pad("a");
        h.frame(vec![]);
        assert_ne!(
            h.shared.settings.get().game.language,
            fepor_core::settings::Language::ALL[0],
            "Down and A chose the next language"
        );
    }

    #[test]
    fn the_frame_rate_list_closes_on_a_choice_and_the_pad_goes_on_down_the_page() {
        let mut h = Harness::new(640.0, Page::Video);
        // pills, section header, then the frame rate button
        h.pad("dpdown");
        h.pad("dpdown");
        h.pad("dpdown");
        h.pad("a");
        assert!(egui::Popup::is_any_open(&h.ctx), "A opened the list");
        h.pad("dpdown");
        h.pad("dpdown");
        h.pad("a");
        h.frame(vec![]);
        assert_eq!(h.shared.settings.get().video.frame_multiplier, 2, "the choice: 120 fps");
        assert!(!egui::Popup::is_any_open(&h.ctx), "the choice closed the list");
        let on_button = h.ctx.memory(|m| m.focused());
        h.pad("dpdown");
        assert_ne!(h.ctx.memory(|m| m.focused()), on_button, "Down left the frame rate button");
        h.pad("dpup");
        assert_eq!(h.ctx.memory(|m| m.focused()), on_button, "and Up came back to it");
    }

    #[test]
    fn b_closes_the_overlay_from_the_quit_page_and_a_there_does_not_quit_before_the_button_is_reached() {
        let mut h = Harness::new(640.0, Page::Quit);
        h.pad("a");
        assert!(!h.shared.quit_called.load(std::sync::atomic::Ordering::SeqCst), "A on nothing does nothing");
        h.pad("dpdown");
        h.pad("a");
        assert!(!h.shared.quit_called.load(std::sync::atomic::Ordering::SeqCst), "A on the Quit tab does nothing");
        assert!(h.shared.is_open());
        h.pad("b");
        assert!(!h.shared.is_open(), "B closed the overlay");
        assert!(!h.shared.quit_called.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn up_from_the_first_widget_of_a_single_page_group_goes_back_to_its_tab() {
        for page in [Page::Quit, Page::Help] {
            let mut h = Harness::new(640.0, page);
            h.pad("dpdown");
            h.pad("dpdown");
            assert_ne!(h.st.focus, Focus::Group, "{page:?}: Down left the tab");
            h.pad("dpup");
            assert_eq!(h.st.focus, Focus::Group, "{page:?}: Up came back to the tab");
            h.pad("dpright");
            assert_eq!(h.st.page.group(), Group::ALL[(Group::ALL.iter().position(|g| *g == page.group()).unwrap() + 1) % Group::ALL.len()]);
        }
    }

    #[test]
    fn the_focus_follows_the_pad_down_a_long_page() {
        // the Controls page is far taller than the window: Down to the last widget scrolls it into view
        let mut h = Harness::new(640.0, Page::Controls);
        h.open_all_sections();
        let mut last = None;
        for _ in 0..200 {
            h.pad("dpdown");
            if h.focused() == last {
                break;
            }
            last = h.focused();
            // the scroll to the widget is made by the next frame
            for _ in 0..30 {
                h.frame(vec![]);
            }
            let Some(rect) = h.widgets().into_iter().find(|(id, _, _)| Some(*id) == last).map(|w| w.1) else {
                continue; // a tab
            };
            // the footer line starts at about 453: a focused widget is above it (and below the tabs)
            assert!(rect.bottom() <= 470.0 && rect.top() >= 100.0, "focus at {rect:?} is off screen");
        }
    }

    #[test]
    fn the_hint_names_the_keys_of_the_device_in_use_and_fits_one_line() {
        use crate::shared::Input;
        assert!(layout::hint(Focus::Page, Input::Pad).contains("LB/RB group"));
        assert!(layout::hint(Focus::Page, Input::Pad).contains("Left/Right page in the group"));
        assert!(layout::hint(Focus::Section, Input::Pad).contains("A open/close section"));
        assert!(layout::hint(Focus::Page, Input::Keyboard).contains("PgUp/PgDn group"));
        assert!(layout::hint(Focus::Other, Input::Keyboard).contains("Left/Right change a value"));
        assert!(layout::hint(Focus::None, Input::Mouse).contains("Wheel scrolls"));
        for hint in layout::all_hints() {
            assert!(hint.chars().count() <= 82, "{hint}");
        }
    }
}
