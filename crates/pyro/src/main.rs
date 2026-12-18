//! `pyro` executable.
//!
//! Commands: `version`, `eval` (JavaScript in an about:blank page until it
//! settles), `serve` (CDP server, pyro-cdp) and `fetch` (load a URL over the
//! network, run its scripts, dump the resulting DOM).

use pyro_browser::{Browser, BrowserThread, PageEvent, PageId, PageObserver};
use pyro_js::{ConsoleLevel, EngineHooks, JsException, JsType, Realm, Value};
use pyro_runtime::RunOutcome;
use std::cell::Cell;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The process's Rust heap. macOS's allocator keeps the pages of freed
/// blocks resident and charged to the process (`malloc_zone_pressure_relief`
/// releases none of them): after a closed SPA the system heap held 28 MB
/// for 3 MB of live blocks. mimalloc returns them (when a later allocation
/// finds the purge delay over, at once on [`pyro_js::Engine::settle`]; how,
/// on macOS: `allocator_region`).
#[cfg(not(all(feature = "heap-profile", unix)))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(all(feature = "heap-profile", unix))]
mod heap_profile;
mod mux_mp4;
mod panic_info;

/// The same heap, sampled (`heap_profile`).
#[cfg(all(feature = "heap-profile", unix))]
#[global_allocator]
static GLOBAL: heap_profile::Profiled = heap_profile::Profiled(mimalloc::MiMalloc);

unsafe extern "C" {
    /// Frees the calling thread's empty pages (and the blocks other threads
    /// freed into them) and returns the free ones to the system.
    fn mi_collect(force: bool);
}

/// Where mimalloc keeps the Rust heap on macOS, and how its freed pages go
/// back to the system.
///
/// mimalloc purges a free range with `madvise(MADV_FREE_REUSABLE)`. That
/// takes the pages off the process's footprint, but they stay resident
/// until the system wants them: `ps` and Activity Monitor's "Real Memory"
/// went on counting them. Measured after a Playwright run of five SPA page
/// loads on one connection: the heap had 153 MB resident for 59 MB in use
/// (`serve --fork`, the connection's process), 177 MB for 35 MB without
/// `--fork`. So the heap lives in one reserved range handed to mimalloc as
/// an arena (`mi_manage_memory`) whose decommit maps fresh pages over the
/// range: the old ones leave the resident set at once, as JavaScriptCore's
/// do (`JSSetDecommitReplacesPages`). A heap that outgrows the range gets
/// mimalloc's own arenas after it, purged the stock way.
/// `PYRO_HEAP_ARENA=0` keeps mimalloc's own arenas only.
#[cfg(target_os = "macos")]
mod allocator_region {
    use std::ffi::{c_int, c_long, c_void};

    /// mimalloc's `mi_option_os_tag`.
    const MI_OPTION_OS_TAG: c_int = 18;
    /// The VM tag of the heap's regions. mimalloc's default (100) is
    /// `VM_MEMORY_IOACCELERATOR`, so vmmap and footprint showed the Rust
    /// heap as the GPU driver's "IOAccelerator";
    /// `VM_MEMORY_APPLICATION_SPECIFIC_1` shows as "App-Specific Tag 1".
    const VM_MEMORY_APPLICATION_SPECIFIC_1: c_int = 240;
    /// Address space reserved for the heap; pages are used as touched.
    /// mimalloc's bookkeeping for the range is touched in full, though:
    /// 8 GiB cost each process of `serve --fork` 1 MB (idle server 9.5 MB
    /// resident against 8.4 MB), so the range covers what a connection's
    /// pages were measured to need several times over and no more.
    const RESERVE: usize = 2 << 30;

    type CommitFn = unsafe extern "C" fn(bool, *mut c_void, usize, *mut bool, *mut c_void) -> bool;

