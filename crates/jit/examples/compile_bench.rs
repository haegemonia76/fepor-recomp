//! Cost of compiling the game's code (ticket #102): compiles every function of a `main.dol` on this thread,
//! the work `Jit::precompile` spreads over its background workers, and prints the time.
//!
//! Usage: `cargo run --release -p fepor-jit --example compile_bench -- <main.dol> [game id] [cold]`
//! (the game id picks the analysis settings; default GFEP01; `cold` compiles with the cheap tier of
//! `Jit::enable_tiering`, as the game does for the first call of each function). Compare two builds with the
//! same file; run it with nothing else busy, the first run warms the file cache.

use std::time::Instant;

use fepor_core::dol::Dol;
use fepor_core::version;
use fepor_jit::Jit;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: compile_bench <main.dol> [game id]");
    let game_id = args.next().unwrap_or_else(|| "GFEP01".into());
    let bytes = std::fs::read(&path).expect("read main.dol");
    let check = version::check(&game_id, &bytes);
    let dol = Dol::parse(bytes).expect("parse main.dol");
    let cfg = check.analysis_defaults();
    let analysis = fepor_core::analysis::analyze(&dol, &cfg);
    let symbols = fepor_runtime::hle::symbols();
    let starts: Vec<u32> = analysis.functions.iter().map(|f| f.start).collect();
    let jit = Jit::install(dol, &analysis, &cfg.hle, &symbols, false);
    if args.next().as_deref() == Some("cold") {
        jit.enable_tiering();
    }
    let t = Instant::now();
    let mut compiled = 0;
    for &s in &starts {
        // a function the runtime implements itself has no entry to compile
        compiled += jit.entry(s).is_some() as usize;
    }
    let ms = t.elapsed().as_secs_f64() * 1e3;
    println!(
        "{} of {} functions compiled in {ms:.0} ms ({:.3} ms each)",
        compiled,
        starts.len(),
        ms / compiled.max(1) as f64
    );
}
