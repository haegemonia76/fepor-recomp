//! The same vectors through code that was cold and got replaced by the optimising tier (ticket #102):
//! each program is compiled cold by its first call, recompiled with the optimising settings, and run.

mod vectors_run;

#[test]
fn promoted_instructions_match_the_reference_vectors() {
    let (cases, dol, addrs) = vectors_run::load();
    let jit = vectors_run::install(dol);
    jit.enable_tiering();
    vectors_run::run(jit, &cases, &addrs, |jit, start| {
        jit.entry(start).expect("a function");
        assert!(jit.promote(start));
    });
}
