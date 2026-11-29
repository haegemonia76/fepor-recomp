//! Writes the widescreen aspect into the guest's camera (ADR 0087, `fepor_core::widecam`).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use fepor_core::widecam;

/// Address of the pointer to the current camera object (`r13 - 0x7ab0`, r13 = 0x8037d040) of the European game.
const CAMERA_PTR_GFEP01: u32 = 0x8037_5590;
const OFF_VIEW_W: u32 = 0x0C;
const OFF_VIEW_H: u32 = 0x10;
const OFF_ASPECT: u32 = 0x188;

static LAST_RETRACE: AtomicU64 = AtomicU64::new(u64::MAX);
static APPLIED: AtomicU32 = AtomicU32::new(0x3F80_0000);

fn rd(ram: &[u8], addr: u32) -> Option<u32> {
    let a = (addr & 0x01FF_FFFF) as usize;
    ram.get(a..a + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Called from the poll: once per retrace (and when the factor changes) make the main camera's aspect field the
/// widened one. Only the European game's camera is known; elsewhere the renderer widens the projection itself.
pub fn frame(retraces: u64, ram: &mut [u8], game: Option<&str>) {
    let k = widecam::factor();
    let applied = f32::from_bits(APPLIED.load(Ordering::Relaxed));
    if LAST_RETRACE.swap(retraces, Ordering::Relaxed) == retraces && k == applied {
        return;
    }
    if game != Some("GFEP01") || (k == 1.0 && applied == 1.0) {
        return;
    }
    let Some(cam) = rd(ram, CAMERA_PTR_GFEP01).filter(|c| (0x8000_0000..0x8180_0000).contains(c))
    else {
        return;
    };
    let f = |off| rd(ram, cam + off).map(f32::from_bits);
    let (Some(w), Some(h), Some(cur)) = (f(OFF_VIEW_W), f(OFF_VIEW_H), f(OFF_ASPECT)) else {
        return;
    };
    if let Some(want) = widecam::target_aspect((w, h), cur, applied, k) {
        let a = ((cam + OFF_ASPECT) & 0x01FF_FFFF) as usize;
        ram[a..a + 4].copy_from_slice(&want.to_bits().to_be_bytes());
        APPLIED.store(k.to_bits(), Ordering::Relaxed);
        if std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "wide")) {
            eprintln!("widecam: camera {cam:08x} aspect {cur:.4} -> {want:.4} (factor {k:.3})");
        }
    } else if k == 1.0 {
        APPLIED.store(1.0f32.to_bits(), Ordering::Relaxed);
    }
}
