//! The two-level layout of the settings (ADR 0020, ticket #70): seven group tabs on one line, the pages of the
//! chosen group as pills under them, and on each page collapsible sections whose open or closed state is
//! remembered in `settings.toml` (`[overlay.sections]`).

use std::sync::LazyLock;

use egui::{
    Align2, Color32, FontId, Id, Pos2, RichText, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};

use crate::shared::{Input, Shared};
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Group {
    Display,
    Sound,
    Controls,
    SavedData,
    Extras,
    Help,
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Page {
    Video,
    Audio,
    Speed,
    Capture,
    Language,
    Controls,
    Card,
    Mods,
    /// The memory watcher: shown only with the developer option (ADR 0048).
    Memory,
    Cheats,
    States,
    Help,
    Quit,
}

impl Page {
    pub const ALL: [Page; 13] = [
        Page::Video,
        Page::Speed,
        Page::Capture,
        Page::Audio,
        Page::Controls,
        Page::Language,
        Page::Card,
        Page::States,
        Page::Mods,
        Page::Cheats,
        Page::Memory,
        Page::Help,
        Page::Quit,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Video => "Video",
            Page::Audio => "Audio",
            Page::Speed => "Speed",
            Page::Capture => "Capture",
            Page::Controls => "Controls",
            Page::Card => "Memory card",
            Page::Mods => "Mods",
            Page::Memory => "Memory",
            Page::Cheats => "Cheats",
            Page::States => "Save states",
            Page::Language => "Language",
            Page::Help => "Help",
            Page::Quit => "Quit",
        }
    }

    pub fn group(self) -> Group {
        Group::ALL
            .into_iter()
            .find(|g| g.pages().contains(&self))
            .unwrap_or(Group::Display)
    }

    /// What `FEPOR_OVERLAY` names: a page (by label or name), else a group (its first page).
    pub fn parse(s: &str) -> Option<Page> {
        let same = |a: &str| a.eq_ignore_ascii_case(s);
        Page::ALL
            .into_iter()
            .find(|p| same(p.label()) || same(&format!("{p:?}")))
            .or_else(|| {
                Group::ALL
                    .into_iter()
                    .find(|g| same(g.label()) || same(&format!("{g:?}")))
                    .map(|g| g.pages()[0])
            })
    }
}

impl Group {
    pub const ALL: [Group; 7] = [
        Group::Display,
        Group::Sound,
        Group::Controls,
        Group::SavedData,
        Group::Extras,
        Group::Help,
        Group::Quit,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Group::Display => "Display",
            Group::Sound => "Sound",
            Group::Controls => "Controls",
            Group::SavedData => "Saved data",
            Group::Extras => "Extras",
            Group::Help => "Help",
            Group::Quit => "Quit",
        }
    }

    /// Every page of the group, in the order of the pills.
    pub fn pages(self) -> &'static [Page] {
        match self {
            Group::Display => &[Page::Video, Page::Speed, Page::Capture],
            Group::Sound => &[Page::Audio],
            Group::Controls => &[Page::Controls, Page::Language],
            Group::SavedData => &[Page::Card, Page::States],
            Group::Extras => &[Page::Mods, Page::Cheats, Page::Memory],
            Group::Help => &[Page::Help],
            Group::Quit => &[Page::Quit],
        }
    }

    /// The pages of the pill row: the memory page needs the developer option (or being opened by `FEPOR_OVERLAY`).
    pub fn visible_pages(self, developer: bool, current: Page) -> Vec<Page> {
        self.pages()
            .iter()
            .copied()
            .filter(|p| *p != Page::Memory || developer || current == Page::Memory)
            .collect()
    }
}

/// What has the keyboard focus, as far as the keys and the hint line care.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Focus {
    #[default]
    None,
    Group,
    Page,
    Section,
    /// A GameCube button of the Gamepad buttons list.
    Buttons,
    /// A gamepad input is being captured.
    Capture,
    Other,
}

