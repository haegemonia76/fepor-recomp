//! Widescreen camera (ADR 0087): the guest culls map objects (trees, flowers, units) against its own 4:3 view,
//! which is built from the camera object's aspect field. With a wider picture the renderer asks for a wider
//! aspect, and the runtime writes it into that field once per frame, so the guest's projection and its
//! visibility tests both see the widened view. The renderer then widens only what the guest did not.

use std::sync::atomic::{AtomicU32, Ordering};

static K_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

/// The factor the picture is wider than 4:3 by (1.0: not widened), set by the renderer.
pub fn set_factor(k: f32) {
    K_BITS.store(k.max(1.0).to_bits(), Ordering::Relaxed);
}

pub fn factor() -> f32 {
    f32::from_bits(K_BITS.load(Ordering::Relaxed))
}

/// What the camera's aspect field should hold. `viewport` is the camera's own w and h, `current` the field,
/// `applied` the factor this module wrote last (1.0 when none), `k` the factor wanted. `None`: leave it (the
/// camera is not the full-screen 4:3 one, or the game wrote something else), or it already holds the answer.
pub fn target_aspect(viewport: (f32, f32), current: f32, applied: f32, k: f32) -> Option<f32> {
    let (w, h) = viewport;
    if !(w >= 600.0 && h > 0.0) || !current.is_finite() {
        return None;
    }
    let base = w / h;
    // only the 4:3 camera of the map (a portrait or a menu model has its own shape)
    if (base - 4.0 / 3.0).abs() > 1e-3 {
        return None;
    }
    let near = |a: f32, b: f32| (a - b).abs() <= 1e-4 * b.abs().max(1.0);
    if !(near(current, base) || near(current, base * applied)) {
        return None;
    }
    let want = base * k.max(1.0);
    (current != want).then_some(want)
}

/// The JP game (the T-En translation) has no aspect field: its projection is `view width / view height` of the
/// camera object. What the view width should hold: `640 * k` while the camera is the full-screen 640x480 one
/// (`applied` is the factor written last, 1.0 when none); `None`: leave it (another camera, or it already holds
/// the answer).
pub fn target_view_width(view: (f32, f32), applied: f32, k: f32) -> Option<f32> {
    let (w, h) = view;
    let near = |a: f32, b: f32| (a - b).abs() <= 0.5;
    if !near(h, 480.0) || !(near(w, 640.0) || near(w, 640.0 * applied)) {
        return None;
    }
    let want = 640.0 * k.max(1.0);
    (!near(w, want)).then_some(want)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VP: (f32, f32) = (640.0, 480.0);

    #[test]
    fn widens_the_main_camera_and_restores_it() {
        let base = 640.0 / 480.0;
        let k = 864.0 / 640.0;
        let w = target_aspect(VP, base, 1.0, k).unwrap();
        assert!((w - base * k).abs() < 1e-5);
        // already widened: nothing to write
        assert_eq!(target_aspect(VP, w, k, k), None);
        // back to 4:3
        assert_eq!(target_aspect(VP, w, k, 1.0), Some(base));
    }

    #[test]
    fn four_by_three_writes_nothing() {
        assert_eq!(target_aspect(VP, 640.0 / 480.0, 1.0, 1.0), None);
    }

    #[test]
    fn other_cameras_and_foreign_values_are_left_alone() {
        // a portrait camera
        assert_eq!(target_aspect((200.0, 200.0), 1.0, 1.0, 1.5), None);
        assert_eq!(target_aspect((640.0, 528.0), 640.0 / 528.0, 1.0, 1.5), None);
        // the game wrote something else
        assert_eq!(target_aspect(VP, 2.5, 1.0, 1.5), None);
        assert_eq!(target_aspect(VP, f32::NAN, 1.0, 1.5), None);
    }

    #[test]
    fn the_factor_never_narrows() {
        set_factor(0.5);
        assert_eq!(factor(), 1.0);
        set_factor(1.0);
    }
}

#[cfg(test)]
mod jp_tests {
    use super::*;

    #[test]
    fn the_jp_view_width_follows_the_factor_and_goes_back() {
        // 4:3 camera, nothing written yet: widen
        assert_eq!(target_view_width((640.0, 480.0), 1.0, 1.75), Some(1120.0));
        // already widened: leave it
        assert_eq!(target_view_width((1120.0, 480.0), 1.75, 1.75), None);
        // the picture went back to 4:3: restore
        assert_eq!(target_view_width((1120.0, 480.0), 1.75, 1.0), Some(640.0));
        // a portrait or menu camera, or a value the game wrote: untouched
        assert_eq!(target_view_width((200.0, 200.0), 1.0, 1.75), None);
        assert_eq!(target_view_width((800.0, 480.0), 1.0, 1.75), None);
    }
}
