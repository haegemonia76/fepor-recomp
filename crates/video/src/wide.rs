//! Real widescreen (ADR 0087): the arithmetic that decides how a wider-than-4:3 picture is made.
//!
//! The EFB the guest sees is 640 pixels wide, and the picture it shows is the 608x448 copy at its top left.
//! For a wider picture the host's EFB gets `pad` extra columns on each side: the guest's own coordinates
//! (viewports, scissors, copies, peeks) all move right by `pad`, so everything the guest draws keeps its
//! pixels. Only what is classified as a 3D scene is drawn wider than the guest asked (its projection is
//! scaled in x, the viewport and scissor cover the whole width), and only what is classified as a full-width
//! layer (fades, bars) is stretched across the new columns. Everything else (HUD, menus, portraits) stays
//! where the guest put it, clipped to its 4:3 area by the shifted scissor.

use fepor_core::settings::Aspect;

/// The guest's EFB width.
pub const GUEST_W: f32 = 640.0;
/// The width of the picture the guest copies out of it (and the viewport its 2D layers use).
pub const PIC_W: f32 = 608.0;
/// The height of that picture.
pub const PIC_H: f32 = 448.0;
/// The smallest texture (width, height) of a blended edge-to-edge image that is a background, not a band or a
/// tile that continues.
const IMAGE_MIN: (u32, u32) = (256, 192);
/// The guest's picture height used to size the extension (the game draws 480 lines; its copy crops to 448).
const GUEST_H: f32 = 480.0;
/// The widest picture supported.
pub const MAX_ASPECT: f32 = 21.0 / 9.0;
/// The extension is a multiple of this many pixels, so that a resizing window does not reallocate every pixel.
const PAD_STEP: u32 = 8;

/// Extension in EFB pixels on each side of the guest's 640 columns for a picture of `aspect` (width over
/// height); 0 for 4:3 and narrower. The picture's height is the guest's 480 lines.
pub fn pad_for_aspect(aspect: f32) -> u32 {
    let a = if aspect.is_finite() {
        aspect
    } else {
        4.0 / 3.0
    };
    let a = a.clamp(4.0 / 3.0, MAX_ASPECT);
    let pad = ((GUEST_H * a - GUEST_W) / 2.0 - 1e-3).ceil().max(0.0) as u32;
    pad.div_ceil(PAD_STEP) * PAD_STEP
}

/// The extension and the picture shape for the player's choice: `window` is the window's width over height
/// (`None` without a window). The shape is `None` for the choices that keep the guest's 4:3 picture.
pub fn layout(aspect: Aspect, window: Option<f32>) -> (u32, Option<f32>) {
    let target = match aspect {
        Aspect::Widescreen16x9 => Some(16.0 / 9.0),
        Aspect::Widescreen21x9 => Some(MAX_ASPECT),
        Aspect::Auto => Some(window.unwrap_or(16.0 / 9.0).clamp(4.0 / 3.0, MAX_ASPECT)),
        Aspect::Fit | Aspect::Stretch | Aspect::Wide16x9 | Aspect::Wide21x9 => None,
    };
    (target.map_or(0, pad_for_aspect), target)
}

/// The EFB's width in pixels with `pad` columns added on each side.
pub fn efb_width(pad: u32) -> u32 {
    GUEST_W as u32 + 2 * pad
}

/// An RGBA8 image `src_w` wide whose guest area starts at column `src_pad`, as an image `dst_w` wide whose
/// guest area starts at `dst_pad` (a state saved at another picture shape). Columns the source lacks repeat
/// its first or last.
pub fn reframe(src: &[u8], src_w: u32, h: u32, src_pad: u32, dst_w: u32, dst_pad: u32) -> Vec<u8> {
    let (sw, dw) = (src_w as usize, dst_w as usize);
    let mut out = Vec::with_capacity(dw * h as usize * 4);
    for y in 0..h as usize {
        let row = &src[y * sw * 4..(y + 1) * sw * 4];
        for x in 0..dw {
            let sx = (x as i64 - dst_pad as i64 + src_pad as i64).clamp(0, sw as i64 - 1) as usize;
            out.extend_from_slice(&row[sx * 4..sx * 4 + 4]);
        }
    }
    out
}

