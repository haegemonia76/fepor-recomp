//! The in-game settings overlay (ADR 0020): an egui UI drawn over the game's window by the renderer.
//!
//! Threads: the window thread and the gamepad thread push input into [`Shared`]; the render thread owns the
//! [`Overlay`], runs the UI once per presented image and paints it with our own wgpu painter.

mod buttons;
pub mod glyphs;
mod layout;
mod memory;
mod mods;
mod outlines;
mod pad;
mod paint;
mod shared;
mod speed;
mod stats;
mod theme;
mod ui;

use std::sync::Arc;
use std::time::Instant;

use fepor_core::settings::StatsMode;
pub use shared::{ReportHook, Shared};
pub use stats::{StatsSnapshot, ThreadLoad};

/// `FEPOR_OVERLAY_SIZE=WxH`: lay the overlay out in the top-left W x H pixels of its target, whatever its size
/// (the panel then ends there).
/// Frame dumps are the 608x448 crop of a 640x528 target, so the default layout is cut at the right and bottom;
/// this shows a window's worth (headless checks of small windows).
fn size_override() -> Option<[u32; 2]> {
    static SIZE: std::sync::LazyLock<Option<[u32; 2]>> = std::sync::LazyLock::new(|| {
        let v = std::env::var("FEPOR_OVERLAY_SIZE").ok()?;
        let (w, h) = v.split_once('x')?;
        Some([w.trim().parse().ok()?, h.trim().parse().ok()?])
    });
    *SIZE
}

pub struct Overlay {
    ctx: egui::Context,
    shared: Arc<Shared>,
    painter: Option<(paint::Painter, wgpu::TextureFormat)>,
    start: Instant,
    ui: ui::UiState,
    /// `FEPOR_OVERLAY_PAD`: the pad inputs still to press (last first), and the one held now.
    pad_script: Vec<String>,
    pad_held: Option<String>,
}

impl Overlay {
    pub fn new(shared: Arc<Shared>) -> Overlay {
        // FEPOR_OVERLAY=<page> opens the overlay at start (debugging, frame dumps)
        let wanted = std::env::var("FEPOR_OVERLAY").ok();
        let page = wanted
            .as_deref()
            .and_then(layout::Page::parse)
            .unwrap_or(layout::Page::Video);
        if wanted.is_some() {
            shared.set_open(true);
        }
        let ctx = egui::Context::default();
        theme::install(&ctx);
        Overlay {
            ctx,
            shared,
            painter: None,
            start: Instant::now(),
            ui: ui::UiState::new(page),
            // FEPOR_OVERLAY_PAD=dpdown,dpdown,a presses pad inputs one after the other, a frame each (headless
            // checks of the pad navigation, frame dumps with the focus ring)
            pad_script: std::env::var("FEPOR_OVERLAY_PAD")
                .map(|v| v.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).rev().collect())
                .unwrap_or_default(),
            pad_held: None,
        }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    pub fn is_open(&self) -> bool {
        self.shared.is_open()
    }

    /// Run the UI and draw it over `view` when the overlay is open. `size_px` is the target's size and `ppp`
    /// the window's scale factor.
    pub fn paint(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size_px: [u32; 2],
        ppp: f32,
    ) {
        self.draw(device, queue, enc, view, format, size_px, ppp, false);
    }

    /// Like [`Overlay::paint`] for a screenshot or video frame: the window keeps the input events and the
    /// pointer scale of its own image.
    pub fn paint_capture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size_px: [u32; 2],
        ppp: f32,
    ) {
        self.draw(device, queue, enc, view, format, size_px, ppp, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size_px: [u32; 2],
        ppp: f32,
        capture: bool,
    ) {
        let open = self.shared.is_open();
        self.ui.memory_tick(&self.shared);
        let video = self.shared.settings.get().video;
        if !open
            && video.stats == StatsMode::Off
            && !ui::capture_hud_shown(&self.shared.capture)
            && self.shared.notice().is_none()
            && self.shared.unverified_notice().is_none()
            && fepor_core::states::message().is_none()
        {
            self.shared.memory.set_active(self.ui.memory_live());
            return;
        }
        let layout_px = size_override().unwrap_or(size_px);
        // 0 = auto: 1x at a 720-pixel-high window, growing with it, so the text stays readable on big screens
        let ppp = if video.overlay_scale > 0.0 {
            ppp * video.overlay_scale
        } else {
            (layout_px[1] as f32 / 720.0).clamp(1.0, 4.0)
        };
        if !capture {
            self.shared.set_ui_ppp(ppp);
        }
        if !capture {
            if let Some(held) = self.pad_held.take() {
                self.shared.gamepad_input(&held, 0.0);
            } else if let Some(next) = self.pad_script.pop() {
                self.shared.gamepad_input(&next, 1.0);
                self.pad_held = Some(next);
            }
        }
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(layout_px[0] as f32 / ppp, layout_px[1] as f32 / ppp),
            )),
            time: Some(self.start.elapsed().as_secs_f64()),
            events: if capture {
                Vec::new()
            } else {
                self.shared.take_events()
            },
            focused: true,
            ..Default::default()
        };
        raw.viewports.insert(
            raw.viewport_id,
            egui::ViewportInfo {
                native_pixels_per_point: Some(ppp),
                ..Default::default()
            },
        );
        let (shared, state) = (&self.shared, &mut self.ui);
        let mut out = state.run(&self.ctx, raw, shared, open, video.stats);
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        if self.painter.as_ref().is_none_or(|(_, f)| *f != format) {
            self.painter = Some((paint::Painter::new(device, format), format));
        }
        if let Some((painter, _)) = &mut self.painter {
            painter.paint(
                device,
                queue,
                enc,
                view,
                size_px,
                out.pixels_per_point,
                &out.textures_delta,
                &prims,
            );
        }
        // applied by the painter: a debug build panics on dropping unapplied texture deltas
        out.textures_delta.clear();
    }
}
