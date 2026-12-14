//! Giving the buttons of the GameCube controller to the inputs of a gamepad, with the pad alone: the list of
//! the Controls page's "Gamepad buttons" section, the guided setup that asks for every button in turn, and
//! its summary (ADR 0098).
//!
//! The list is by GameCube button: Up / Down walk it, A listens for the next input of the pad, X clears the
//! button. The drawing beside it points at the button (or at its input, on a gamepad drawing) and is for the
//! mouse.

use egui::{Align2, Color32, FontId, Id, Painter, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use fepor_input::{Action, Controls, GlyphSet, RemapView};

use crate::{layout, pad, theme};

/// The state of the section that lives between frames.
#[derive(Default)]
pub struct ButtonsView {
    pad: pad::PadView,
    /// The gamepad input picked on the drawing of a gamepad (the mouse's way: input first).
    pub selected: Option<&'static str>,
    /// The button the list is on (focus or mouse), for the drawing to point at.
    pointed: Option<Action>,
    /// The height the list took last frame: how far the drawing may follow the scrolling.
    list_height: f32,
    /// The guided setup ran to its end: its summary is shown.
    pub summary: bool,
    /// The summary was just shown: its Done button takes the focus.
    summary_fresh: bool,
}

impl ButtonsView {
    /// A guided setup ran to its end: show what it did.
    pub fn show_summary(&mut self) {
        self.summary = true;
        self.summary_fresh = true;
        self.selected = None;
    }
}

const ROW_ALT: Color32 = Color32::from_rgb(0x0a, 0x2b, 0x22);
const ROW_WAITING: Color32 = Color32::from_rgb(0x7a, 0x5d, 0x1b);
const WARN_FILL: Color32 = Color32::from_rgb(0x3a, 0x2a, 0x12);
const ROW_HEIGHT: f32 = 22.0;

/// The colour of the button on the GameCube controller, for the dot before its name.
fn chip(a: Action) -> Color32 {
    let rgb = |r, g, b| Color32::from_rgb(r, g, b);
    match a {
        Action::A => rgb(0x3f, 0xbf, 0xa4),
        Action::B => rgb(0xd5, 0x22, 0x2c),
        Action::X | Action::Y => rgb(0xdc, 0xdd, 0xe3),
        Action::Z => rgb(0x3a, 0x4f, 0xc4),
        Action::Start => rgb(0xf1, 0xf1, 0xf4),
        Action::L | Action::R => rgb(0x6f, 0x6a, 0xa8),
        Action::DpadUp | Action::DpadDown | Action::DpadLeft | Action::DpadRight => rgb(0x9a, 0x9d, 0xaa),
        Action::StickUp | Action::StickDown | Action::StickLeft | Action::StickRight => rgb(0xd2, 0xd4, 0xda),
        Action::CUp | Action::CDown | Action::CLeft | Action::CRight => rgb(0xf0, 0xa8, 0x30),
    }
}

#[derive(Clone, Copy)]
enum Tint {
    /// At rest; `true` on every other row.
    Plain(bool),
    Hover,
    Focus,
    /// Listening for its input; the part of the waiting time that is left, for one button.
    Waiting(Option<f32>),
}

/// One row: the dot, the name of the GameCube button and the inputs of the pad that do it.
fn paint_row(painter: &Painter, rect: Rect, a: Action, glyphs: GlyphSet, inputs: &[String], tint: Tint) {
    let (fill, stroke) = match tint {
        Tint::Plain(alt) => (if alt { theme::BAR } else { ROW_ALT }, Stroke::NONE),
        Tint::Hover => (theme::BAR_HOVER, Stroke::new(1.0, theme::GOLD_DARK)),
        Tint::Focus => (theme::BAR_HOVER, Stroke::new(2.0, theme::GOLD)),
        Tint::Waiting(_) => (ROW_WAITING, Stroke::new(2.0, theme::GOLD)),
    };
    painter.rect(rect, 3.0, fill, stroke, StrokeKind::Inside);
    let lit = matches!(tint, Tint::Focus | Tint::Waiting(_));
    painter.circle(
        Pos2::new(rect.left() + 13.0, rect.center().y),
        5.5,
        chip(a),
        Stroke::new(1.0, Color32::from_rgb(0x26, 0x1f, 0x58)),
    );
    painter.text(
        Pos2::new(rect.left() + 26.0, rect.center().y),
        Align2::LEFT_CENTER,
        a.label(),
        FontId::proportional(15.0),
        if lit { theme::GOLD } else { theme::CREAM },
    );
    let right = Pos2::new(rect.right() - 8.0, rect.center().y);
    match tint {
        Tint::Waiting(left) => {
            painter.text(
                right,
                Align2::RIGHT_CENTER,
                "Press the input...",
                FontId::proportional(13.0),
                Color32::WHITE,
            );
            if let Some(left) = left {
                let bar = Rect::from_min_size(
                    Pos2::new(rect.left() + 4.0, rect.bottom() - 4.0),
                    Vec2::new((rect.width() - 8.0) * left, 2.0),
                );
                painter.rect_filled(bar, 1.0, theme::GOLD);
            }
        }
        _ if inputs.is_empty() => {
            painter.text(right, Align2::RIGHT_CENTER, "Not set", FontId::proportional(13.0), theme::WARN);
        }
        _ => {
            let text = inputs
                .iter()
                .map(|s| pad::pad_name(glyphs, s))
                .collect::<Vec<_>>()
                .join(", ");
            let galley = painter.layout_no_wrap(text, FontId::proportional(13.0), theme::GOLD);
            let area = Align2::RIGHT_CENTER.anchor_size(right, galley.size()).expand2(Vec2::new(5.0, 1.0));
            painter.rect_filled(area, 3.0, Color32::from_black_alpha(140));
            painter.galley(area.min + Vec2::new(5.0, 1.0), galley, theme::GOLD);
        }
    }
}

fn inputs_of(c: &Controls, a: Action) -> Vec<String> {
    let mut v: Vec<String> = c.gamepad_sources_of(a).into_iter().map(String::from).collect();
    v.sort_unstable();
    v
}

/// The body of the "Gamepad buttons" section.
pub fn section(ui: &mut egui::Ui, view: &mut ButtonsView, c: &mut Controls) {
    let glyphs = c.glyphs();
    let pad_name = c.edited_pad().map(|p| p.display_name().to_string());
    let waiting = c.remap_view().filter(|v| !v.keyboard);
    let mut focus_inside = false;
    ui.horizontal(|ui| {
        let label = RichText::new("Set up every button").color(theme::GOLD);
        let button = egui::Button::new(label)
            .fill(theme::SELECTED)
            .stroke(Stroke::new(1.5, theme::GOLD));
        let r = ui.add_enabled(pad_name.is_some() && waiting.is_none(), button);
        focus_inside |= r.has_focus();
        if r.clicked() {
            c.start_setup();
            view.selected = None;
        }
        if let Some(name) = &pad_name {
            ui.label(RichText::new(name).small().color(theme::DIM));
        }
    });
    if pad_name.is_none() {
        layout::note(ui, "Plug in a gamepad to give its buttons: it is the one that is asked for them.");
    }
    let width = ui.available_width();
    let left = (width * 0.42).clamp(160.0, 340.0);
    let canvas = pad::canvas_size(glyphs, left);
    let height = canvas.y.max(ROW_HEIGHT * 8.0);
    let pointed = view.pointed;
    let mut pressed = ui.input(|i| (i.key_pressed(egui::Key::Delete), i.key_pressed(egui::Key::Y)));
    // the drawing stays in view while the page scrolls down the list: it is pushed down by what the page
    // has scrolled past, as far as the list goes
    let top = ui.cursor().top();
    let follow = (ui.clip_rect().top() - top).clamp(0.0, (view.list_height - canvas.y).max(0.0));
    let list_top = ui.cursor().top();
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(Vec2::new(left, height), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add_space(follow);
            let hot = waiting.as_ref().map(|v| v.action).or(pointed);
            pad::show(ui, &mut view.pad, c, glyphs, &mut view.selected, hot);
        });
        ui.vertical(|ui| {
            ui.set_width((width - left - ui.spacing().item_spacing.x).max(160.0));
            let (point, any) = rows(ui, c, glyphs, &waiting, pad_name.is_some(), &mut pressed.0);
            view.pointed = point;
            focus_inside |= any;
            view.list_height = ui.min_rect().bottom() - list_top;
        });
    });
    if focus_inside {
        layout::mark_buttons_focus(ui.ctx());
        if pressed.1 && waiting.is_none() && pad_name.is_some() {
            c.start_setup();
            view.selected = None;
        }
    }
    // the input picked on a gamepad's drawing (the mouse's way): which GameCube button it does
    pick_action(ui, view, c, glyphs);
}