    unsafe extern "C" {
        fn mi_option_set(option: c_int, value: c_long);
        fn mi_manage_memory(
            start: *mut c_void,
            size: usize,
            is_committed: bool,
            is_pinned: bool,
            is_zero: bool,
            numa_node: c_int,
            exclusive: bool,
            commit_fun: Option<CommitFn>,
            commit_fun_arg: *mut c_void,
            arena_id: *mut *mut c_void,
        ) -> bool;
        fn getenv(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
    }

    /// Anonymous memory carrying the heap's tag (Darwin reads the tag from
    /// the descriptor argument, `VM_MAKE_TAG`).
    unsafe fn map(at: *mut c_void, size: usize, fixed: c_int) -> *mut c_void {
        unsafe {
            libc::mmap(
                at,
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON | fixed,
                VM_MEMORY_APPLICATION_SPECIFIC_1 << 24,
                0,
            )
        }
    }

    /// mimalloc's commit callback for the arena. Every page of the range
    /// is always usable, so a commit has nothing to do; a decommit swaps
    /// the range for untouched pages.
    unsafe extern "C" fn commit(
        commit: bool,
        start: *mut c_void,
        size: usize,
        is_zero: *mut bool,
        _arg: *mut c_void,
    ) -> bool {
        if commit {
            if !is_zero.is_null() {
                // SAFETY: mimalloc passes null or a valid flag.
                unsafe { *is_zero = false };
            }
            return true;
        }
        // SAFETY: the range lies inside the arena's mapping and mimalloc
        // holds no block in it.
        unsafe { map(start, size, libc::MAP_FIXED) == start }
    }

    extern "C" fn set_up_heap(argc: c_int, argv: *const *const std::ffi::c_char) {
        // SAFETY: mimalloc's public API and libc; nothing else runs yet.
        unsafe {
            mi_option_set(MI_OPTION_OS_TAG, c_long::from(VM_MEMORY_APPLICATION_SPECIFIC_1));
            let off = getenv(c"PYRO_HEAP_ARENA".as_ptr());
            if !off.is_null() && *off == b'0' as std::ffi::c_char {
                return;
            }
            // Only reserve the 2 GiB custom purge arena for long-lived server
            // processes (`serve`, `__daemon`) or when explicitly forced with
            // `PYRO_HEAP_ARENA=1`: short-lived CLI commands (`run-js`, `fetch`,
            // `pyro <agent-cmd>`) exit before purging matters and would
            // otherwise touch ~256 KiB of mimalloc arena bitmaps on every call.
            let forced = !off.is_null() && *off == b'1' as std::ffi::c_char;
            if !forced && !needs_purge_arena(argc, argv) {
                return;
            }
            let start = map(std::ptr::null_mut(), RESERVE, 0);
            if start == libc::MAP_FAILED {
                return;
            }
            if !mi_manage_memory(
                start,
                RESERVE,
                false,
                false,
                true,
                -1,
                false,
                Some(commit),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) {
                libc::munmap(start, RESERVE);
            }
        }
    }

    unsafe fn needs_purge_arena(argc: c_int, argv: *const *const std::ffi::c_char) -> bool {
        if argc < 2 || argv.is_null() {
            return false;
        }
        // SAFETY: macOS dyld passes `(argc, argv)` to `__mod_init_func`
        // initializers; `argv[1]` is a NUL-terminated C string when `argc >= 2`.
        let arg1 = unsafe { *argv.add(1) };
        if arg1.is_null() {
            return false;
        }
        let bytes = unsafe { std::ffi::CStr::from_ptr(arg1) }.to_bytes();
        bytes == b"serve" || bytes == b"__daemon"
    }

    /// Runs before `main`, so before the first Rust allocation: mimalloc
    /// makes its first arena at the first allocation and would serve the
    /// heap from that one.
    #[used]
    #[link_section = "__DATA,__mod_init_func"]
    static HEAP_BEFORE_MAIN: extern "C" fn(c_int, *const *const std::ffi::c_char) = set_up_heap;
}

/// Returns mimalloc's free pages to the system now: the browser thread's on
/// [`pyro_js::Engine::settle`], an I/O thread's or the render thread's once it
/// is idle (each owns the pages of what it allocated: response buffers,
/// render documents and images, which the browser thread frees).
fn release_allocator() {
    // SAFETY: mimalloc's public API, callable from any thread at any time.
    unsafe { mi_collect(true) }
}

/// mimalloc's cheap collection: the calling thread's delayed frees and
/// empty pages, without purging what it retains
/// ([`pyro_js::Engine::release_closed`] when the full release waits for idle).
fn trim_allocator() {
    // SAFETY: mimalloc's public API, callable from any thread at any time.
    unsafe { mi_collect(false) }
}

const USAGE: &str = "\
usage: pyro <command> [options]

commands:
  version                      print version and engine capabilities
  run-js [--timeout-ms N] [--proxy URL] [--proxy-bypass LIST] (-e CODE | FILE | -)
                               run JavaScript in an about:blank page until no
                               task, timer or request is left
  serve [--host H] [--port P]  CDP server (see `serve --help`)
  fetch [--dump html|none] [--wait-ms N] [--timeout-ms N] [--bytecode-cache DIR] [--proxy URL] [--proxy-bypass LIST] URL
                               load a page (scripts run), dump the DOM after `load`.
                               --wait-ms N: after `load`, run until the page is
                               quiet (no task, timer or request in flight) or
                               N ms pass, then dump.
                               --bytecode-cache (env PYRO_BYTECODE_CACHE):
                               as for serve, see `serve --help`
";

/// PGO training builds (`scripts/pgo/generate.sh`, `--cfg pyro_pgo_training`) exit
/// normally on SIGTERM/SIGINT so the LLVM profile runtime's atexit hook writes the
/// `.profraw`; the default disposition would kill the process without it. `serve`
/// has no shutdown command, so this is how the training harness stops it.
/// Not compiled into other builds.
#[cfg(all(pyro_pgo_training, unix))]
fn exit_on_termination_signals() {
    extern "C" fn exit_now(_signal: libc::c_int) {
        std::process::exit(0);
    }
    // SAFETY: installs a plain C handler before any thread exists; `exit`
    // is not async-signal-safe, which a training run accepts.
    let handler = exit_now as *const () as libc::sighandler_t;
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
}

/// A soft limit of 256 open files (macOS) is shared by every context's sockets, files and QUIC endpoints: raise it to
/// what the system allows, up to 10,240 (macOS refuses a soft limit above that even when the hard limit is unlimited).
#[cfg(unix)]
fn raise_fd_limit() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: plain getrlimit/setrlimit calls on a local struct, before any thread exists.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let want = limit.rlim_max.min(10_240);
        if limit.rlim_cur >= want {
            return;
        }
        limit.rlim_cur = want;
        let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
    }
}

