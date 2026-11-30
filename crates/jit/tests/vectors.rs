//! The instruction vectors of ADR 0008 run through the Cranelift backend with the optimising settings only.

mod vectors_run;

#[test]
fn jit_instructions_match_the_reference_vectors() {
    let (cases, dol, addrs) = vectors_run::load();
    let jit = vectors_run::install(dol);
    vectors_run::run(jit, &cases, &addrs, |_, _| {});
}