/// A rectangle of the host EFB in its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The part of the EFB that is the picture. `guest` is the guest's copy (in its own coordinates), `pad` the
/// extension, `aspect` the shape wanted (`None`: the guest's own picture, only moved by `pad`). The result
/// has the wanted shape, is centred on the guest's picture and stays inside the EFB.
pub fn visible(guest: Rect, pad: u32, aspect: Option<f32>) -> Rect {
    let moved = Rect {
        x: guest.x + pad,
        ..guest
    };
    let Some(a) = aspect else { return moved };
    if pad == 0 || guest.h == 0 {
        return moved;
    }
    let total = efb_width(pad);
    // an even width, so that the picture is centred on a pixel
    let w = (((guest.h as f32 * a / 2.0).round() as u32) * 2)
        .max(guest.w)
        .min(total);
    // twice the guest picture's centre, so that an odd width loses nothing
    let centre2 = 2 * moved.x + moved.w;
    let x = (centre2.saturating_sub(w) / 2).min(total - w);
    Rect { x, w, ..guest }
}

/// How a draw is treated, decided from the XF state, the viewport and scissor and its vertices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// A perspective projection over the whole picture: the 3D world. Widened.
    Scene,
    /// A flat orthographic layer that spans the picture's width (fade, wipe, letterbox bar). Stretched across
    /// the whole width.
    Fill,
    /// A blended image that spans the picture's width (a gradient band, text on a transparent ground): extended
    /// across the whole width, its edge column continued.
    Backdrop,
    /// A pre-rendered movie frame (the THP player's Y, U and V planes): never widened, kept at its 4:3
    /// place between black pillars.
    Movie,
    /// An image that spans the picture's width and is a picture of its own: an opaque one, or a blended one
    /// from a big texture (a background). Kept at 4:3; while the frame has no `Scene`, the renderer paints
    /// the sides behind it with a blurred, darkened enlargement of the picture (`Renderer::side_fill`).
    Image,
    /// Anything else (HUD, menus, 3D in a window of the screen): kept where the guest put it.
    Ui,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Scene => "scene",
            Class::Fill => "fill",
            Class::Backdrop => "backdrop",
            Class::Movie => "movie",
            Class::Image => "image",
            Class::Ui => "ui",
        }
    }
}

/// What `classify` looks at.
#[derive(Clone, Copy, Debug)]
pub struct Probe {
    pub perspective: bool,
    /// Viewport x, y, w, h in the guest's pixels.
    pub viewport: [f32; 4],
    /// Scissor x, y, w, h in the guest's pixels.
    pub scissor: [i32; 4],
    /// Whether a TEV stage samples a texture.
    pub textured: bool,
    /// Smallest and largest x of the vertices in the guest's pixels (orthographic draws only).
    pub x_span: (f32, f32),
    /// Three or more 8-bit intensity textures: the planes of a movie frame.
    pub movie: bool,
    /// Colour blending (or a logic op) is on.
    pub blended: bool,
    /// Size of the first texture.
    pub tex_size: (u32, u32),
}

/// The factor by which the guest already widened its projection: the aspect it built it for (`proj_aspect`)
/// over 4:3, when that is between 1 and the picture's factor `k` (else 1).
pub fn guest_widening(proj_aspect: f32, k: f32) -> f32 {
    let g = proj_aspect / (4.0 / 3.0);
    if g.is_finite() && g >= 1.0 - 1e-3 && g <= k * 1.02 + 1e-3 {
        g.max(1.0)
    } else {
        1.0
    }
}

/// A scene drawn with a viewport the guest itself widened (the JP game gives its camera a view width of `640 * k`,
/// and the viewport follows): the viewport is moved so that its middle is the picture's middle, and the part of
/// the guest's widening (`guest`, from the projection) that the viewport already carries is taken off, so the
/// scene is neither shifted nor stretched a second time. The result can be below 1: a draw whose projection
/// stayed 4:3 (the JP units) in the wider viewport is narrower than the viewport and must be squeezed back.
/// A viewport of 640 or less is returned as it is.
pub fn widened_view(vp: [f32; 4], guest: f32) -> ([f32; 4], f32) {
    let v = vp[2] / GUEST_W;
    if v <= 1.001 {
        return (vp, guest);
    }
    ([vp[0] - (vp[2] - GUEST_W) / 2.0, vp[1], vp[2], vp[3]], guest / v)
}

/// A vertex's x (clip x over w) in the guest's pixels under `viewport`.
pub fn guest_px(ndc: f32, viewport: [f32; 4]) -> f32 {
    viewport[0] + (ndc + 1.0) * 0.5 * viewport[2]
}