fn init_browser_process() {
    #[cfg(unix)]
    raise_fd_limit();
    #[cfg(all(pyro_pgo_training, unix))]
    exit_on_termination_signals();
    #[cfg(all(feature = "heap-profile", unix))]
    heap_profile::init();
    pyro_js::set_allocator_release(release_allocator);
    pyro_js::set_allocator_trim(trim_allocator);
    pyro_net::set_idle_release(release_allocator);
    #[cfg(feature = "render")]
    pyro_render::worker::set_idle_release(release_allocator);
    pyro_js::configure_process();
}

fn main() -> ExitCode {
    panic_info::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The agent-browser commands (`pyro open`, `click`, `snapshot`, ...) only
    // talk to their session's daemon over its socket and never start
    // JavaScriptCore: they skip browser process setup, including JSC's
    // configuration which on a system JavaScriptCore looks up the SPI table's
    // ~75 symbols in every loaded image. The daemon (`__daemon`) and the
    // commands below set it up (still before any thread exists).
    if args.first().map(String::as_str) == Some("__daemon") {
        init_browser_process();
        return pyro_agent::try_run(&args).unwrap_or(ExitCode::FAILURE);
    }
    if let Some(code) = pyro_agent::try_run(&args) {
        return code;
    }
    let (cmd_idx, json) = skip_leading_global_flags(&args);
    let rest = args.get(cmd_idx..).unwrap_or(&[]);
    match rest.first().map(String::as_str) {
        Some("version") | Some("--version") | Some("-V") => {
            init_browser_process();
            version(json || rest.iter().any(|a| a == "--json"))
        }
        Some("run-js") => {
            init_browser_process();
            eval(&rest[1..])
        }
        Some("serve") => {
            init_browser_process();
            pyro_cdp::serve_main(&rest[1..])
        }
        Some("fetch") => {
            init_browser_process();
            fetch(&rest[1..])
        }
        Some("mux-mp4") => mux_mp4::mux_mp4_main(&rest[1..]),
        Some("audio-duration") => mux_mp4::audio_duration_main(&rest[1..]),
        Some("help") | Some("--help") | Some("-h") | None => {
            let help = format!("{USAGE}\n{}", pyro_agent::AGENT_COMMANDS_HELP);
            write_bytes(Stream::Stdout, help.as_bytes());
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("pyro: unknown command '{other}'\nRun 'pyro --help' for usage.");
            ExitCode::from(2)
        }
    }
}

