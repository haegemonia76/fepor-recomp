//! Native code backend (ticket M7.0, ADR 0011 and 0024): the lifter's job done in-process with Cranelift.
//!
//! [`Jit`] holds the program (the DOL and its analysis) and compiles guest functions to native code on
//! first use. A compiled function is an `extern "C" fn(*mut Context)` like the generated C++ ones, so the
//! runtime cannot tell the two backends apart. Guest calls go through a table of function pointers whose
//! empty slots compile the callee when first called.

mod fp;
mod translate;

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context as ClifContext;
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Module};
use fepor_core::analysis::{Analysis, Function, JumpTable};
use fepor_core::config::HleEntry;
use fepor_core::dol::Dol;
use fepor_runtime::Context;

pub type HostFn = unsafe extern "C" fn(*mut Context);

/// Functions a call to which the runtime implements (`fepor_hle_<name>`): name to address.
pub type HleSymbols = HashMap<String, usize>;

struct State {
    module: JITModule,
    clif: ClifContext,
    fbc: FunctionBuilderContext,
    imports: HashMap<String, FuncId>,
    counter: u32,
    compiled: u32,
    compile_ms: f64,
    /// The cheap tier (see `Jit::enable_tiering`): fast to compile, slower code, counts its calls.
    cold: bool,
}

/// The one compiler of the process: JIT code holds its address, so it lives in a static.
static JIT: OnceLock<Jit> = OnceLock::new();

/// The compiler and the code it produced.
pub struct Jit {
    dol: Dol,
    functions: Vec<Function>,
    index: HashMap<u32, usize>,
    tables: HashMap<u32, JumpTable>,
    hle: HashMap<u32, HleEntry>,
    /// Addresses after the first call of a function that saves a context (see `HleEntry::resumes_at`).
    save_targets: BTreeSet<u32>,
    table: Box<[AtomicPtr<u8>]>,
    trace_calls: bool,
    /// `FEPOR_TRACE=jit`: how long compiling takes.
    trace_jit: bool,
    /// Resume variants (`resume_entry`) by function index.
    resumes: Mutex<HashMap<usize, usize>>,
    state: Mutex<State>,
    /// How often each function was entered or looped back in the cold tier (`translate::HOT_HITS`).
    counts: Box<[AtomicU32]>,
    hle_symbols: HleSymbols,
    /// The optimising compiler, created when the first function is promoted.
    hot: Mutex<Option<State>>,
    /// Where cold code sends the index of a function that got hot; set by `enable_tiering`.
    promote_tx: OnceLock<Mutex<mpsc::Sender<usize>>>,
}

// SAFETY: the code pointers are immutable once published and the compiler state is behind a mutex.
unsafe impl Send for Jit {}
unsafe impl Sync for Jit {}