/// Whether the viewport spans the picture's width.
fn viewport_full(vp: [f32; 4]) -> bool {
    vp[0] <= 1.0 && vp[0] + vp[2] >= PIC_W - 1.0
}

/// Whether the scissor spans (most of) the picture.
fn scissor_full(sc: [i32; 4]) -> bool {
    sc[0] <= 32 && sc[0] + sc[2] >= PIC_W as i32 - 32
}

/// Continue a texture coordinate across the extension of a backdrop: each vertex moved from guest pixel
/// `old[i]` to `new[i]` in x, and `uv[i]` is one of its texture coordinate components. The component keeps
/// the slope it has across the quad (so the image is not stretched, only continued past its edge).
pub fn extend_uv(old: &[f32], new: &[f32], uv: &mut [f32]) {
    let n = old.len().min(new.len()).min(uv.len());
    if n < 2 {
        return;
    }
    let (mut lo, mut hi) = (0, 0);
    for i in 0..n {
        if old[i] < old[lo] {
            lo = i;
        }
        if old[i] > old[hi] {
            hi = i;
        }
    }
    let span = old[hi] - old[lo];
    if span <= 0.0 {
        return;
    }
    let slope = (uv[hi] - uv[lo]) / span;
    for i in 0..n {
        uv[i] += slope * (new[i] - old[i]);
    }
}

/// How a draw's horizontal extent (guest pixels) sits against the picture, for the trace.
pub fn span_kind(span: (f32, f32)) -> &'static str {
    if span.0 > span.1 {
        "none"
    } else if span.0 <= 1.0 && span.1 >= PIC_W - 1.0 {
        "picture"
    } else if span.0 < 0.0 || span.1 > GUEST_W {
        "crosses-edge"
    } else {
        "inside"
    }
}

pub fn classify(p: &Probe) -> Class {
    if p.movie && !p.perspective {
        return Class::Movie;
    }
    if !viewport_full(p.viewport) || !scissor_full(p.scissor) {
        return Class::Ui;
    }
    if p.perspective {
        return Class::Scene;
    }
    // a layer from edge to edge: a fade, a wipe, a bar when flat; an image (a background) when textured
    if p.x_span.0 <= 1.0 && p.x_span.1 >= PIC_W - 1.0 {
        if !p.textured {
            Class::Fill
        } else if !p.blended
            || (p.tex_size.0 >= IMAGE_MIN.0 && p.tex_size.1 >= IMAGE_MIN.1)
        {
            // a picture (key art, an emblem, a parchment, a background): one image, not a texture that
            // continues; it stays at 4:3 and the renderer fills the sides behind it
            Class::Image
        } else {
            Class::Backdrop
        }
    } else {
        Class::Ui
    }
}

/// The columns of the host EFB outside the 4:3 picture, as (x, width): what a movie frame blackens.
pub fn pillars(pad: u32) -> [(u32, u32); 2] {
    let total = efb_width(pad);
    let right = pad + PIC_W as u32;
    [(0, pad), (right, total - right)]
}

/// How a draw's vertices move in x.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Move {
    /// Untouched.
    None,
    /// Clip x becomes `x * scale + offset * w` (a 3D scene's projection widened).
    Scene { scale: f32, offset: f32 },
    /// A full-width layer: vertices at the picture's edges go to the EFB's edges, the others keep their pixel.
    Fill { viewport: [f32; 4], pad: u32 },
}

impl Move {
    /// The new clip x of a vertex with clip x `x` and w `w`.
    pub fn apply(self, x: f32, w: f32) -> f32 {
        match self {
            Move::None => x,
            Move::Scene { scale, offset } => x * scale + offset * w,
            Move::Fill { viewport, pad } => {
                let px = guest_px(x / w, viewport);
                let total = efb_width(pad) as f32;
                let ndc = if px <= 1.0 {
                    -1.0
                } else if px >= PIC_W - 1.0 {
                    1.0
                } else {
                    2.0 * (px + pad as f32) / total - 1.0
                };
                ndc * w
            }
        }
    }
}

/// Where a draw goes in the host EFB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// Viewport x, y, w, h in host EFB pixels.
    pub viewport: [f32; 4],
    /// Scissor x, y, w, h in host EFB pixels.
    pub scissor: [i32; 4],
    pub mv: Move,
}