/// The list of GameCube buttons. Returns the one the pointer or the focus is on, and whether the focus is in
/// the list.
fn rows(
    ui: &mut egui::Ui,
    c: &mut Controls,
    glyphs: GlyphSet,
    waiting: &Option<RemapView>,
    can_listen: bool,
    delete: &mut bool,
) -> (Option<Action>, bool) {
    let mut pointed = None;
    let mut focus_any = false;
    let mut listen = None;
    let mut clear = None;
    {
        ui.spacing_mut().item_spacing.y = 2.0;
        for (i, a) in Action::ALL.into_iter().enumerate() {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_HEIGHT), Sense::hover());
            let sense = if can_listen { Sense::click() } else { Sense::hover() };
            let r = ui.interact(rect, Id::unique(("pad row", a.label())), sense);
            let focused = r.has_focus();
            let mine = waiting.as_ref().filter(|v| v.action == a);
            let tint = match (mine, focused, r.hovered()) {
                (Some(v), ..) => Tint::Waiting(v.time_left),
                (None, true, _) => Tint::Focus,
                (None, false, true) => Tint::Hover,
                _ => Tint::Plain(i % 2 == 1),
            };
            paint_row(ui.painter(), rect, a, glyphs, &inputs_of(c, a), tint);
            if focused {
                focus_any = true;
                pointed = Some(a);
                if r.gained_focus() {
                    r.scroll_to_me(None);
                }
                if *delete {
                    clear = Some(a);
                }
            } else if r.hovered() && pointed.is_none() {
                pointed = Some(a);
            }
            if r.clicked() {
                listen = Some(a);
            }
        }
    }
    *delete = false;
    if let Some(a) = clear {
        for s in inputs_of(c, a) {
            c.unassign(false, &s);
        }
    }
    if let Some(a) = listen {
        c.rebind(false, a);
    }
    (pointed, focus_any)
}