impl Jit {
    /// Set up the compiler for this program (once per process; later calls return the first one).
    /// `hle_symbols` maps the runtime-implemented SDK functions (`HleEntry::name`) to their addresses.
    pub fn install(
        dol: Dol,
        analysis: &Analysis,
        hle: &[HleEntry],
        hle_symbols: &HleSymbols,
        trace_calls: bool,
    ) -> &'static Jit {
        JIT.get_or_init(|| Jit::new(dol, analysis, hle, hle_symbols, trace_calls))
    }

    fn new(
        dol: Dol,
        analysis: &Analysis,
        hle: &[HleEntry],
        hle_symbols: &HleSymbols,
        trace_calls: bool,
    ) -> Jit {
        let functions = analysis.functions.clone();
        let index: HashMap<u32, usize> = functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.start, i))
            .collect();
        let tables = analysis
            .jump_tables
            .iter()
            .map(|t| (t.branch, t.clone()))
            .collect();
        let hle_map: HashMap<u32, HleEntry> = hle.iter().map(|h| (h.addr, h.clone())).collect();
        let save_targets = hle.iter().filter_map(|h| h.resumes_at).collect();
        let table = (0..functions.len())
            .map(|_| AtomicPtr::new(std::ptr::null_mut()))
            .collect();
        let counts = (0..functions.len()).map(|_| AtomicU32::new(0)).collect();
        Jit {
            dol,
            functions,
            index,
            tables,
            hle: hle_map,
            save_targets,
            table,
            trace_calls,
            trace_jit: std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "jit")),
            resumes: Mutex::new(HashMap::new()),
            state: Mutex::new(new_state(hle_symbols, false)),
            counts,
            hle_symbols: hle_symbols.clone(),
            hot: Mutex::new(None),
            promote_tx: OnceLock::new(),
        }
    }

    /// Two tiers (ticket #102). Compiling a function with the optimising settings costs about 2 ms, and the
    /// background workers compile all 9400 of them: more than half of the CPU of the first minute. With
    /// tiers every function is first compiled cheaply (no optimisation passes, the fast register allocator:
    /// about 0.7 ms, code three times slower), counting its calls and loop iterations; the one that reaches
    /// `translate::HOT_HITS` is recompiled with the optimising settings on the `jit-hot` thread and the code
    /// pointer in the table is replaced (calls already running finish in the old code). Call it right
    /// after `install`, before anything is compiled.
    pub fn enable_tiering(&'static self) {
        let (tx, rx) = mpsc::channel();
        if self.promote_tx.set(Mutex::new(tx)).is_err() {
            return;
        }
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = new_state(&self.hle_symbols, true);
        let spawned = std::thread::Builder::new()
            .name("jit-hot".into())
            .spawn(move || {
                for i in rx {
                    // a function that cannot be compiled stays in its cold code
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.promote_index(i)
                    }));
                }
            });
        if let Err(e) = spawned {
            eprintln!("jit: cannot start the optimising thread: {e}");
        }
    }

    fn tiered(&self) -> bool {
        self.promote_tx.get().is_some()
    }

    /// Cold code reports that function `i` is hot.
    fn request_promotion(&self, i: usize) {
        if let Some(tx) = self.promote_tx.get() {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(i);
        }
    }

    /// Recompile function `i` with the optimising settings and publish it in place of the cold code.
    fn promote_index(&self, i: usize) {
        let mut hot = self.hot.lock().unwrap_or_else(|e| e.into_inner());
        let st = hot.get_or_insert_with(|| new_state(&self.hle_symbols, false));
        let started = std::time::Instant::now();
        let p = translate::compile(self, st, i, false);
        self.table[i].store(p, Ordering::Release);
        if self.trace_jit {
            eprintln!(
                "jit: {:08x} is hot, recompiled in {:.2} ms",
                self.functions[i].start,
                started.elapsed().as_secs_f64() * 1e3
            );
        }
    }

    /// Recompile the function at `target` with the optimising settings now (what the hot thread does).
    pub fn promote(&self, target: u32) -> bool {
        match self.index.get(&target) {
            Some(&i) => {
                self.promote_index(i);
                true
            }
            None => false,
        }
    }

    /// How many functions the program has and how many are compiled so far, for bug reports.
    pub fn summary(&self) -> String {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        format!(
            "{} functions analysed, {} compiled on first call so far ({:.0} ms; the background workers have their own count)",
            self.functions.len(),
            st.compiled,
            st.compile_ms
        )
    }

    /// The compiler of this process, once `install` has run.
    pub fn global() -> Option<&'static Jit> {
        JIT.get()
    }

    /// The host function for guest address `target`, compiled now if need be.
    pub fn entry(&self, target: u32) -> Option<HostFn> {
        let i = *self.index.get(&target)?;
        // SAFETY: the pointer is either a finished function of the right signature or null (compile below).
        Some(unsafe { std::mem::transmute::<*mut u8, HostFn>(self.resolve(i)) })
    }

    /// A variant of the function containing guest address `addr` that continues there instead of at its
    /// start: `addr` is the instruction after one of its calls or a loop head, the context holds the
    /// registers, and the caller puts `addr` in `spr[1021]` first (`Context::spr`). This is how a thread
    /// is rebuilt from its guest stack when a save state is loaded (docs/adr/0035). Compiled when first
    /// asked for, not in the table: normal calls never reach it.
    pub fn resume_entry(&self, addr: u32) -> Option<HostFn> {
        let i = self.functions.partition_point(|f| f.start <= addr).checked_sub(1)?;
        let f = &self.functions[i];
        if addr >= f.end || self.hle.contains_key(&f.start) {
            return None;
        }
        if let Some(&p) = self.resumes.lock().unwrap_or_else(|e| e.into_inner()).get(&i) {
            // SAFETY: a finished function of the right signature.
            return Some(unsafe { std::mem::transmute::<usize, HostFn>(p) });
        }
        // the optimising tier: a resumed thread may run the rest of a long loop in this code
        let p = {
            let mut hot = self.hot.lock().unwrap_or_else(|e| e.into_inner());
            let st = hot.get_or_insert_with(|| new_state(&self.hle_symbols, false));
            translate::compile(self, st, i, true) as usize
        };
        self.resumes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(i, p);
        // SAFETY: as above.
        Some(unsafe { std::mem::transmute::<usize, HostFn>(p) })
    }

    /// Compile function `i` unless already done; the code address.
    fn resolve(&self, i: usize) -> *mut u8 {
        let p = self.table[i].load(Ordering::Acquire);
        if !p.is_null() {
            return p;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // slot 15: compiles on the calling (guest) thread, as opposed to the background workers' slots
        fepor_core::applog::set_compiling(15, self.functions[i].start);
        let p = self.compile_with(&mut st, i);
        fepor_core::applog::set_compiling(15, 0);
        p
    }

    /// Compile function `i` with compiler `st` unless already done. Two threads may compile the same
    /// function; the first to publish wins and the other's code is simply never used.
    fn compile_with(&self, st: &mut State, i: usize) -> *mut u8 {
        let p = self.table[i].load(Ordering::Acquire);
        if !p.is_null() {
            return p;
        }
        let started = std::time::Instant::now();
        let p = translate::compile(self, st, i, false);
        let p = match self.table[i].compare_exchange(
            std::ptr::null_mut(),
            p,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => p,
            Err(winner) => winner,
        };
        if self.trace_jit {
            let ms = started.elapsed().as_secs_f64() * 1e3;
            st.compiled += 1;
            st.compile_ms += ms;
            if st.compiled % 100 == 0 {
                eprintln!(
                    "jit: {} functions compiled in {:.0} ms ({:.2} ms each); last {:08x}, {} instructions, {ms:.2} ms",
                    st.compiled,
                    st.compile_ms,
                    st.compile_ms / st.compiled as f64,
                    self.functions[i].start,
                    (self.functions[i].end - self.functions[i].start) / 4
                );
            }
        }
        p
    }

    /// Compile every function on `workers` background threads, so that the game thread finds its code
    /// ready instead of stalling a few milliseconds on each first call (a frame is 16 ms). Each thread has
    /// its own compiler (modules are not shared); calls between functions go through the table. With
    /// `enable_tiering` the code is the cold tier's.
    pub fn precompile(&'static self, workers: usize) {
        let next = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cold = self.tiered();
        fepor_core::applog::stage(format!(
            "jit: compiling {} functions in the background on {workers} threads ({} tier)",
            self.functions.len(),
            if cold { "cold" } else { "optimising" }
        ));
        for w in 0..workers {
            let next = next.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("jit-{w}"))
                .spawn(move || {
                    let mut st = new_state(&self.hle_symbols, cold);
                    let (mut done, mut failed) = (0u32, 0u32);
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= self.functions.len() {
                            break;
                        }
                        if self.table[i].load(Ordering::Acquire).is_null() {
                            fepor_core::applog::set_compiling(w, self.functions[i].start);
                            // a function that cannot be compiled is left for the game thread to report
                            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                self.compile_with(&mut st, i)
                            }));
                            fepor_core::applog::set_compiling(w, 0);
                            if ok.is_err() {
                                failed += 1;
                                eprintln!(
                                    "jit: function {:08x} (index {i}) could not be compiled on thread {w}",
                                    self.functions[i].start
                                );
                            } else {
                                done += 1;
                            }
                        }
                    }
                    fepor_core::applog::stage(format!(
                        "jit: thread {w} finished, {done} functions compiled, {failed} failed"
                    ));
                });
            if let Err(e) = spawned {
                eprintln!("jit: cannot start a compiler thread: {e}");
            }
        }
    }

    /// How many functions have code so far and how many the program has (for the progress line).
    pub fn progress(&self) -> (usize, usize) {
        let ready = self
            .table
            .iter()
            .filter(|p| !p.load(Ordering::Relaxed).is_null())
            .count();
        (ready, self.functions.len())
    }
}

