//! The game's own log (ticket #47, ADR 0047): stderr is mirrored into `<data>/logs/fepor-game.log`, the
//! previous run's log is kept as `fepor-game.prev.log`, and a log that grows past [`CAP`] starts over (so
//! the end, where a crash is, is what stays). A bug report always has a log, whoever started the game.
//!
//! `fepor-recomp run` keeps the log itself (and tells the game with `FEPOR_LOGGED=1`). The mirror needs
//! `dup2`, so it exists on Unix only; elsewhere the game writes no file of its own.

use std::path::Path;

/// A log is cut when it reaches this size (bytes).
pub const CAP: u64 = 16 << 20;

pub const LOG_NAME: &str = "fepor-game.log";
pub const PREV_NAME: &str = "fepor-game.prev.log";

/// Mirror stderr into the log file in `data/logs`. Does nothing when the launcher keeps the log
/// (`FEPOR_LOGGED`), when it is already installed, or off Unix.
pub fn install(data: &Path) {
    if std::env::var_os("FEPOR_LOGGED").is_some() {
        return;
    }
    #[cfg(unix)]
    unix::install(data);
    #[cfg(not(unix))]
    let _ = data;
}

/// Name a native crash in the log (Windows only: a Unix crash is a signal the launcher reports). A game
/// killed by an access violation or a stack overflow otherwise ends without a line: the log of a player on a
/// Radeon 890M (Legion Go 2, 0.3.0) stopped after the `video:` line. Call once, early; the handler only prints.
pub fn install_crash_report() {
    #[cfg(windows)]
    windows::install();
}

static START: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);

/// Seconds since the process's first log line (the first call).
pub fn uptime() -> f64 {
    START.elapsed().as_secs_f64()
}

/// One line of the start-up timeline: `boot: +1.234s <what just happened>`. The log of a crash then shows
/// the last step reached and how long the process had run. Used for steps, not for per-frame events.
pub fn stage(what: impl std::fmt::Display) {
    eprintln!("boot: +{:.3}s {what}", uptime());
}

/// Guest address of the function each background compiler thread is compiling (0: idle), so that a native
/// crash names the code being translated. Slot = thread number, the last slot serves any further thread.
pub static COMPILING: [std::sync::atomic::AtomicU32; 16] = [const { std::sync::atomic::AtomicU32::new(0) }; 16];

pub fn set_compiling(thread: usize, guest_addr: u32) {
    COMPILING[thread.min(COMPILING.len() - 1)].store(guest_addr, std::sync::atomic::Ordering::Relaxed);
}

/// `jit-0=80123456 jit-2=8001a000` for the threads that are compiling, or `none`.
pub fn compiling_report() -> String {
    let busy: Vec<String> = COMPILING
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            let v = a.load(std::sync::atomic::Ordering::Relaxed);
            (v != 0).then(|| format!("jit-{i}={v:08x}"))
        })
        .collect();
    if busy.is_empty() { "none".into() } else { busy.join(" ") }
}

#[cfg(windows)]
mod windows {
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{HMODULE, MAX_PATH};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };

    /// Reports are limited: a driver may raise and handle the same fault many times.
    static REPORTED: AtomicU32 = AtomicU32::new(0);

    /// Exceptions that end a process when nothing handles them.
    fn name(code: u32) -> Option<&'static str> {
        Some(match code {
            0xC000_0005 => "access violation",
            0xC000_001D => "illegal instruction",
            0xC000_0094 => "integer divide by zero",
            0xC000_00FD => "stack overflow",
            0xC000_0374 => "heap corruption",
            0xC000_0409 => "fast fail (abort)",
            0xC000_0096 => "privileged instruction",
            0xC000_008C => "array bounds exceeded",
            _ => return None,
        })
    }

    pub fn install() {
        // SAFETY: the handler is a plain function that lives for the whole process.
        unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    }

    /// The module holding `addr` and the offset in it.
    fn module_of(addr: usize) -> String {
        let mut module: HMODULE = std::ptr::null_mut();
        // SAFETY: FROM_ADDRESS takes the address itself as the "name"; nothing is retained.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                addr as *const u16,
                &mut module,
            )
        };
        if ok == 0 {
            return "no module (generated code?)".into();
        }
        let mut path = [0u16; MAX_PATH as usize];
        // SAFETY: the buffer holds MAX_PATH wide characters, which is the size passed.
        let n = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
        format!("{}+{:#x}", String::from_utf16_lossy(&path[..n.min(path.len())]), addr - module as usize)
    }

    unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
        const CONTINUE_SEARCH: i32 = 0;
        // SAFETY: Windows passes valid pointers for the duration of the call.
        let record = unsafe { &*(*info).ExceptionRecord };
        let code = record.ExceptionCode as u32;
        if let Some(what) = name(code) {
            if REPORTED.fetch_add(1, Ordering::Relaxed) < 8 {
                let addr = record.ExceptionAddress as usize;
                let thread = std::thread::current();
                let mut line = format!(
                    "fepor: exception {code:#010X} ({what}) at {addr:#x} in {}, thread {:?}",
                    module_of(addr),
                    thread.name().unwrap_or("unnamed")
                );
                if code == 0xC000_0005 && record.NumberParameters >= 2 {
                    let kind = ["read", "write", "execute"].get(record.ExceptionInformation[0]).copied().unwrap_or("access");
                    line += &format!(", {kind} of {:#x}", record.ExceptionInformation[1]);
                }
                line += &format!("; compiling: {}", super::compiling_report());
                eprintln!("{line} (first chance: a driver may still handle it)");
            }
        }
        CONTINUE_SEARCH
    }
}