/// The bottom line: the keys that do something now, in the words of the device used last.
pub fn hint(focus: Focus, input: Input) -> &'static str {
    match (input, focus) {
        (Input::Pad, Focus::Capture) => "Press a button, a trigger or push a stick   Back: give up",
        (Input::Keyboard | Input::Mouse, Focus::Capture) => "Press the input   Esc or Cancel: give up",
        (Input::Mouse, _) => {
            "Click a tab, a page or a section   Wheel scrolls   Side buttons: group"
        }
        (Input::Pad, Focus::Group) => {
            "LB/RB or Left/Right group   Down: page row   A select   B close"
        }
        (Input::Pad, Focus::Page | Focus::None) => {
            "LB/RB group   Left/Right page in the group   Up/Down rows   A open/close   B close"
        }
        (Input::Pad, Focus::Section) => {
            "LB/RB group   Up/Down rows and sections   A open/close section   B close"
        }
        (Input::Pad, Focus::Buttons) => {
            "Up/Down button   A change   X clear   Y set up every button   B close"
        }
        (Input::Pad, Focus::Other) => {
            "LB/RB group   Up/Down rows   Left/Right change a value   A activate   B close"
        }
        (Input::Keyboard, Focus::Group) => {
            "PgUp/PgDn or Left/Right group   Down: page row   Enter select   Esc close"
        }
        (Input::Keyboard, Focus::Page | Focus::None) => {
            "PgUp/PgDn group   Left/Right page in the group   Up/Down rows   Enter open/close"
        }
        (Input::Keyboard, Focus::Section) => {
            "PgUp/PgDn group   Up/Down rows and sections   Enter open/close section"
        }
        (Input::Keyboard, Focus::Buttons) => {
            "PgUp/PgDn group   Up/Down button   Enter change   Delete clear"
        }
        (Input::Keyboard, Focus::Other) => {
            "PgUp/PgDn group   Up/Down rows   Left/Right change a value   Enter activate"
        }
    }
}

/// Every hint, to reserve a footer tall enough for the longest at the panel's width.
pub fn all_hints() -> Vec<&'static str> {
    let mut v = Vec::new();
    for input in [Input::Pad, Input::Keyboard, Input::Mouse] {
        for f in [
            Focus::None,
            Focus::Group,
            Focus::Page,
            Focus::Section,
            Focus::Buttons,
            Focus::Capture,
            Focus::Other,
        ] {
            v.push(hint(f, input));
        }
    }
    v
}

/// Font size and side padding of a row of tabs.
#[derive(Clone, Copy, Debug)]
pub struct TabStyle {
    pub font: f32,
    pub pad: f32,
}

/// The largest font and padding at which `labels` fit on one line of `width`: the padding shrinks first, then
/// the font.
pub fn fit(
    ui: &Ui,
    labels: &[&str],
    width: f32,
    gap: f32,
    max_font: f32,
    max_pad: f32,
) -> TabStyle {
    let n = labels.len() as f32;
    let mut font = max_font;
    loop {
        let text: f32 = labels
            .iter()
            .map(|l| {
                ui.painter()
                    .layout_no_wrap(l.to_string(), FontId::proportional(font), Color32::WHITE)
                    .size()
                    .x
            })
            .sum();
        let room = width - text - gap * (n - 1.0);
        let pad = (room / (2.0 * n)).floor().min(max_pad);
        if pad >= 6.0 || font <= 9.0 {
            return TabStyle {
                font,
                pad: pad.max(2.0),
            };
        }
        font -= 1.0;
    }
}

/// The look of one tab or pill.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A group tab: squared corners, 28 points high.
    Tab,
    /// A page pill: round ends, 24 points high.
    Pill,
    /// The Quit tab, in the error colour.
    Danger,
}

/// A tab or a pill: a green bar with a gold edge, lit when it is the chosen one. It takes the keyboard focus
/// (a white ring) so the arrow keys and the pad can reach it.
pub fn tab(ui: &mut Ui, kind: Kind, selected: bool, text: &str, style: TabStyle) -> egui::Response {
    let (height, radius) = match kind {
        Kind::Pill => (24.0, 12.0),
        _ => (28.0, 5.0),
    };
    let danger = kind == Kind::Danger;
    let color = match (selected, danger) {
        (_, true) => theme::ERROR,
        (true, false) => theme::GOLD,
        (false, false) => theme::CREAM,
    };
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), FontId::proportional(style.font), color);
    let size = Vec2::new(galley.size().x + 2.0 * style.pad, height);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let id = ui.make_persistent_id(("tab", matches!(kind, Kind::Pill), text));
    let resp = ui.interact(rect, id, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, text));
    let (fill, stroke) = match (selected, danger, resp.hovered()) {
        (true, false, _) => (theme::SELECTED, Stroke::new(1.5, theme::GOLD)),
        (true, true, _) => (theme::ERROR_DARK, Stroke::new(1.5, theme::ERROR)),
        (false, false, true) => (theme::BAR_HOVER, Stroke::new(1.5, theme::GOLD)),
        (false, true, true) => (theme::ERROR_DARK, Stroke::new(1.5, theme::ERROR)),
        (false, false, false) => (theme::BAR, Stroke::new(1.0, theme::GOLD_DARK)),
        (false, true, false) => (theme::BAR, Stroke::new(1.0, theme::ERROR_DARK)),
    };
    let painter = ui.painter();
    painter.rect(rect, radius, fill, stroke, StrokeKind::Inside);
    painter.galley(
        Pos2::new(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    if resp.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            radius + 2.0,
            Stroke::new(2.0, Color32::WHITE),
            StrokeKind::Outside,
        );
    }
    resp
}

