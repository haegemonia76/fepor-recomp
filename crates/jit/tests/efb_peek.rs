//! ADR 0078: a guest load from the EFB peek window (GXPeekZ at 0xC8400344, the address of ticket #78)
//! runs through the compiled code and the real bus without a fatal error, and reads the documented
//! value. The test process's machine has the counting sink, which has no EFB: far Z, nothing in front.

use std::collections::HashMap;

use fepor_core::analysis::analyze;
use fepor_core::config::AnalysisConfig;
use fepor_jit::Jit;
use fepor_runtime::Context;

#[path = "../../ppc-lift/tests/common/mod.rs"]
mod common;
use common::*;

const RAM: usize = 0x0180_0000 + 64;

#[test]
fn a_guest_load_from_the_peek_window_returns_far_z_instead_of_dying() {
    let words = vec![
        0x3C80_C840, // lis r4, 0xC840
        0x8064_0344, // lwz r3, 0x344(r4)   GXPeekZ(209, 0)
        0x3CA0_C800, // lis r5, 0xC800
        0x80C5_0344, // lwz r6, 0x344(r5)   GXPeekARGB(209, 0)
        0x9065_0344, // stw r3, 0x344(r5)   GXPokeARGB(209, 0)
        0x4E80_0020, // blr
    ];
    let case = Case {
        ps1: false,
        words,
        input: vec![],
        output: vec![],
    };
    let (dol, _) = build_dol(&[case]);
    let analysis = analyze(&dol, &AnalysisConfig::default());
    let jit = Jit::install(dol, &analysis, &[], &HashMap::new(), false);
    let mut ram = vec![0u8; RAM];
    let mut c = Context::new(ram.as_mut_ptr());
    c.r[1] = 0x8000_2100;
    c.lr = 0x8000_2200;
    // SAFETY: compiled functions take the guest context.
    unsafe { jit.entry(TEXT).expect("a function")(&mut *c) };
    assert_eq!(c.r[3], 0x00FF_FFFF, "GXPeekZ with nothing to read: far Z");
    assert_eq!(c.r[6], 0, "GXPeekARGB with nothing to read: 0");
}