/// The mouse's way on the drawing of a gamepad: the input picked there, and the GameCube button it stands for.
fn pick_action(ui: &mut egui::Ui, view: &mut ButtonsView, c: &mut Controls, glyphs: GlyphSet) {
    let gamepad = c.gamepad_bindings().clone();
    match view.selected {
        Some(source) => {
            ui.label(crate::theme::caption(format!("{} does:", glyphs.source_label(source))));
            let current = gamepad.get(source).copied();
            ui.horizontal_wrapped(|ui| {
                for a in Action::ALL {
                    if ui.selectable_label(current == Some(a), a.label()).clicked() {
                        c.assign(false, source, a);
                        view.selected = None;
                    }
                }
                if ui.button("Nothing").clicked() {
                    c.unassign(false, source);
                    view.selected = None;
                }
            });
        }
        None => {
            layout::note(
                ui,
                if glyphs == GlyphSet::GameCube {
                    "Pick a button in the list, then press the input of your gamepad that should do it."
                } else {
                    "Pick a button in the list, then press the input of your gamepad that should do it. \
                     With the mouse you can also click an input on the drawing and choose the button it stands for."
                },
            );
        }
    }
}

// ------------------------------------------------------------------------------------------ the setup

/// A framed message: a refused input, the buttons left without an input.
fn banner(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(WARN_FILL)
        .stroke(Stroke::new(1.5, theme::WARN))
        .corner_radius(5.0)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).color(theme::WARN)).wrap());
        });
}

/// The whole panel while the guided setup asks for the buttons: the drawing, the button asked and what the
/// pad can do meanwhile. Takes the place of the tabs and the page.
pub fn assistant(ui: &mut egui::Ui, view: &mut ButtonsView, c: &mut Controls, v: &RemapView) {
    let pad_name = c.edited_pad().map(|p| p.display_name().to_string()).unwrap_or_default();
    ui.ctx().request_repaint();
    ui.horizontal(|ui| {
        ui.heading(RichText::new("Set up your controller").color(theme::GOLD));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(pad_name).small().color(theme::DIM));
        });
    });
    ui.label(theme::caption(format!("Step {} of {}", v.index + 1, v.total)));
    let (bar, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 8.0), Sense::hover());
    let gap = 2.0;
    let each = (bar.width() - gap * (v.total as f32 - 1.0)) / v.total as f32;
    for i in 0..v.total {
        let r = Rect::from_min_size(
            Pos2::new(bar.left() + i as f32 * (each + gap), bar.top()),
            Vec2::new(each, bar.height()),
        );
        let (fill, edge) = match i.cmp(&v.index) {
            std::cmp::Ordering::Less => (theme::SELECTED, theme::GOLD_DARK),
            std::cmp::Ordering::Equal => (theme::GOLD, theme::GOLD),
            std::cmp::Ordering::Greater => (theme::BAR, theme::GOLD_DARK),
        };
        ui.painter().rect(r, 2.0, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
    }
    ui.add_space(4.0);
    let width = ui.available_width();
    let footer = 34.0;
    let body = (ui.available_height() - footer).max(120.0);
    let left = (width * 0.46).min(340.0);
    ui.allocate_ui(Vec2::new(width, body), |ui| {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(left, body), egui::Layout::top_down(egui::Align::Min), |ui| {
                pad::show(ui, &mut view.pad, c, GlyphSet::GameCube, &mut view.selected, Some(v.action));
            });
            ui.vertical(|ui| {
                ui.set_width((width - left - 12.0).max(180.0));
                egui::Frame::new()
                    .fill(ROW_ALT)
                    .stroke(Stroke::new(1.5, theme::GOLD))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(10, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new("Press the input for").color(theme::DIM));
                            ui.label(RichText::new(v.action.label()).size(34.0).color(theme::GOLD));
                            ui.label(RichText::new("a button, a trigger, or push a stick").small().color(theme::DIM));
                        });
                    });
                if let Some(w) = &v.warning {
                    banner(ui, w);
                }
                ui.add_space(4.0);
                ui.label(theme::caption("Without leaving the pad"));
                for (key, text, step) in [
                    ("Back", "skip, keep the current input", 0),
                    ("Guide", "previous button", 1),
                    ("Hold Guide", "1 s: stop, keep what is done", 2),
                ] {
                    ui.horizontal(|ui| {
                        let b = ui.add_sized([86.0, 22.0], egui::Button::new(key).corner_radius(11.0));
                        ui.add(egui::Label::new(text).wrap());
                        if b.clicked() {
                            match step {
                                0 => c.skip_remap(),
                                1 => c.previous_remap(),
                                _ => c.cancel_remap(),
                            }
                        }
                    });
                }
                if v.stopping > 0.0 {
                    ui.add(egui::ProgressBar::new(v.stopping).desired_height(6.0));
                }
                layout::note(ui, "The mouse and the keyboard work too: Esc stops.");
            });
        });
    });
    layout::rule(ui);
    ui.add(
        egui::Label::new(
            RichText::new(format!(
                "Press the input you want for {}   Back: skip   Guide: previous   hold Guide: stop",
                v.action.label()
            ))
            .size(13.0)
            .color(theme::DIM),
        )
        .wrap(),
    );
}