/// The thin gold line under the tab row.
pub fn rule(ui: &mut Ui) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 3.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, theme::GOLD_DARK),
    );
}

/// `FEPOR_OVERLAY_SECTIONS=all`, or ids (`video.fsr,video.filters`), or `page:name,name` (`video:fsr,filters`):
/// sections drawn open that the player did not toggle (headless frame dumps cannot click).
fn forced(id: &str) -> bool {
    static FORCED: LazyLock<Vec<String>> = LazyLock::new(|| {
        parse_forced(&std::env::var("FEPOR_OVERLAY_SECTIONS").unwrap_or_default())
    });
    FORCED.iter().any(|f| f == "all" || f == id)
}

fn parse_forced(spec: &str) -> Vec<String> {
    let mut page = String::new();
    let mut out = Vec::new();
    for token in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if let Some((p, name)) = token.split_once(':') {
            page = p.to_string();
            out.push(format!("{page}.{name}"));
        } else if token.contains('.') || page.is_empty() {
            out.push(token.to_string());
        } else {
            out.push(format!("{page}.{token}"));
        }
    }
    out
}

/// Whether section `id` is open: what the player chose, else `default_open` (or `FEPOR_OVERLAY_SECTIONS`).
pub fn is_open(shared: &Shared, id: &str, default_open: bool) -> bool {
    shared
        .settings
        .get()
        .overlay
        .sections
        .get(id)
        .copied()
        .unwrap_or(default_open || forced(id))
}

/// Remember section `id` as open or closed.
pub fn set_open(shared: &Shared, id: &str, open: bool) {
    shared.settings.update(|s| {
        s.overlay.sections.insert(id.to_string(), open);
    });
}

fn focus_slot() -> Id {
    Id::unique("overlay section focus")
}

fn buttons_slot() -> Id {
    Id::unique("overlay buttons focus")
}

/// A button of the Gamepad buttons list has the focus in this frame.
pub(crate) fn mark_buttons_focus(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(buttons_slot(), true));
}

/// Whether a button of the list had the focus during this frame (read once per frame by the panel).
pub(crate) fn take_buttons_focus(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(buttons_slot()).unwrap_or(false))
}

#[cfg(test)]
fn rects_slot() -> Id {
    Id::unique("overlay section rects")
}

/// Where the section headers were drawn during this frame (the tests click there).
#[cfg(test)]
pub(crate) fn take_section_rects(ctx: &egui::Context) -> Vec<(String, egui::Rect)> {
    ctx.data_mut(|d| d.remove_temp(rects_slot()).unwrap_or_default())
}

/// Whether a section header had the focus during this frame (read once per frame by the panel).
pub(crate) fn take_section_focus(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(focus_slot()).unwrap_or(false))
}