static EXIT_HOOKS: std::sync::Mutex<Vec<Box<dyn Fn() + Send>>> = std::sync::Mutex::new(Vec::new());

/// Run `hook` just before the process ends through [`exit`] (the gamepad's rumble stops there, ticket #85).
/// A hook must be quick and must not call [`exit`].
pub fn on_exit(hook: impl Fn() + Send + 'static) {
    EXIT_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Box::new(hook));
}

/// End the process after the exit hooks ran and the mirror copied what was written so far: `process::exit`
/// would otherwise drop the last lines (the crash report) still in the pipe.
pub fn exit(code: i32) -> ! {
    // a second exit while the hooks run (a crash in one) goes straight on
    if let Ok(hooks) = EXIT_HOOKS.try_lock() {
        for hook in hooks.iter() {
            hook();
        }
    }
    #[cfg(unix)]
    unix::drain();
    std::process::exit(code)
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::time::{Duration, Instant};

    use super::{CAP, LOG_NAME, PREV_NAME};

    static READ_FD: AtomicI32 = AtomicI32::new(-1);
    static BUSY: AtomicBool = AtomicBool::new(false);

    pub fn install(data: &Path) {
        if READ_FD.load(Ordering::Relaxed) >= 0 {
            return;
        }
        let dir = data.join("logs");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let (log, prev) = (dir.join(LOG_NAME), dir.join(PREV_NAME));
        let _ = std::fs::rename(&log, &prev);
        let Ok(file) = File::create(&log) else { return };
        let Ok((mut rx, tx)) = std::io::pipe() else { return };
        // SAFETY: plain fd calls; the saved descriptor is owned by the `File` made from it, fd 2 is
        // replaced by the pipe's write end and the temporary write end is closed with `tx`.
        let console = unsafe {
            let saved = libc::dup(2);
            if saved < 0 || libc::dup2(tx.as_raw_fd(), 2) < 0 {
                return;
            }
            File::from_raw_fd(saved)
        };
        drop(tx);
        READ_FD.store(rx.as_raw_fd(), Ordering::Relaxed);
        let _ = std::thread::Builder::new()
            .name("log".into())
            .spawn(move || copy(&mut rx, console, file, &log));
    }

    fn copy(rx: &mut std::io::PipeReader, mut console: File, mut file: File, path: &Path) {
        let (mut buf, mut size) = (vec![0u8; 16 << 10], 0u64);
        loop {
            BUSY.store(false, Ordering::Release);
            let n = match rx.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            BUSY.store(true, Ordering::Release);
            let _ = console.write_all(&buf[..n]);
            if size + n as u64 > CAP {
                if let Ok(f) = File::create(path) {
                    file = f;
                    let _ = file.write_all(b"[log cut here: it reached its size limit]\n");
                    size = 0;
                }
            }
            if file.write_all(&buf[..n]).is_ok() {
                size += n as u64;
            }
        }
    }

    /// Wait (at most a second) until everything written to stderr has been copied.
    pub fn drain() {
        let fd = READ_FD.load(Ordering::Relaxed);
        if fd < 0 {
            return;
        }
        let (end, mut quiet) = (Instant::now() + Duration::from_secs(1), 0);
        while Instant::now() < end {
            let mut pending: libc::c_int = 0;
            // SAFETY: FIONREAD writes one int; `fd` is the pipe's read end, open for the process's life.
            let ok = unsafe { libc::ioctl(fd, libc::FIONREAD as _, &mut pending) } == 0;
            quiet = if pending == 0 && !BUSY.load(Ordering::Acquire) { quiet + 1 } else { 0 };
            // twice in a row: the copier may be between `read` returning and marking itself busy
            if !ok || quiet >= 2 {
                return;
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }
}
