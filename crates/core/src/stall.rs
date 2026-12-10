//! `FEPOR_TRACE=stall`: where the guest thread loses time. Audio is produced only when the guest answers the
//! AI interrupt, so a guest that is away for 50 ms leaves a gap (crackle). The guest is away in compiled code
//! (no safe point reached) or in a host call; this times both. Every second the spans that took 10 ms or more
//! are printed with their longest duration, and `poll gap` is the longest time between two safe points.

use std::sync::{LazyLock, Mutex};
use std::time::Instant;

static ON: LazyLock<bool> = LazyLock::new(|| {
    std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "stall" || x == "all"))
});

struct Stats {
    max: Vec<(&'static str, u64)>,
    since: Instant,
    last_poll: Option<Instant>,
}

static STATS: LazyLock<Mutex<Stats>> = LazyLock::new(|| {
    Mutex::new(Stats {
        max: Vec::new(),
        since: Instant::now(),
        last_poll: None,
    })
});

fn note(s: &mut Stats, name: &'static str, ns: u64) {
    match s.max.iter_mut().find(|e| e.0 == name) {
        Some(e) => e.1 = e.1.max(ns),
        None => s.max.push((name, ns)),
    }
    if s.since.elapsed().as_secs() >= 1 {
        let slow: Vec<String> = s
            .max
            .iter()
            .filter(|e| e.1 >= 10_000_000)
            .map(|e| format!("{} {} ms", e.0, e.1 / 1_000_000))
            .collect();
        if !slow.is_empty() {
            eprintln!("stall: {}", slow.join(", "));
        }
        s.max.clear();
        s.since = Instant::now();
    }
}

/// Run `f` and record how long it took under `name`.
pub fn time<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    if !*ON {
        return f();
    }
    let t = Instant::now();
    let r = f();
    let ns = t.elapsed().as_nanos() as u64;
    note(&mut STATS.lock().unwrap_or_else(|e| e.into_inner()), name, ns);
    r
}

/// A safe point of the guest was reached.
pub fn poll() {
    if !*ON {
        return;
    }
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(t) = s.last_poll.replace(now) {
        note(&mut s, "poll gap", now.duration_since(t).as_nanos() as u64);
    }
}