/// A collapsible section: a dark bar with a thin dim-gold border, a triangle and the title. Clicking it, or
/// Enter / the pad's A while it has the focus, opens or closes it, and the choice is remembered. `force_open`
/// shows it open without recording anything (a capture in progress that needs its section).
pub fn section(
    ui: &mut Ui,
    shared: &Shared,
    id: &str,
    title: &str,
    default_open: bool,
    force_open: bool,
    body: impl FnOnce(&mut Ui),
) {
    let mut open = is_open(shared, id, default_open);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    let resp = ui.interact(rect, ui.make_persistent_id(("section", id)), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, title));
    #[cfg(test)]
    ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<Vec<(String, egui::Rect)>>(rects_slot())
            .push((id.to_string(), rect))
    });
    if resp.clicked() && !force_open {
        open = !open;
        set_open(shared, id, open);
    }
    if resp.has_focus() {
        ui.ctx().data_mut(|d| d.insert_temp(focus_slot(), true));
        if resp.gained_focus() {
            resp.scroll_to_me(None);
        }
    }
    let shown = open || force_open;
    let painter = ui.painter();
    painter.rect(
        rect,
        3.0,
        if resp.hovered() {
            theme::BAR_HOVER
        } else {
            theme::BAR
        },
        Stroke::new(
            if resp.has_focus() { 2.0 } else { 1.0 },
            if resp.has_focus() {
                theme::GOLD
            } else {
                theme::GOLD_DARK
            },
        ),
        StrokeKind::Inside,
    );
    // the triangle: down when open, right when closed
    let c = Pos2::new(rect.left() + 14.0, rect.center().y);
    let tri = if shown {
        vec![
            c + Vec2::new(-5.0, -3.0),
            c + Vec2::new(5.0, -3.0),
            c + Vec2::new(0.0, 4.0),
        ]
    } else {
        vec![
            c + Vec2::new(-3.0, -5.0),
            c + Vec2::new(-3.0, 5.0),
            c + Vec2::new(4.0, 0.0),
        ]
    };
    painter.add(Shape::convex_polygon(tri, theme::GOLD, Stroke::NONE));
    painter.text(
        Pos2::new(rect.left() + 28.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(15.0),
        if shown { theme::GOLD } else { theme::CREAM },
    );
    if shown {
        ui.add_space(2.0);
        egui::Frame::new()
            .inner_margin(egui::Margin {
                left: 10,
                right: 2,
                top: 2,
                bottom: 4,
            })
            .show(ui, body);
    }
    ui.add_space(3.0);
}

/// A dim one-line explanation under a row or a section.
pub fn note(ui: &mut Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(text).small().color(theme::DIM)).wrap());
}

/// A grid of label / control rows; fill it with [`row`].
pub fn rows(ui: &mut Ui, id: &str, body: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([12.0, 5.0])
        .show(ui, body);
}

/// One row of a [`rows`] grid: the label (its tooltip says more) and the control.
pub fn row(ui: &mut Ui, label: &str, tip: &str, control: impl FnOnce(&mut Ui)) {
    let l = ui.label(label);
    if !tip.is_empty() {
        l.on_hover_text(tip);
    }
    control(ui);
    ui.end_row();
}

/// An entry of a drop-down list: like `Ui::selectable_value`, and the entry the keyboard or the pad moved the
/// focus to is ringed and scrolled into the shown part of the list (egui moves the focus along the entries but
/// neither shows nor follows it, so the list stayed where it was while the focus left it).
pub fn choice<T: PartialEq>(
    ui: &mut Ui,
    current: &mut T,
    value: T,
    label: impl Into<egui::WidgetText>,
) -> egui::Response {
    let resp = ui.selectable_value(current, value, label);
    if resp.clicked() {
        // egui closes a list only for a pointer click: a choice made with the pad's A or Enter closes it here
        ui.close();
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            resp.rect.shrink(1.0),
            3.0,
            Stroke::new(1.5, Color32::WHITE),
            StrokeKind::Inside,
        );
        if resp.gained_focus() {
            resp.scroll_to_me(None);
        }
    }
    resp
}

/// A drop-down for one value of a short list of `(value, label)`. With the focus on its button (list closed)
/// Left and Right pick the previous or next entry, as they moved the slider this replaces; the pad's A opens
/// the list, Up and Down move in it, A takes the entry.
pub fn dropdown<T: Clone + PartialEq>(ui: &mut Ui, id: &str, current: &mut T, items: &[(T, String)]) {
    let at = items.iter().position(|(v, _)| v == current);
    let text = at.map_or(String::new(), |i| items[i].1.clone());
    let out = egui::ComboBox::from_id_salt(id)
        .width(DROPDOWN_WIDTH)
        .selected_text(text)
        .show_ui(ui, |ui| {
            for (v, label) in items {
                choice(ui, current, v.clone(), label.as_str());
            }
        });
    let r = out.response;
    if r.has_focus() && !egui::Popup::is_any_open(ui.ctx()) {
        // the horizontal arrows are ours: egui would move the focus to the next widget with them
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                r.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            )
        });
        let step = ui.input_mut(|i| {
            let left = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) as i32;
            let right = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) as i32;
            right - left
        });
        if let (true, Some(i)) = (step != 0, at) {
            let to = (i as i32 + step).clamp(0, items.len() as i32 - 1) as usize;
            *current = items[to].0.clone();
        }
    }
}

/// The width of a [`dropdown`].
pub const DROPDOWN_WIDTH: f32 = 200.0;