/// The panel after the guided setup: what every button does now. Returns whether it should be left.
pub fn summary(ui: &mut egui::Ui, view: &mut ButtonsView, c: &mut Controls) -> bool {
    let glyphs = c.glyphs();
    let pad_name = c.edited_pad().map(|p| p.display_name().to_string()).unwrap_or_default();
    let unset: Vec<Action> = Action::ALL.into_iter().filter(|a| inputs_of(c, *a).is_empty()).collect();
    ui.horizontal(|ui| {
        ui.heading(RichText::new("Controller set up").color(theme::GOLD));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(pad_name).small().color(theme::DIM));
        });
    });
    let width = ui.available_width();
    let footer = 34.0;
    let body = (ui.available_height() - footer).max(160.0);
    let left = (width * 0.38).clamp(160.0, 260.0);
    let mut leave = false;
    ui.allocate_ui(Vec2::new(width, body), |ui| {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(left, body), egui::Layout::top_down(egui::Align::Min), |ui| {
                pad::show(ui, &mut view.pad, c, GlyphSet::GameCube, &mut view.selected, unset.first().copied());
            });
            ui.vertical(|ui| {
                let rest = (width - left - 12.0).max(260.0);
                ui.set_width(rest);
                ui.horizontal_top(|ui| {
                    let col = (rest - ui.spacing().item_spacing.x) / 2.0;
                    for half in Action::ALL.chunks(Action::ALL.len() / 2) {
                        ui.vertical(|ui| {
                            ui.set_width(col);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for (i, a) in half.iter().enumerate() {
                                let (rect, _) = ui.allocate_exact_size(Vec2::new(col, ROW_HEIGHT), Sense::hover());
                                paint_row(ui.painter(), rect, *a, glyphs, &inputs_of(c, *a), Tint::Plain(i % 2 == 1));
                            }
                        });
                    }
                });
                ui.add_space(4.0);
                if !unset.is_empty() {
                    let names: Vec<&str> = unset.iter().map(|a| a.label()).collect();
                    banner(
                        ui,
                        &format!(
                            "{} without an input: {}. Pick it in the list of the page, or set up again.",
                            if unset.len() == 1 { "1 button" } else { "Some buttons" },
                            names.join(", ")
                        ),
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let done = ui.add(
                        egui::Button::new(RichText::new("Done").color(theme::GOLD))
                            .fill(theme::SELECTED)
                            .stroke(Stroke::new(1.5, theme::GOLD)),
                    );
                    if view.summary_fresh {
                        done.request_focus();
                        view.summary_fresh = false;
                    }
                    if done.clicked() {
                        leave = true;
                    }
                    if ui.button("Set up again").clicked() {
                        c.start_setup();
                        leave = true;
                    }
                });
            });
        });
    });
    layout::rule(ui);
    ui.add(
        egui::Label::new(
            RichText::new("Left/Right choose   A confirm   B close the menu")
                .size(13.0)
                .color(theme::DIM),
        )
        .wrap(),
    );
    leave
}