/// Place a draw of class `class` with the guest's `viewport` and `scissor` into an EFB with `pad` extra
/// columns on each side.
pub fn place(
    class: Class,
    pad: u32,
    viewport: [f32; 4],
    scissor: [i32; 4],
    guest: f32,
) -> Placement {
    let p = pad as f32;
    let total = efb_width(pad) as f32;
    let shifted = Placement {
        viewport: [viewport[0] + p, viewport[1], viewport[2], viewport[3]],
        scissor: [scissor[0] + pad as i32, scissor[1], scissor[2], scissor[3]],
        mv: Move::None,
    };
    if pad == 0 {
        return shifted;
    }
    let spread = Placement {
        viewport: [0.0, viewport[1], total, viewport[3]],
        scissor: [0, scissor[1], total as i32, scissor[3]],
        mv: Move::None,
    };
    match class {
        // what the guest keeps off the screen (a slide-in's start, drawn beyond the edge) stays hidden: the
        // scissor never reaches the extension, whatever size the guest gave it
        Class::Ui | Class::Movie | Class::Image => {
            let x0 = shifted.scissor[0].max(pad as i32);
            let x1 = (shifted.scissor[0] + shifted.scissor[2]).min(pad as i32 + GUEST_W as i32);
            Placement {
                scissor: [x0, shifted.scissor[1], (x1 - x0).max(0), shifted.scissor[3]],
                ..shifted
            }
        }
        Class::Fill | Class::Backdrop => Placement {
            mv: Move::Fill { viewport, pad },
            ..spread
        },
        Class::Scene => Placement {
            // the guest's NDC -1..1 spans its viewport; over the whole EFB the same pixels need that
            // viewport's share of it, moved to where the viewport sits
            mv: Move::Scene {
                scale: viewport[2] / total * guest,
                offset: (2.0 * (viewport[0] + p) + viewport[2]) / total - 1.0,
            },
            ..spread
        },
    }
}

/// The counters `FEPOR_TRACE=wide` prints once per frame.
#[derive(Default, Clone, Copy, Debug)]
pub struct Counts {
    pub scene: u32,
    pub fill: u32,
    pub backdrop: u32,
    pub movie: u32,
    pub image: u32,
    pub ui: u32,
}