/// The widget with the keyboard or pad focus, inside a scroll area (call it at the end of the area's contents):
/// scroll it into view (egui does not, and only when the focus has just moved, so the wheel can still scroll it
/// away), and with `ring` draw a white ring around it, so that a widget that draws its own look (a red button)
/// still shows where the focus is.
pub fn show_focus(ui: &mut Ui, ring: bool) {
    let ctx = ui.ctx().clone();
    let Some(id) = ctx.memory(|m| m.focused()) else {
        return;
    };
    // an entry of an open drop-down list has its own ring and scrolling (`choice`): this area's would draw
    // outside the list and scroll the page under it
    if egui::Popup::is_any_open(&ctx) {
        return;
    }
    let Some(rect) = ctx.viewport(|v| v.this_pass.widgets.get(id).map(|w| w.rect)) else {
        return;
    };
    // a widget of the page (not a tab above it; the pad drawing's spots lie outside what the page allocated)
    if rect.top() < ui.min_rect().top() - 1.0 {
        return;
    }
    let slot = egui::Id::unique("overlay scrolled to");
    if ctx.data(|d| d.get_temp::<Option<egui::Id>>(slot)).flatten() != Some(id) {
        ctx.data_mut(|d| d.insert_temp(slot, Some(id)));
        if !ui.clip_rect().contains_rect(rect) {
            ui.scroll_to_rect(rect, None);
        }
    }
    if ring {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            5.0,
            Stroke::new(2.0, Color32::WHITE),
            StrokeKind::Outside,
        );
    }
}

/// A vertical scroll area with a visible gold thumb on a dark track; the contents keep the normal look.
pub fn scrolled(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    height: f32,
    start: Option<f32>,
    body: impl FnOnce(&mut Ui),
) {
    let normal = ui.style().clone();
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.fg_stroke.color = theme::GOLD_DARK;
        w.hovered.fg_stroke.color = theme::GOLD;
        w.active.fg_stroke.color = theme::GOLD;
        let mut area = egui::ScrollArea::vertical()
            .id_salt(id)
            .max_height(height)
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);
        if let Some(y) = start {
            area = area.vertical_scroll_offset(y);
        }
        area.show(ui, |ui| {
            ui.set_style(normal);
            body(ui);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_is_in_exactly_one_group_and_parses() {
        for p in Page::ALL {
            let n = Group::ALL.iter().filter(|g| g.pages().contains(&p)).count();
            assert_eq!(n, 1, "{p:?}");
            assert_eq!(p.group().pages().iter().filter(|x| **x == p).count(), 1);
            assert_eq!(Page::parse(p.label()), Some(p));
            assert_eq!(Page::parse(&format!("{p:?}").to_lowercase()), Some(p));
        }
        let in_groups: usize = Group::ALL.iter().map(|g| g.pages().len()).sum();
        assert_eq!(in_groups, Page::ALL.len());
    }

    #[test]
    fn the_names_of_fepor_overlay_still_work() {
        for (name, page) in [
            ("video", Page::Video),
            ("audio", Page::Audio),
            ("speed", Page::Speed),
            ("capture", Page::Capture),
            ("language", Page::Language),
            ("controls", Page::Controls),
            ("card", Page::Card),
            ("memory card", Page::Card),
            ("states", Page::States),
            ("save states", Page::States),
            ("mods", Page::Mods),
            ("memory", Page::Memory),
            ("cheats", Page::Cheats),
            ("help", Page::Help),
            ("quit", Page::Quit),
            // a group name opens its first page
            ("display", Page::Video),
            ("saved data", Page::Card),
            ("extras", Page::Mods),
            ("sound", Page::Audio),
        ] {
            assert_eq!(Page::parse(name), Some(page), "{name}");
        }
        assert_eq!(Page::parse("nonsense"), None);
    }

    #[test]
    fn the_memory_page_needs_the_developer_option_or_to_be_asked_for() {
        let g = Group::Extras;
        assert_eq!(
            g.visible_pages(false, Page::Mods),
            [Page::Mods, Page::Cheats]
        );
        assert_eq!(
            g.visible_pages(true, Page::Mods),
            [Page::Mods, Page::Cheats, Page::Memory]
        );
        assert_eq!(
            g.visible_pages(false, Page::Memory),
            [Page::Mods, Page::Cheats, Page::Memory]
        );
    }

    #[test]
    fn sections_can_be_forced_open_by_page_or_id() {
        assert_eq!(
            parse_forced("video:fsr,filters,audio.output"),
            ["video.fsr", "video.filters", "audio.output"]
        );
        assert_eq!(parse_forced("all"), ["all"]);
        assert!(parse_forced("").is_empty());
    }
}
