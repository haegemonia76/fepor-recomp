//! Writes the widescreen aspect into the guest's camera (ADR 0087, `fepor_core::widecam`).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use fepor_core::widecam;

/// Address of the pointer to the current camera object, by game id (ADR 0087): `r13 + displacement` of the
/// `lwz r, d(r13)` that the game's camera code (`C_MTXPerspective`'s callers) uses. r13 is the small-data base the
/// start-up code sets (`lis`/`ori`). EU: r13 = 0x8037d040, d = -0x7ab0; US: 0x8036eda0, -0x7aa8; JP (the T-En fan
/// translation): 0x8036c7a0, -0x7aa8. The JP camera has no aspect field (see `jp_frame`).
fn camera_ptr(game: &str) -> Option<u32> {
    match game {
        "GFEP01" => Some(0x8037_5590),
        "GFEE01" => Some(0x8036_72F8),
        "GFEJ01" => Some(0x8036_4CF8),
        _ => None,
    }
}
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
/// widened one. Only the three known versions have a camera address; elsewhere the renderer widens the
/// projection itself.
pub fn frame(retraces: u64, ram: &mut [u8], game: Option<&str>) {
    let k = widecam::factor();
    let applied = f32::from_bits(APPLIED.load(Ordering::Relaxed));
    if LAST_RETRACE.swap(retraces, Ordering::Relaxed) == retraces && k == applied {
        return;
    }
    let Some(ptr) = game.and_then(camera_ptr) else {
        return;
    };
    if k == 1.0 && applied == 1.0 {
        return;
    }
    if game == Some("GFEJ01") {
        jp_frame(ram, ptr, applied, k);
        return;
    }
    let Some(cam) = rd(ram, ptr).filter(|c| (0x8000_0000..0x8180_0000).contains(c)) else {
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

/// The JP game (the T-En translation): the camera has no aspect field, its projection and its viewport are built
/// from the view width `+0xC`, which the camera code sets again every frame from the float constant `640.0` at
/// `r2 - 0x78dc` (`lfs f2, -0x78dc(r2)` at `0x80066c2c`, `0x80066e30`, `0x800671c8` and `0x80067560`: those four are
/// every load of it, all camera code). The constant is made `640 * k`, so that every frame the game itself puts the
/// widened view width into the camera before the projection and the viewport are built; the camera that exists now
/// gets it at once.
const JP_WIDTH_CONST: u32 = 0x8036_6C44;

fn jp_frame(ram: &mut [u8], cam_ptr: u32, applied: f32, k: f32) {
    let put = |ram: &mut [u8], addr: u32, v: f32| {
        let a = (addr & 0x01FF_FFFF) as usize;
        ram[a..a + 4].copy_from_slice(&v.to_bits().to_be_bytes());
    };
    let mut done = false;
    if let Some(c) = rd(ram, JP_WIDTH_CONST).map(f32::from_bits) {
        if let Some(want) = widecam::target_view_width((c, 480.0), applied, k) {
            put(ram, JP_WIDTH_CONST, want);
            done = true;
            if std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "wide")) {
                eprintln!("widecam: JP width constant {c} -> {want} (factor {k:.3})");
            }
        }
    }
    if let Some(cam) = rd(ram, cam_ptr).filter(|c| (0x8000_0000..0x8180_0000).contains(c)) {
        let f = |off| rd(ram, cam + off).map(f32::from_bits);
        if let (Some(w), Some(h)) = (f(OFF_VIEW_W), f(OFF_VIEW_H)) {
            if let Some(want) = widecam::target_view_width((w, h), applied, k) {
                put(ram, cam + OFF_VIEW_W, want);
                done = true;
            }
        }
    }
    if done || k == 1.0 {
        APPLIED.store(k.to_bits(), Ordering::Relaxed);
    }
}