impl Counts {
    pub fn add(&mut self, c: Class) {
        match c {
            Class::Scene => self.scene += 1,
            Class::Fill => self.fill += 1,
            Class::Backdrop => self.backdrop += 1,
            Class::Movie => self.movie += 1,
            Class::Image => self.image += 1,
            Class::Ui => self.ui += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_VP: [f32; 4] = [0.0, 0.0, 640.0, 480.0];
    const FULL_SC: [i32; 4] = [0, 0, 640, 480];
    const PIC_VP: [f32; 4] = [0.0, 0.0, 608.0, 448.0];

    fn probe(perspective: bool, textured: bool, span: (f32, f32)) -> Probe {
        Probe {
            perspective,
            viewport: FULL_VP,
            scissor: FULL_SC,
            textured,
            x_span: span,
            movie: false,
            blended: true,
            tex_size: (0, 0),
        }
    }

    #[test]
    fn a_viewport_the_guest_widened_is_centred_and_not_stretched_again() {
        // JP at 21:9: the camera's view width is 1120, the projection was built for it (guest factor 1.75)
        let (vp, guest) = widened_view([0.0, 0.0, 1120.0, 480.0], 1.75);
        assert_eq!(vp, [-240.0, 0.0, 1120.0, 480.0]);
        assert!((guest - 1.0).abs() < 1e-6);
        let p = place(Class::Scene, 240, vp, [0, 0, 608, 448], guest);
        match p.mv {
            Move::Scene { scale, offset } => {
                assert!((scale - 1.0).abs() < 1e-6, "scale {scale}");
                assert!(offset.abs() < 1e-6, "offset {offset}");
            }
            m => panic!("{m:?}"),
        }
        // a 640 viewport (EU, US, 4:3) is untouched
        // a draw of the same frame whose projection stayed 4:3 (the JP units): squeezed back, not stretched
        let (_, units) = widened_view([0.0, 0.0, 1120.0, 480.0], 1.0);
        assert!((units - 1.0 / 1.75).abs() < 1e-6);
        let same = widened_view([0.0, 0.0, 640.0, 480.0], 1.75);
        assert_eq!(same, ([0.0, 0.0, 640.0, 480.0], 1.75));
    }

    #[test]
    fn pad_follows_aspect_in_steps() {
        assert_eq!(pad_for_aspect(4.0 / 3.0), 0);
        assert_eq!(pad_for_aspect(1.0), 0);
        assert_eq!(pad_for_aspect(f32::NAN), 0);
        // 16:9: (853.3 - 640) / 2 = 106.7 -> next multiple of 8
        assert_eq!(pad_for_aspect(16.0 / 9.0), 112);
        // 21:9: exactly 240
        assert_eq!(pad_for_aspect(21.0 / 9.0), 240);
        // wider than 21:9 is capped
        assert_eq!(pad_for_aspect(32.0 / 9.0), 240);
        assert_eq!(efb_width(112), 864);
        assert_eq!(efb_width(0), 640);
    }

    #[test]
    fn layout_follows_the_choice() {
        assert_eq!(layout(Aspect::Fit, Some(2.0)), (0, None));
        assert_eq!(layout(Aspect::Stretch, Some(2.0)), (0, None));
        assert_eq!(layout(Aspect::Wide16x9, None), (0, None));
        assert_eq!(
            layout(Aspect::Widescreen16x9, None),
            (112, Some(16.0 / 9.0))
        );
        assert_eq!(
            layout(Aspect::Widescreen21x9, Some(1.0)),
            (240, Some(MAX_ASPECT))
        );
        // a window of any shape: from 4:3 to 21:9
        assert_eq!(layout(Aspect::Auto, Some(1.0)), (0, Some(4.0 / 3.0)));
        assert_eq!(
            layout(Aspect::Auto, Some(16.0 / 9.0)),
            (112, Some(16.0 / 9.0))
        );
        assert_eq!(
            layout(Aspect::Auto, Some(32.0 / 9.0)),
            (240, Some(MAX_ASPECT))
        );
        assert_eq!(layout(Aspect::Auto, None), (112, Some(16.0 / 9.0)));
    }

    #[test]
    fn visible_is_centred_and_shaped() {
        // the game's 608x448 picture at the EFB's top left
        let guest = Rect {
            x: 0,
            y: 0,
            w: 608,
            h: 448,
        };
        assert_eq!(visible(guest, 0, None), guest);
        assert_eq!(visible(guest, 0, Some(16.0 / 9.0)), guest);
        let pad = pad_for_aspect(16.0 / 9.0);
        let r = visible(guest, pad, Some(16.0 / 9.0));
        assert_eq!((r.y, r.h), (0, 448));
        assert_eq!(r.w, 796);
        // centred on the guest picture's centre (304 + pad) and inside the EFB
        assert_eq!(r.x * 2 + r.w, 2 * (304 + pad));
        assert!(r.x + r.w <= efb_width(pad));
        assert_eq!(r.x, 18);
        let pad = pad_for_aspect(21.0 / 9.0);
        let r = visible(guest, pad, Some(21.0 / 9.0));
        assert_eq!(r.w, 1046);
        assert!(r.x + r.w <= efb_width(pad));
        // no shape: the guest's picture, moved
        assert_eq!(visible(guest, 112, None), Rect { x: 112, ..guest });
        // an extension too small for the shape: the picture is what fits
        let r = visible(
            Rect {
                x: 0,
                y: 0,
                w: 640,
                h: 528,
            },
            8,
            Some(21.0 / 9.0),
        );
        assert!(r.x + r.w <= efb_width(8));
    }

    #[test]
    fn classifies_by_projection_viewport_and_scissor() {
        assert_eq!(classify(&probe(true, true, (0.0, 0.0))), Class::Scene);
        // the guest's 2D layers use a 608x448 viewport
        let mut p = probe(true, false, (0.0, 0.0));
        p.viewport = PIC_VP;
        p.scissor = [0, 0, 608, 448];
        assert_eq!(classify(&p), Class::Scene);
        // a flat quad over the 608 columns of the picture (ndc -1..0.9 in a 640 viewport)
        assert_eq!(classify(&probe(false, false, (0.0, 608.0))), Class::Fill);
        // beyond the edges still fills
        assert_eq!(classify(&probe(false, false, (-40.0, 700.0))), Class::Fill);
        // a blended image from edge to edge is a backdrop: extended, its edge column continued
        assert_eq!(classify(&probe(false, true, (0.0, 608.0))), Class::Backdrop);
        // an opaque one is a picture: kept at 4:3, the sides filled behind it
        let mut p = probe(false, true, (0.0, 608.0));
        p.blended = false;
        assert_eq!(classify(&p), Class::Image);
        // a blended one from a big texture is a background, the same; a narrow band stays a backdrop
        let mut p = probe(false, true, (0.0, 608.0));
        p.tex_size = (608, 448);
        assert_eq!(classify(&p), Class::Image);
        p.tex_size = (608, 48);
        assert_eq!(classify(&p), Class::Backdrop);
        // a flat element that does not span the width
        assert_eq!(classify(&probe(false, false, (100.0, 300.0))), Class::Ui);
        // a 3D window of the screen (a portrait): perspective, but small viewport
        let mut p = probe(true, true, (0.0, 0.0));
        p.viewport = [100.0, 50.0, 200.0, 200.0];
        assert_eq!(classify(&p), Class::Ui);
        // full viewport, but the scissor shows only a box
        let mut p = probe(true, true, (0.0, 0.0));
        p.scissor = [100, 100, 200, 200];
        assert_eq!(classify(&p), Class::Ui);
    }

    #[test]
    fn a_yuv_draw_is_a_movie() {
        // three I8 planes drawn as an orthographic full-picture quad
        let mut p = probe(false, true, (0.0, 608.0));
        p.movie = true;
        assert_eq!(classify(&p), Class::Movie);
        // even with a viewport that is not the picture's
        p.viewport = [0.0, 0.0, 300.0, 300.0];
        assert_eq!(classify(&p), Class::Movie);
        // a movie is never widened or stretched
        let m = place(Class::Movie, 112, FULL_VP, FULL_SC, 1.0);
        assert_eq!(m.mv, Move::None);
        assert_eq!(m.viewport[0], 112.0);
        assert_eq!(m.scissor, [112, 0, 640, 480]);
    }

    #[test]
    fn pillars_are_the_columns_outside_the_picture() {
        assert_eq!(pillars(0), [(0, 0), (608, 32)]);
        let p = pillars(112);
        assert_eq!(p, [(0, 112), (720, 144)]);
        // together with the picture they cover the EFB exactly
        assert_eq!(p[0].1 + 608 + p[1].1, efb_width(112));
        assert_eq!(p[0].0 + p[0].1, 112);
        assert_eq!(p[1].0, 112 + 608);
    }

    #[test]
    fn places_by_class() {
        let pad = 112;
        let total = 864.0;
        let ui = place(
            Class::Ui,
            pad,
            [10.0, 20.0, 300.0, 100.0],
            [10, 20, 300, 100],
            1.0,
        );
        assert_eq!(ui.viewport, [122.0, 20.0, 300.0, 100.0]);
        assert_eq!(ui.scissor, [122, 20, 300, 100]);
        assert_eq!(ui.mv, Move::None);
        // a scissor larger than the guest's EFB does not reach the extension
        let big = place(Class::Ui, pad, FULL_VP, [-50, 0, 2000, 480], 1.0);
        assert_eq!(big.scissor, [112, 0, 640, 480]);
        let fill = place(Class::Fill, pad, PIC_VP, [0, 16, 608, 432], 1.0);
        assert_eq!(fill.viewport, [0.0, 0.0, total, 448.0]);
        assert_eq!(fill.scissor, [0, 16, 864, 432]);
        assert!(matches!(fill.mv, Move::Fill { .. }));
        let scene = place(Class::Scene, pad, FULL_VP, FULL_SC, 1.0);
        assert_eq!(scene.viewport, [0.0, 0.0, total, 480.0]);
        assert_eq!(scene.scissor, [0, 0, 864, 480]);
        let Move::Scene { scale, offset } = scene.mv else {
            panic!()
        };
        assert!((scale - 640.0 / 864.0).abs() < 1e-6);
        assert!(offset.abs() < 1e-6);
    }

    #[test]
    fn a_projection_the_guest_widened_is_not_widened_again() {
        // the guest built the projection for 864/640 times the aspect: the host adds nothing
        let k = 864.0 / 640.0;
        let s = place(Class::Scene, 112, FULL_VP, FULL_SC, k);
        assert_eq!(
            s.mv,
            Move::Scene {
                scale: 1.0,
                offset: 0.0
            }
        );
        assert_eq!(s.mv.apply(0.3, 2.0), 0.3);
        assert_eq!(s.viewport, [0.0, 0.0, 864.0, 480.0]);
    }

    /// The aspect factor the guest already applied, read back from the projection's shape.
    #[test]
    fn guest_widening_is_read_from_the_projection() {
        assert!((guest_widening(4.0 / 3.0, 1.35) - 1.0).abs() < 1e-6);
        assert!((guest_widening(16.0 / 9.0, 1.35) - 4.0 / 3.0).abs() < 1e-3);
        // not a 4:3 camera, or nonsense: nothing was applied
        assert_eq!(guest_widening(1.0, 1.35), 1.0);
        assert_eq!(guest_widening(0.0, 1.35), 1.0);
        assert_eq!(guest_widening(4.0, 1.35), 1.0);
    }

    #[test]
    fn scene_pixels_keep_their_place() {
        // a vertex at the guest's pixel x lands at x + pad on the wide EFB, whatever viewport it was drawn in
        let pad = 112u32;
        for vp in [FULL_VP, PIC_VP, [16.0, 0.0, 600.0, 480.0]] {
            let s = place(Class::Scene, pad, vp, FULL_SC, 1.0);
            for px in [0.0f32, 100.0, 320.0, 600.0] {
                let ndc = (px - vp[0]) / vp[2] * 2.0 - 1.0;
                // clip x with w = 3
                let w = 3.0;
                let wide_ndc = s.mv.apply(ndc * w, w) / w;
                let wide_px = (wide_ndc + 1.0) / 2.0 * s.viewport[2] + s.viewport[0];
                assert!(
                    (wide_px - (px + pad as f32)).abs() < 1e-3,
                    "{vp:?} {px} -> {wide_px}"
                );
            }
        }
    }

    #[test]
    fn backdrop_uv_continues_past_the_edges() {
        // a quad over the picture's 608 columns with u 0..1, vertices moved to -112 and 752
        let old = [0.0, 608.0, 608.0, 0.0];
        let new = [-112.0, 752.0, 752.0, -112.0];
        let mut u = [0.0, 1.0, 1.0, 0.0];
        extend_uv(&old, &new, &mut u);
        assert!((u[0] + 112.0 / 608.0).abs() < 1e-6);
        assert!((u[1] - (1.0 + 144.0 / 608.0)).abs() < 1e-6);
        // a component that does not change with x stays
        let mut v = [0.0, 0.0, 1.0, 1.0];
        extend_uv(&old, &new, &mut v);
        assert_eq!(v, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn fill_reaches_the_edges_and_keeps_the_middle() {
        let pad = 112u32;
        let total = efb_width(pad) as f32;
        let f = place(Class::Fill, pad, FULL_VP, FULL_SC, 1.0);
        // the quad's edges (guest pixels 0 and 608 of a 640 viewport) go to the EFB's edges
        assert_eq!(f.mv.apply(-1.0, 1.0), -1.0);
        assert_eq!(f.mv.apply(0.9, 1.0), 1.0);
        // a vertex in the middle keeps its pixel
        let px = 320.0;
        let ndc = f.mv.apply(0.0, 1.0);
        assert!(((ndc + 1.0) / 2.0 * total - (px + pad as f32)).abs() < 1e-3);
    }

    #[test]
    fn four_by_three_changes_nothing() {
        for class in [
            Class::Scene,
            Class::Fill,
            Class::Backdrop,
            Class::Movie,
            Class::Ui,
        ] {
            let p = place(class, 0, FULL_VP, FULL_SC, 1.0);
            assert_eq!(p.viewport, FULL_VP);
            assert_eq!(p.scissor, FULL_SC);
            assert_eq!(p.mv, Move::None);
        }
    }

    #[test]
    fn reframe_moves_the_guest_columns() {
        // 4 columns of one pixel each: [a b c d], guest area starts at 1 (pad 1, 2 guest columns b c)
        let src: Vec<u8> = (1..=4u8).flat_map(|v| [v; 4]).collect();
        // to 6 wide with the guest area at 2: [a a b c d d] -> columns 1,1,2,3,4,4 shifted by one
        let out = reframe(&src, 4, 1, 1, 6, 2);
        let cols: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        assert_eq!(cols, [1, 1, 2, 3, 4, 4]);
        // and to a narrower one without the extension
        let out = reframe(&src, 4, 1, 1, 2, 0);
        let cols: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        assert_eq!(cols, [2, 3]);
    }
}