/// A compiler: Cranelift module for the host, with the runtime's symbols. `cold` is the cheap tier.
fn new_state(hle_symbols: &HleSymbols, cold: bool) -> State {
    let mut flags = settings::builder();
    // the cold tier skips the optimisation passes and uses the fast register allocator: half the compile
    // time or less, code about three times slower (measured on the title scene, ticket #102)
    flags
        .set("opt_level", if cold { "none" } else { "speed" })
        .expect("opt_level");
    if cold {
        flags
            .set("regalloc_algorithm", "single_pass")
            .expect("regalloc_algorithm");
    }
    // Windows commits a thread stack one guard page at a time: a frame larger than a page that is touched
    // past the guard page is an access violation (0xC0000005), not a stack growth. The cold tier spills
    // every value and has such frames. Cranelift's probes are off by default; the outline strategy needs
    // a `__cranelift_probestack` symbol the process does not have, so probe inline.
    flags
        .set("enable_probestack", "true")
        .expect("enable_probestack");
    flags
        .set("probestack_strategy", "inline")
        .expect("probestack_strategy");
    // the translator emits valid IR: the verifier would only cost compile time
    flags
        .set("enable_verifier", "false")
        .expect("enable_verifier");
    // JIT code and runtime are one image: no PLT/GOT indirection needed
    flags.set("is_pic", "false").expect("is_pic");
    let isa = cranelift_native::builder()
        .expect("host ISA")
        .finish(settings::Flags::new(flags))
        .expect("ISA");
    let mut jb = JITBuilder::with_isa(isa, default_libcall_names());
    translate::register_symbols(&mut jb, hle_symbols);
    let module = JITModule::new(jb);
    State {
        clif: module.make_context(),
        module,
        fbc: FunctionBuilderContext::new(),
        imports: HashMap::new(),
        counter: 0,
        compiled: 0,
        compile_ms: 0.0,
        cold,
    }
}