fn skip_leading_global_flags(args: &[String]) -> (usize, bool) {
    let mut i = 0;
    let mut json = false;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--fence" | "--isolated" | "--fork" => {
                i += 1;
            }
            "-s"
            | "--session"
            | "--ws"
            | "--viewport"
            | "--device-scale-factor"
            | "--dpr"
            | "--user-agent"
            | "--proxy"
            | "--proxy-bypass"
            | "--profile"
            | "--profile-dir"
            | "--allowed-origins"
            | "--blocked-origins"
            | "--output-dir"
            | "--file-roots"
            | "--caps"
            | "--idle-timeout"
            | "--timeout"
            | "--timeout-action"
            | "--timeout-navigation" => {
                if i + 1 < args.len() {
                    i += 2;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    (i, json)
}

fn version(json: bool) -> ExitCode {
    let ver = env!("CARGO_PKG_VERSION");
    let caps = pyro_js::Capabilities::detect();
    if json {
        let caps_str = format!("{caps:?}").replace('\\', "\\\\").replace('"', "\\\"");
        let payload = format!(
            "{{\"version\":\"{ver}\",\"engine\":\"JavaScriptCore\",\"capabilities\":\"{caps_str}\"}}"
        );
        write_line(Stream::Stdout, payload);
    } else {
        write_line(Stream::Stdout, format_args!("pyro {ver}"));
        write_line(
            Stream::Stdout,
            format_args!("engine: JavaScriptCore; capabilities: {caps:?}"),
        );
    }
    ExitCode::SUCCESS
}

/// Buffer threshold for piped (non-TTY) console output before flushing to the OS.
const CONSOLE_FLUSH_THRESHOLD: usize = 32 * 1024;

#[cfg(unix)]
fn stream_is_tty(stream: Stream) -> bool {
    let fd = match stream {
        Stream::Stdout => libc::STDOUT_FILENO,
        Stream::Stderr => libc::STDERR_FILENO,
    };
    // SAFETY: `isatty` is a plain fd query with no preconditions.
    unsafe { libc::isatty(fd) != 0 }
}

#[cfg(not(unix))]
fn stream_is_tty(_stream: Stream) -> bool {
    true
}

struct CliHooks {
    failed: Cell<bool>,
    stdout_tty: bool,
    stderr_tty: bool,
    stdout_buf: std::cell::RefCell<String>,
    stderr_buf: std::cell::RefCell<String>,
}

impl CliHooks {
    fn new() -> Self {
        Self {
            failed: Cell::new(false),
            stdout_tty: stream_is_tty(Stream::Stdout),
            stderr_tty: stream_is_tty(Stream::Stderr),
            stdout_buf: std::cell::RefCell::new(String::new()),
            stderr_buf: std::cell::RefCell::new(String::new()),
        }
    }

    fn flush_stream(&self, stream: Stream) {
        let mut buf = match stream {
            Stream::Stdout => self.stdout_buf.borrow_mut(),
            Stream::Stderr => self.stderr_buf.borrow_mut(),
        };
        if !buf.is_empty() {
            write_bytes(stream, buf.as_bytes());
            buf.clear();
        }
    }

    fn flush_all(&self) {
        self.flush_stream(Stream::Stdout);
        self.flush_stream(Stream::Stderr);
    }
}

/// Appends `console` arguments as the line they print: strings as they are,
/// objects (not functions) as JSON, the rest as `String(value)`. The common
/// types are written straight into `out`: a string's characters without a
/// `String` of their own, `undefined`, `null`, booleans and integral numbers
/// without a conversion through JavaScriptCore.
fn render_append(args: &[Value<'_>], out: &mut String) {
    use std::fmt::Write;
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        match a.ty() {
            JsType::String => {
                let _ = a.with_known_str(|s| {
                    out.push_str(s);
                    Ok(())
                });
            }
            JsType::Undefined => out.push_str("undefined"),
            JsType::Null => out.push_str("null"),
            JsType::Boolean => out.push_str(if a.to_bool() { "true" } else { "false" }),
            JsType::Number => match a.to_number() {
                // `String(n)` of an integer below 2^53 is its decimal digits
                // (-0 prints as 0); other numbers take the engine's format.
                Ok(n) if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 => {
                    let _ = write!(out, "{}", n as i64);
                }
                _ => {
                    if let Ok(s) = a.to_string() {
                        out.push_str(&s);
                    }
                }
            },
            JsType::Object if !a.is_function() => {
                if let Ok(Some(s)) = a.to_json(0) {
                    out.push_str(&s);
                } else if let Ok(s) = a.to_string() {
                    out.push_str(&s);
                }
            }
            _ => {
                if let Ok(s) = a.to_string() {
                    out.push_str(&s);
                }
            }
        }
    }
}

impl EngineHooks for CliHooks {
    fn console_api(&self, _realm: &Realm, level: ConsoleLevel, args: &[Value<'_>]) {
        let (stream, is_tty, cell) = match level {
            ConsoleLevel::Error | ConsoleLevel::Warning | ConsoleLevel::Assert => {
                (Stream::Stderr, self.stderr_tty, &self.stderr_buf)
            }
            _ => (Stream::Stdout, self.stdout_tty, &self.stdout_buf),
        };
        let mut buf = cell.borrow_mut();
        render_append(args, &mut buf);
        buf.push('\n');
        if is_tty || buf.len() >= CONSOLE_FLUSH_THRESHOLD {
            write_bytes(stream, buf.as_bytes());
            buf.clear();
        }
    }
    fn exception_thrown(&self, _realm: &Realm, e: &JsException) {
        self.failed.set(true);
        self.flush_all();
        write_line(Stream::Stderr, format_args!("Uncaught {}", e.text()));
        if let Some(stack) = &e.stack {
            write_line(Stream::Stderr, stack);
        }
    }
    fn unhandled_rejection(&self, _realm: &Realm, e: &JsException) {
        self.failed.set(true);
        self.flush_all();
        write_line(Stream::Stderr, format_args!("Unhandled promise rejection: {}", e.text()));
    }
}

#[derive(Clone, Copy)]
enum Stream {
    Stdout,
    Stderr,
}

/// Writes `line` and a newline to `stream`. When the reader has gone away
/// (EPIPE: `pyro fetch URL | head -1`), the process ends at once, quietly
/// and with status 0, as SIGPIPE ends a Unix tool: nothing the command would
/// still print can be read. Rust ignores SIGPIPE, so the write fails
/// instead, and `println!` panicked on that, once per `console.log` of a
/// script that went on printing. Another write error ends the process with
/// status 1 after saying so on stderr. Either way nothing else runs, not
/// even the script on the stack.
fn write_bytes(stream: Stream, bytes: &[u8]) {
    use std::io::Write;
    let written = match stream {
        Stream::Stdout => std::io::stdout().lock().write_all(bytes),
        Stream::Stderr => std::io::stderr().lock().write_all(bytes),
    };
    handle_write_result(stream, written);
}

fn write_line(stream: Stream, line: impl std::fmt::Display) {
    use std::io::Write;
    let written = match stream {
        Stream::Stdout => writeln!(std::io::stdout().lock(), "{line}"),
        Stream::Stderr => writeln!(std::io::stderr().lock(), "{line}"),
    };
    handle_write_result(stream, written);
}

fn handle_write_result(stream: Stream, written: std::io::Result<()>) {
    use std::io::Write;
    let Err(e) = written else { return };
    let code = if e.kind() == std::io::ErrorKind::BrokenPipe {
        0
    } else {
        let name = match stream {
            Stream::Stdout => "stdout",
            Stream::Stderr => "stderr",
        };
        let _ = writeln!(std::io::stderr(), "pyro: {name}: {e}");
        1
    };
    // `exit` would run the process's exit handlers and static destructors
    // while a script may still be on this thread's stack.
    #[cfg(unix)]
    // SAFETY: `_exit` ends the process without returning; it touches no
    // state of this process on the way.
    unsafe {
        libc::_exit(code)
    }
    #[cfg(not(unix))]
    std::process::exit(code)
}

/// Ends a one-shot command (`run-js`, `fetch`) with status `code` once its
/// output is written. Its page, engine and network client are left to the
/// exit: closing the page collected the engine's heap and returned the
/// allocator's free pages, and dropping the thread then disposed every realm,
/// the VM and the I/O thread, all in a process about to end. Nothing of them
/// outlives it: no script runs on close, and the bytecode cache is flushed
/// before this. `PYRO_FAST_EXIT=0` tears down as before (leak checks); PGO
/// training builds always do, so that the profile runtime's exit hook runs.
fn finish(mut thread: BrowserThread, code: u8) -> ExitCode {
    #[cfg(all(unix, not(pyro_pgo_training)))]
    if std::env::var_os("PYRO_FAST_EXIT").is_none_or(|v| v != "0") {
        use std::io::Write;
        std::mem::forget(thread);
        // What `std::process::exit` writes out before it ends the process.
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        // SAFETY: ends the process at once; its files close with it. No
        // other thread holds anything that must be written out.
        unsafe { libc::_exit(i32::from(code)) }
    }
    thread.browser.engine.set_interrupt_check(None);
    thread.browser.engine.clear_termination();
    thread.browser.close_all();
    drop(thread);
    ExitCode::from(code)
}

struct NoopObserver;
impl PageObserver for NoopObserver {
    fn on_page_event(&self, _page: PageId, _event: &PageEvent) {}
}

fn eval(args: &[String]) -> ExitCode {
    let mut timeout = Duration::from_secs(30);
    let mut source: Option<(String, String)> = None;
    let mut proxy: Option<String> = None;
    let mut proxy_bypass: Option<String> = None;
    let mut after_double_dash = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !after_double_dash {
            match a.as_str() {
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                "--timeout-ms" => match it.next().and_then(|v| v.parse().ok()) {
                    Some(ms) => timeout = Duration::from_millis(ms),
                    None => return usage_error("--timeout-ms needs a number"),
                },
                "--proxy" => match it.next() {
                    Some(p) => proxy = Some(p.clone()),
                    None => return usage_error("--proxy needs a URL"),
                },
                "--proxy-bypass" => match it.next() {
                    Some(b) => proxy_bypass = Some(b.clone()),
                    None => return usage_error("--proxy-bypass needs a list"),
                },
                "-e" => match it.next() {
                    Some(code) => source = Some((code.clone(), "eval.js".into())),
                    None => return usage_error("-e needs code"),
                },
                "-" => {
                    let mut s = String::new();
                    if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s) {
                        eprintln!("pyro: stdin: {e}");
                        return ExitCode::from(2);
                    }
                    source = Some((s, "stdin.js".into()));
                }
                flag if flag.starts_with('-') => {
                    return usage_error(&format!("unexpected argument {flag}"));
                }
                path => match std::fs::read_to_string(path) {
                    Ok(s) => source = Some((s, path.to_string())),
                    Err(e) => {
                        eprintln!("pyro: {path}: {e}");
                        return ExitCode::from(2);
                    }
                },
            }
        } else {
            match std::fs::read_to_string(a) {
                Ok(s) => source = Some((s, a.to_string())),
                Err(e) => {
                    eprintln!("pyro: {a}: {e}");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let Some((code, name)) = source else { return usage_error("eval needs -e CODE, FILE or -") };

    let net_proxy = match pyro_net::ProxyConfig::resolve(proxy.as_deref(), proxy_bypass.as_deref()) {
        Ok(p) => p,
        Err(e) => return usage_error(&e),
    };

    let mut thread = match BrowserThread::new() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("pyro: engine init failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    // `fetch()`, XHR and `import()` reach the network as in a page that
    // `fetch` loads; the page's origin is opaque (about:blank), so a
    // cross-origin response needs CORS headers, as in a browser.
    if let Err(e) = thread.enable_network(pyro_net::NetConfig { proxy: net_proxy, ..Default::default() }) {
        eprintln!("pyro: network init failed: {e}");
        return ExitCode::FAILURE;
    }
    let hooks = Rc::new(CliHooks::new());
    thread.browser.set_engine_hooks(Some(hooks.clone()));
    thread.browser.set_observer(Some(Rc::new(NoopObserver)));
    let page = match thread.browser.create_page() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pyro: page creation failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let realm = thread.browser.page(page).and_then(|p| p.main_frame.main_realm()).cloned().expect("main realm");
    // The deadline covers the initial evaluation too: the engine's watchdog
    // callback polls this closure without spawning a separate OS thread.
    let deadline = Instant::now() + timeout;
    thread.browser.engine.set_interrupt_check(Some(Rc::new(move || Instant::now() >= deadline)));
    let mut timed_out = false;
    {
        let scope = realm.scope().expect("live realm");
        match scope.eval(&code, Some(&name), 1) {
            Ok(_) => {}
            Err(pyro_js::JsError::Terminated) => timed_out = true,
            Err(e) => scope.report_exception(&e),
        }
    }
    hooks.flush_all();
    if !timed_out {
        timed_out =
            run_until_settled(&mut thread, page, deadline) == RunOutcome::TimedOut || Instant::now() >= deadline;
    }
    hooks.flush_all();
    drop(realm);
    if timed_out {
        eprintln!("pyro: timed out after {} ms", timeout.as_millis());
        return finish(thread, 124);
    }
    finish(thread, u8::from(hooks.failed.get()))
}

/// Whether nothing is left that can still change `page`: the page quiet as
/// `Pyro.idle` waits for it ([`pyro_browser::PageWork::quiet`]: no queued
/// task, no request in flight, one that a response's callback starts
/// counting from its start, no navigation short of DOMContentLoaded, no
/// animation frame or ResizeObserver delivery due), and no keep-alive timer,
/// as `run_until_idle` asked: a `setTimeout` due later than `Pyro.idle`'s
/// 50 ms, or a `setInterval`, keeps the page running as well (a page that
/// polls runs to the end of the wait). A request in flight is no work of
/// the loop's, so `run_until_idle` alone returned while a `fetch` was still
/// on its way.
fn settled(browser: &Browser, page: PageId) -> bool {
    browser.page_work(page).is_none_or(|work| work.quiet() && browser.scheduler().active_timers() == 0)
}

/// Runs the loop until `page` has [`settled`] (`Done`) or `until` passes
/// (`TimedOut`). `pyro-net` wakes the loop when a loader's last in-flight
/// request drops its sink, so no polling sleep is needed.
fn run_until_settled(thread: &mut BrowserThread, page: PageId, until: Instant) -> RunOutcome {
    thread.run_until(Some(until), |browser| settled(browser, page))
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("pyro: {msg}\n\n{USAGE}");
    ExitCode::from(2)
}

#[derive(Default)]
struct LoadWatcher {
    loaded: Cell<bool>,
    failed: std::cell::RefCell<Option<String>>,
}

impl PageObserver for LoadWatcher {
    fn on_page_event(&self, _page: PageId, event: &PageEvent) {
        match event {
            PageEvent::FrameLoaded { .. } => self.loaded.set(true),
            PageEvent::FrameNavigateFailed { error, .. } => *self.failed.borrow_mut() = Some(error.clone()),
            _ => {}
        }
    }
}

fn fetch(args: &[String]) -> ExitCode {
    let mut dump_html = true;
    let mut wait = Duration::ZERO;
    let mut timeout = Duration::from_secs(30);
    let mut url: Option<String> = None;
    let mut proxy: Option<String> = None;
    let mut proxy_bypass: Option<String> = None;
    let mut cache_dir =
        std::env::var_os(pyro_js::bytecode_cache::DIR_ENV).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--bytecode-cache" => match it.next() {
                Some(dir) => cache_dir = Some(dir.into()),
                None => return usage_error("--bytecode-cache needs a directory"),
            },
            "--proxy" => match it.next() {
                Some(p) => proxy = Some(p.clone()),
                None => return usage_error("--proxy needs a URL"),
            },
            "--proxy-bypass" => match it.next() {
                Some(b) => proxy_bypass = Some(b.clone()),
                None => return usage_error("--proxy-bypass needs a list"),
            },
            "--dump" => match it.next().map(String::as_str) {
                Some("html") => dump_html = true,
                Some("none") => dump_html = false,
                _ => return usage_error("--dump takes html or none"),
            },
            "--wait-ms" => match it.next().and_then(|v| v.parse().ok()) {
                Some(ms) => wait = Duration::from_millis(ms),
                None => return usage_error("--wait-ms needs a number"),
            },
            "--timeout-ms" => match it.next().and_then(|v| v.parse().ok()) {
                Some(ms) => timeout = Duration::from_millis(ms),
                None => return usage_error("--timeout-ms needs a number"),
            },
            u if !u.starts_with('-') && url.is_none() => url = Some(u.to_string()),
            other => return usage_error(&format!("unexpected argument {other}")),
        }
    }
    let Some(url) = url else { return usage_error("fetch needs a URL") };
    let net_proxy = match pyro_net::ProxyConfig::resolve(proxy.as_deref(), proxy_bypass.as_deref()) {
        Ok(p) => p,
        Err(e) => return usage_error(&e),
    };
    // Before the engine: it takes the cache when it is made.
    let cache = match cache_dir.as_deref().map(pyro_js::bytecode_cache::use_dir) {
        Some(Err(e)) => {
            eprintln!("pyro: --bytecode-cache {}: {e}", cache_dir.unwrap_or_default().display());
            return ExitCode::from(2);
        }
        Some(Ok(cache)) => Some(cache),
        None => None,
    };
    let mut thread = match BrowserThread::new() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("pyro: engine init failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = thread.enable_network(pyro_net::NetConfig { proxy: net_proxy, ..Default::default() }) {
        eprintln!("pyro: network init failed: {e}");
        return ExitCode::FAILURE;
    }
    let hooks = Rc::new(CliHooks::new());
    let watcher = Rc::new(LoadWatcher::default());
    thread.browser.set_engine_hooks(Some(hooks.clone()));
    thread.browser.set_observer(Some(watcher.clone()));
    let page = match thread.browser.create_page() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pyro: page creation failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    // The initial about:blank load already fired; wait for the real one.
    watcher.loaded.set(false);
    let deadline = Instant::now() + timeout;
    thread.browser.engine.set_interrupt_check(Some(Rc::new(move || Instant::now() >= deadline)));
    if let Err(e) = thread.browser.navigate(page, pyro_browser::NavigateOpts::address_bar(url.clone())) {
        eprintln!("pyro: navigation failed: {e}");
        return finish(thread, 1);
    }
    let w = watcher.clone();
    let outcome = thread.run_until(Some(deadline), move |_| w.loaded.get() || w.failed.borrow().is_some());
    hooks.flush_all();
    let failed = watcher.failed.borrow().clone();
    if let Some(err) = failed {
        eprintln!("pyro: {url}: {err}");
        return finish(thread, 1);
    }
    if outcome == RunOutcome::TimedOut || Instant::now() >= deadline {
        eprintln!("pyro: timed out waiting for load of {url}");
        return finish(thread, 124);
    }
    // A page that never settles (polling) is dumped as it is after `wait`.
    if !wait.is_zero() {
        run_until_settled(&mut thread, page, (Instant::now() + wait).min(deadline));
        hooks.flush_all();
    }
    if Instant::now() >= deadline {
        eprintln!("pyro: timed out after {} ms", timeout.as_millis());
        return finish(thread, 124);
    }
    if dump_html {
        let dumped = thread.browser.page(page).and_then(|p| {
            let dom = p.main_frame.dom.as_ref()?;
            let doc = p.main_frame.document?;
            let d = dom.borrow();
            let has_doctype = d.doctype(doc).ok().flatten().is_some();
            let root = d.document_element(doc).ok().flatten()?;
            let scripting = d.document_scripting(doc).unwrap_or(false);
            let mut out = std::io::BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
            if has_doctype {
                handle_write_result(Stream::Stdout, std::io::Write::write_all(&mut out, b"<!DOCTYPE html>\n"));
            }
            stream_outer_html(&d, root, scripting, &mut out);
            handle_write_result(Stream::Stdout, std::io::Write::write_all(&mut out, b"\n"));
            handle_write_result(Stream::Stdout, std::io::Write::flush(&mut out));
            Some(())
        });
        if dumped.is_none() {
            eprintln!("pyro: no document to dump");
        }
    }
    // What the page compiled is written for the next run before the process
    // goes (the first run with a directory pays for this). Its entries are
    // submitted as scripts run, none on close.
    if let Some(cache) = cache {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        cache.flush(Duration::from_secs(60));
    }
    finish(thread, 0)
}

/// Streams HTML serialization of `root` directly into `out` (a `BufWriter`),
/// avoiding building a single multi-MB `String` in memory before writing.
fn stream_outer_html<W: std::io::Write>(
    dom: &pyro_dom::Dom,
    root: pyro_dom::NodeId,
    scripting: bool,
    out: &mut W,
) {
    use pyro_dom::{NodeId, NodeKind};

    const NS_XML: &str = "http://www.w3.org/XML/1998/namespace";
    const NS_XMLNS: &str = "http://www.w3.org/2000/xmlns/";
    const NS_XLINK: &str = "http://www.w3.org/1999/xlink";
    const NS_SVG: &str = "http://www.w3.org/2000/svg";
    const NS_MATHML: &str = "http://www.w3.org/1998/Math/MathML";

    #[inline]
    fn put<W: std::io::Write>(out: &mut W, bytes: &[u8]) {
        handle_write_result(Stream::Stdout, out.write_all(bytes));
    }

    fn write_escaped<W: std::io::Write>(out: &mut W, s: &str, attr: bool) {
        let bytes = s.as_bytes();
        let mut last = 0;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            let (rep, step) = match b {
                b'&' => (b"&amp;" as &[u8], 1),
                b'"' if attr => (b"&quot;" as &[u8], 1),
                b'<' => (b"&lt;" as &[u8], 1),
                b'>' => (b"&gt;" as &[u8], 1),
                // U+00A0 NO-BREAK SPACE is UTF-8 0xC2 0xA0.
                0xC2 if i + 1 < bytes.len() && bytes[i + 1] == 0xA0 => (b"&nbsp;" as &[u8], 2),
                _ => {
                    i += 1;
                    continue;
                }
            };
            if i > last {
                put(out, &bytes[last..i]);
            }
            put(out, rep);
            i += step;
            last = i;
        }
        if last < bytes.len() {
            put(out, &bytes[last..]);
        }
    }

    fn write_tag<W: std::io::Write>(out: &mut W, e: &pyro_dom::node::ElementData) {
        let ns: &str = &e.name.ns;
        if e.is_html() || ns == NS_SVG || ns == NS_MATHML {
            put(out, e.name.local.as_bytes());
        } else {
            if let Some(p) = &e.name.prefix {
                if !p.is_empty() {
                    put(out, p.as_bytes());
                    put(out, b":");
                }
            }
            put(out, e.name.local.as_bytes());
        }
    }

    enum Step {
        Enter(NodeId),
        Close(NodeId),
    }

    let mut stack = Vec::with_capacity(64);
    stack.push(Step::Enter(root));
    while let Some(step) = stack.pop() {
        match step {
            Step::Close(id) => {
                if let Ok(e) = dom.element(id) {
                    put(out, b"</");
                    write_tag(out, e);
                    put(out, b">");
                }
            }
            Step::Enter(id) => {
                let Ok(node) = dom.node(id) else { continue };
                match &node.kind {
                    NodeKind::Element(e) => {
                        put(out, b"<");
                        write_tag(out, e);
                        if let Some(is) = &e.is_value {
                            if !e.attrs.iter().any(|a| a.name.ns.is_empty() && &*a.name.local == "is") {
                                put(out, b" is=\"");
                                write_escaped(out, is, true);
                                put(out, b"\"");
                            }
                        }
                        for a in &e.attrs {
                            put(out, b" ");
                            let ns: &str = &a.name.ns;
                            if ns.is_empty() {
                                put(out, a.name.local.as_bytes());
                            } else if ns == NS_XML {
                                put(out, b"xml:");
                                put(out, a.name.local.as_bytes());
                            } else if ns == NS_XMLNS {
                                if &*a.name.local != "xmlns" {
                                    put(out, b"xmlns:");
                                }
                                put(out, a.name.local.as_bytes());
                            } else if ns == NS_XLINK {
                                put(out, b"xlink:");
                                put(out, a.name.local.as_bytes());
                            } else {
                                put(out, a.qualified_name().as_bytes());
                            }
                            put(out, b"=\"");
                            write_escaped(out, &a.value, true);
                            put(out, b"\"");
                        }
                        put(out, b">");
                        if e.is_html() && pyro_dom::serialize::is_void(&e.name.local) {
                            continue;
                        }
                        stack.push(Step::Close(id));
                        let src = dom.template_contents(id).ok().flatten().unwrap_or(id);
                        let mut child = dom.last_child(src).ok().flatten();
                        while let Some(k) = child {
                            stack.push(Step::Enter(k));
                            child = dom.prev_sibling(k).ok().flatten();
                        }
                    }
                    NodeKind::Text(s) | NodeKind::CData(s) => {
                        let raw = dom
                            .parent_element(id)
                            .ok()
                            .flatten()
                            .and_then(|p| dom.element(p).ok())
                            .is_some_and(|e| {
                                e.is_html()
                                    && match &*e.name.local {
                                        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext" => true,
                                        "noscript" => scripting,
                                        _ => false,
                                    }
                            });
                        if raw {
                            put(out, s.as_bytes());
                        } else {
                            write_escaped(out, s, false);
                        }
                    }
                    NodeKind::Comment(s) => {
                        put(out, b"<!--");
                        put(out, s.as_bytes());
                        put(out, b"-->");
                    }
                    NodeKind::ProcessingInstruction(pi) => {
                        put(out, b"<?");
                        put(out, pi.target.as_bytes());
                        put(out, b" ");
                        put(out, pi.data.as_bytes());
                        put(out, b"?>");
                    }
                    NodeKind::Attr(_) => {}
                    NodeKind::Doctype(d) => {
                        put(out, b"<!DOCTYPE ");
                        put(out, d.name.as_bytes());
                        put(out, b">");
                    }
                    NodeKind::Document(_) | NodeKind::Fragment(_) => {
                        let mut child = dom.last_child(id).ok().flatten();
                        while let Some(k) = child {
                            stack.push(Step::Enter(k));
                            child = dom.prev_sibling(k).ok().flatten();
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    /// mimalloc's `mi_heap_area_t`, the fields read here.
    #[repr(C)]
    struct Area {
        blocks: *mut c_void,
        reserved: usize,
        committed: usize,
        used: usize,
        block_size: usize,
        full_block_size: usize,
        page: *const c_void,
    }
    type Visitor = extern "C" fn(*const c_void, *const Area, *mut c_void, usize, *mut c_void) -> bool;
    unsafe extern "C" {
        fn mi_heap_main() -> *mut c_void;
        fn mi_heap_visit_blocks(heap: *mut c_void, visit_blocks: bool, visitor: Visitor, arg: *mut c_void) -> bool;
    }

    /// The build turns off mimalloc's shared pages for blocks of 64 to
    /// 512 KiB (`MI_ENABLE_LARGE_PAGES=0`, set in `.cargo/config.toml`), so
    /// that freeing such a block returns its memory: a 100 KiB block sits in
    /// an area of about its own size, not in a 4 MiB page.
    #[test]
    fn the_build_gives_a_large_block_a_page_of_its_own() {
        extern "C" fn visit(_heap: *const c_void, area: *const Area, _block: *mut c_void, _size: usize, arg: *mut c_void) -> bool {
            // SAFETY: mimalloc passes a valid area, and `arg` is the pair below.
            let (area, found) = unsafe { (&*area, &mut *(arg as *mut (usize, usize))) };
            let start = area.blocks as usize;
            if (start..start + area.reserved).contains(&found.0) {
                found.1 = area.reserved;
            }
            true
        }
        let block = vec![1u8; 100 << 10];
        let mut found = (block.as_ptr() as usize, 0usize);
        // SAFETY: mimalloc's public API; the visitor only reads the area.
        unsafe { mi_heap_visit_blocks(mi_heap_main(), false, visit, (&raw mut found).cast()) };
        assert!(found.1 >= 100 << 10, "the block's area was not found");
        assert!(found.1 < 1 << 20, "a 100 KiB block shares an area of {} bytes", found.1);
    }
}
