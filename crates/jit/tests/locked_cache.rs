//! Paired-single loads and stores are compiled inline (ticket #80) for addresses in RAM and in the locked
//! cache (0xE0000000, the game's scratch memory). The RAM path is checked by the instruction vectors
//! (ADR 0008); here the same instructions run on a locked-cache address and must leave the same bytes and the
//! same registers as on a RAM address, for every quantisation type and several scales, with the values the
//! out-of-line rules decide (NaN, infinities, denormals, clamping).

use std::collections::HashMap;

use fepor_core::analysis::analyze;
use fepor_core::config::AnalysisConfig;
use fepor_jit::Jit;
use fepor_runtime::Context;

#[path = "../../ppc-lift/tests/common/mod.rs"]
mod common;
use common::*;

const RAM: usize = 0x0180_0000 + 64;
const RAM_AT: u32 = 0x8000_2100;
const LC_AT: u32 = 0xE000_0100;

#[test]
fn paired_single_accesses_to_the_locked_cache_match_those_to_ram() {
    let words = vec![
        0xF023_1000, // psq_st f1, 0(r3), 0, qr1      (r3 = locked cache)
        0xE043_1000, // psq_l  f2, 0(r3), 0, qr1
        0xF024_1000, // psq_st f1, 0(r4), 0, qr1      (r4 = RAM)
        0xE064_1000, // psq_l  f3, 0(r4), 0, qr1
        0xF023_9020, // psq_st f1, 32(r3), 1, qr1     (W = 1: one value)
        0xE083_9020, // psq_l  f4, 32(r3), 1, qr1
        0xF024_9020, // psq_st f1, 32(r4), 1, qr1
        0xE0A4_9020, // psq_l  f5, 32(r4), 1, qr1
        0x4E80_0020, // blr
    ];
    let case = Case {
        ps1: true,
        words,
        input: vec![],
        output: vec![],
    };
    let (dol, _) = build_dol(&[case]);
    let analysis = analyze(&dol, &AnalysisConfig::default());
    let jit = Jit::install(dol, &analysis, &[], &HashMap::new(), false);
    let entry = jit.entry(TEXT).expect("a function");
    let lc = fepor_runtime::abi::locked_cache_ptr();

    let values = [
        (1.5, -2.25),
        (0.0, -0.0),
        (1e30, -1e30),
        (f64::NAN, 3.0),
        (7.0, f64::NAN),
        (1e-40, 7.0),
        (f64::INFINITY, f64::NEG_INFINITY),
        (65535.7, -128.9),
        (300.5, 255.2),
        (-32769.0, 32768.0),
        (0.4999, 0.5001),
        (-1.0, 126.9),
    ];
    let mut ram = vec![0u8; RAM];
    let mut compared = 0;
    for ty in 0..8u32 {
        for scale in [0u32, 5, 31, 32, 59] {
            let gqr = ty << 16 | scale << 24 | ty | scale << 8;
            for &(a, b) in &values {
                let mut c = Context::new(ram.as_mut_ptr());
                c.r[1] = 0x8000_2000;
                c.lr = 0x8000_2200;
                c.r[3] = LC_AT;
                c.r[4] = RAM_AT;
                c.spr[913] = gqr;
                c.f[1].ps0 = a;
                c.f[1].ps1 = b;
                // SAFETY: the lifetime of `ram` and of the machine's locked cache covers the call; compiled
                // functions take the guest context.
                unsafe {
                    std::ptr::write_bytes(lc.add((LC_AT & 0x3FFF) as usize), 0xA5, 64);
                    ram[(RAM_AT & 0xFFFFFF) as usize..][..64].fill(0xA5);
                    entry(&mut *c);
                }
                let what = format!("type {ty} scale {scale} values {a} {b}");
                for (l, r) in [(2, 3), (4, 5)] {
                    assert_eq!(
                        c.f[l].ps0.to_bits(),
                        c.f[r].ps0.to_bits(),
                        "ps0 of f{l} vs f{r}, {what}"
                    );
                    assert_eq!(
                        c.f[l].ps1.to_bits(),
                        c.f[r].ps1.to_bits(),
                        "ps1 of f{l} vs f{r}, {what}"
                    );
                }
                // SAFETY: as above.
                let locked = unsafe { std::slice::from_raw_parts(lc.add((LC_AT & 0x3FFF) as usize), 64) };
                assert_eq!(
                    locked,
                    &ram[(RAM_AT & 0xFFFFFF) as usize..][..64],
                    "bytes stored, {what}"
                );
                compared += 1;
            }
        }
    }
    assert_eq!(compared, 8 * 5 * values.len());
}
