//! The same vectors through the cold tier (ticket #102): cheap code, no optimisation passes, hit counters.

mod vectors_run;

#[test]
fn cold_tier_instructions_match_the_reference_vectors() {
    let (cases, dol, addrs) = vectors_run::load();
    let jit = vectors_run::install(dol);
    jit.enable_tiering();
    vectors_run::run(jit, &cases, &addrs, |_, _| {});
}
