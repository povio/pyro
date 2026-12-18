//! `pyro serve`: the CDP server process.
//!
//! The main thread runs a single-threaded tokio runtime that accepts sockets
//! and upgrades them. Each upgraded connection is then served entirely by its
//! own browser thread, which owns a JavaScriptCore engine, an [`EngineHost`],
//! the protocol state and the socket (docs/ARCHITECTURE.md, [`crate::conn`]).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use pyro_runtime::RunOutcome;
use tokio::sync::oneshot;

use crate::conn::Conn;
use crate::engine::{BrowserProfile, EngineHost};
use crate::outbox::{Outbox, DEFAULT_OUTBOUND_BUDGET};
use crate::server::{Inbound, Server, ServerConfig, SessionChannels, SessionFactory};
use crate::target::Browser;
use crate::ws::WsConfig;

const USAGE: &str = "\
usage: pyro serve [OPTIONS]

Starts a WebSocket CDP server (Chrome DevTools Protocol on ws://HOST:PORT/).

options:
  --host <HOST>                         default 127.0.0.1
  --port <INT>                          default 9222
  --advertise-host <HOST>               host advertised in /json/version (default: --host)
  --cdp-max-connections <INT>           default 16
  --cdp-max-message-size <INT>          default 67108864 (64 MiB)
  --cdp-max-http-message-size <INT>     default 1048576
  --log-level <LEVEL>                   debug|info|warn|error|fatal (default info)
  --experimental-features <NAME>        accepted: cors (repeatable)
  --load-resources <KIND>               accepted: stylesheet, iframe (repeatable)
  --local-storage <FILE>                JSON preloaded into every browser context's
                                        localStorage: {\"http://host:port\": {\"key\": \"value\"}}
                                        (env PYRO_LOCAL_STORAGE)
  --static <ORIGIN>=<DIR>               serve GET requests for ORIGIN from DIR, no server
                                        needed there (repeatable; env PYRO_STATIC,
                                        entries separated by ';')
  --static-fallback <spa|network>      missing navigation paths use index.html (default spa)
                                        or the normal network at the unchanged URL
  --proxy <URL>                         send requests through this HTTP proxy,
                                        http://[user:pass@]host:port: CONNECT for https,
                                        absolute-form for http; no SOCKS. A context's
                                        own proxyServer takes its place
  --proxy-bypass <LIST>                 hosts that skip the proxy, in Chrome's
                                        --proxy-bypass-list syntax. Loopback always
                                        skips it, unless the list has <-loopback>
  --prepare <URL>                       keep one page booted at URL per connection, ready
                                        for Pyro.acquirePreparedPage (repeatable;
                                        env PYRO_PREPARE, ';'-separated)
  --prepare-refill <quiet|after-close>  when the replacement boots: when the thread is
                                        quiet (default, one extra booted app) or once the
                                        acquired page's context closes (no extra app;
                                        env PYRO_PREPARE_REFILL)
  --bytecode-cache <DIR>                keep the bytecode of scripts and modules in DIR and
                                        load it from there instead of parsing them, in this
                                        and in later runs. DIR is created if missing and must
                                        be yours alone (mode 0700): what is in it runs as
                                        code, unchecked. Off without it;
                                        env PYRO_BYTECODE_CACHE
  --fork                                serve every connection from a fork() of a process
                                        that booted the prepared pages once (patched
                                        JavaScriptCore only; env PYRO_FORK=1)
  --spare-engine <on|off>               keep a browser thread with its JavaScriptCore
                                        engine created ahead of the next connection
                                        (~8 ms off its first command, ~5 MB while idle).
                                        Default: on with --prepare (a test suite's
                                        prepared pages), off otherwise;
                                        env PYRO_SPARE_ENGINE=on|off
      --engine-reuse <on|off|thread|always>
                                       a connection that ends leaves its browser
                                       thread and its JavaScript engine to the
                                       next one, once the engine is proven to
                                       hold nothing of its pages (default:
                                       always; at most one waits, for at most
                                       10 s); on: only an engine no page was
                                       made in; thread: the thread, never the
                                       engine; off: neither
                                       env PYRO_ENGINE_REUSE=...
  --render-prewarm <on|off>             scan the system fonts and warm the renderer at
                                        startup, so the first screenshot or PDF does not
                                        pay for it (~3 MB while idle). Default: on with
                                        --prepare, off otherwise;
                                        env PYRO_RENDER_PREWARM=on|off
  --hyphen-digit-breaks <on|off>        allow a line break between a hyphen and a digit
                                        when the hyphen follows a letter or digit
                                        (4b87-|916e, 10-|20), as Chrome does; a minus
                                        sign stays with its number (-120, A -5).
                                        Applies to line breaking and min-content
                                        widths (table columns). Default: off;
                                        env PYRO_HYPHEN_DIGIT_BREAKS=on|off
  --navigation-rate-limit <on|off>      ignore history updates and navigations past 200
                                        in 10 seconds, as Chrome does. The Playwright
                                        drop-in turns it off, as Playwright's Chromium
                                        runs without it. Default: on;
                                        env PYRO_NAVIGATION_RATE_LIMIT=on|off
  --use-fake-device-for-media-stream    offer a synthetic camera (a moving test pattern) and
                                        microphone (a beep) to getUserMedia(), as Chrome's
                                        switch of the same name does; without it getUserMedia()
                                        rejects NotFoundError, as on a machine without devices.
                                        Default: off; env PYRO_FAKE_MEDIA_DEVICES=1
  --text-antialiasing <on|off>          off: screenshots draw text aliased, each pixel
                                        painted fully or not at all, as Chrome draws it
                                        when WPT's runner starts it without font
                                        antialiasing (the WPT reftests). Default: on;
                                        env PYRO_TEXT_ANTIALIASING=on|off
  --scrollbars <overlay|classic>        classic: scrollbars take 15px of their box's
                                        layout space and scrollbar-gutter reserves it,
                                        as Chrome's on Linux (wpt.fyi's runs); overlay
                                        scrollbars take none. Default: overlay;
                                        env PYRO_SCROLLBARS=overlay|classic
  --font <FILE>                         a font file (TTF, OTF or TTC) pages and SVG text
                                        can use by its family name, as if it were
                                        installed (repeatable; the WPT reftests' Ahem;
                                        env PYRO_FONTS, files separated as in PATH)
  --parent-pid <PID>                    exit when process PID exits, however it ends
                                        (env PYRO_PARENT_PID; the SDK's
                                        Pyro.launch() sets it to its own pid)

HTTP and data: document loading are supported; browser API coverage is partial.
--experimental-features and --load-resources are accepted for CLI compatibility;
the current loader configuration is fixed.

--local-storage: top-level keys are origins (or URLs; only their origin is used),
values are objects of string entries. A non-string entry value is stored as its
JSON text, so {\"settings\": {\"theme\": \"dark\"}} reads back as the string
'{\"theme\":\"dark\"}'. Every connection and every Target.createBrowserContext
starts with a fresh copy; pages still write to their own context only.

--static: like a static file server for a front-end build: DIR/<path>, a
directory's index.html, and for navigations any path without a file falls
back to DIR/index.html (single-page-app routes). Requests the directory cannot
answer (no such file, POST, other origins) go to the network as usual, so API
calls on the same origin still reach their server. Playwright routes still
see these requests. Use --static-fallback network for a files-only overlay:
existing assets stay local, while missing paths (including document navigation)
reach the server at their original URL. That server owns any SPA routing.

--prepare: every connection boots a page at URL in its own browser context
(with the --local-storage seed) before any command arrives, and boots the next
one each time a test takes it (once the connection has no open page, or after
15 ms without commands). A client takes one with the browser-level
command Pyro.acquirePreparedPage {url?, profileId?, attach?} -> {targetId,
browserContextId, sessionId?, ready}; the page is announced like a new target
(Target.targetCreated / attachedToTarget), so Playwright sees it as a page of
its default context. Pyro.registerPreparedPage {url, initScripts?,
viewport?, pool?, userAgent?, proxyServer?, proxyBypassList?} declares a
profile at run time, with the init scripts a test would otherwise install
after the page exists. Its pages' browser context sends userAgent as the
User-Agent of every request (navigator.userAgent reports it) and goes
through proxyServer (proxyBypassList) instead of --proxy, in the syntax of
Target.createBrowserContext, which takes userAgent too. Pyro.preparedPages
lists what is waiting.

--fork: a template process boots one page per --prepare profile, and every
profile registered with Pyro.registerPreparedPage (from any connection) boots
in a template process of its own, forked from that one: profiles boot side by
side and none waits for another. Each connection is served by a fork() of a
template: ws://HOST:PORT/?profile=<id> of that profile's, any other of the
first one (--prepare's pages). It starts with that page booted, sharing its
memory with the template until it writes to it, and its process exits when it
closes. Open one connection per test (Pyro.capabilities reports {fork:
true}). A profile's setup (Pyro.run steps, registerPreparedPage {setup}) runs
once in its template after the page loads, so every connection starts from
the state the steps left.
registerPreparedPage replies {profileId, state}, and Pyro.preparedProfileStatus
{profileId} -> {state, error?} says how far a profile is: booting until its
page has loaded and its setup ran, then ready, or failed with why: the step
that failed (\"setup step 2 (Click ...): timed out after 5000 ms: ...\"), a
page that did not load within 30 s, or a base profile that failed. No page of
a failed profile is handed out (Pyro.acquirePreparedPage fails with its
error), profiles derived from it fail with it, and registering the same
definition again tries again. A profile with a base has its base's userAgent
and proxy.
Each template keeps PYRO_FORK_SPARES (default 2) forks waiting, so a
connection does not wait for its fork. Forks run without JavaScriptCore's
DFG/FTL tiers (connections are too short for them to pay off) unless
JSC_useDFGJIT is set.

Shared profiles (--fork): several clients (test workers in other processes)
can use one server. registerPreparedPage {name, ...} registers a profile
under a name every client of the server shares: the same definition under
the same name finds the profile already booted, a different one (another
userAgent or proxy included) is refused while another client holds it.
Pyro.adoptPreparedPage {name} -> {profileId, url, initScripts, viewport,
setup, base, userAgent, proxyServer, proxyBypassList, state} holds a profile
another client registered (one whose setup failed is refused with its error,
and not held), unregisterPreparedPage {name} releases this connection's
hold, and Pyro.preparedProfiles lists the names with their holders and state.
A connection's holds end when it closes; a profile is retired once no
connection holds it and no other profile is derived from it. A failed
profile stays registered until then, so that its adopters learn why.
";

/// How long a spare thread keeps booting prepared pages before it just waits.
const PREBOOT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The stack of a browser thread: a main thread's (8 MB on macOS and Linux),
/// as `pyro fetch`/`eval` run their page on, and as Chrome's
/// renderer main thread and our worker threads have. Layout recurses once
/// per tree level (Taffy's algorithms), about 2.7 KB per nested block in a
/// release build: a spawned thread's default 2 MB aborted the whole server
/// past about 770 nested blocks. Layout and paint now grow the stack on
/// demand (blitz-dom `util::ensure_stack`), so no depth aborts; 8 MB keeps
/// about 3,000 levels on the thread's own stack. JSC bounds its own
/// recursion by the stack it finds (`maxPerThreadStackUsage`, 5 MB), as on
/// those threads, and a layout read made near that limit grows the stack
/// too. Untouched stack pages cost no memory.
const BROWSER_STACK_BYTES: usize = 8 * 1024 * 1024;
/// No command for this long after a prepared page was taken: boot the next.
const REFILL_QUIET: std::time::Duration = std::time::Duration::from_millis(15);
/// With no command for this long, a closed page whose collection was put off
/// (`Engine::release_closed`) is collected (`Engine::settle`): a page close
/// itself only leaves the collection pending, so the closing command returns
/// at once and the next page does not re-commit the pages a purge on the
/// command's stack had just returned. A test suite's gap between tests is
/// shorter than this.
const RELEASE_QUIET: std::time::Duration = std::time::Duration::from_secs(1);
/// With no command for this long after a close, every realm's compiled code
/// is dropped too (`Engine::settle_idle`, the bytecode cache included): the
/// client may stay idle for good. Longer than a test's pause between
/// actions: dropped after every quiet second, Playwright's 293 KB injected
/// script was re-parsed by the next test (2-3 ms CPU), and a page waiting
/// on a timer lost its compiled code.
const CODE_QUIET: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeOptions {
    pub host: IpAddr,
    pub port: u16,
    pub server: ServerConfig,
    pub log_level: LogLevel,
    pub experimental_features: Vec<String>,
    pub load_resources: Vec<String>,
    /// `--local-storage` (or `PYRO_LOCAL_STORAGE`): JSON file of
    /// per-origin localStorage entries preloaded into every context.
    pub local_storage: Option<PathBuf>,
    /// `--static ORIGIN=DIR` (or `PYRO_STATIC`): directories served
    /// in place of origins.
    pub static_roots: Vec<(String, PathBuf)>,
    pub static_spa_fallback: bool,
    /// `--proxy URL`: forward proxy of every context without its own.
    pub proxy: Option<String>,
    /// `--proxy-bypass LIST`.
    pub proxy_bypass: Option<String>,
    /// `--prepare URL` (or `PYRO_PREPARE`): pages booted ahead.
    pub prepare: Vec<String>,
    /// `--prepare-refill after-close`: replacements wait for the acquired
    /// page's context to close.
    pub prepare_refill_after_close: bool,
    /// `--bytecode-cache DIR` (or `PYRO_BYTECODE_CACHE`): the
    /// directory of [`pyro_js::BytecodeCache`].
    pub bytecode_cache: Option<PathBuf>,
    /// `--fork` (or `PYRO_FORK=1`): connections are forks of a
    /// template process ([`crate::fork`]).
    pub fork: bool,
    /// `--template <socket>`: this process is that template (internal).
    pub template: Option<PathBuf>,
    /// `--spare-engine` (or `PYRO_SPARE_ENGINE`): a browser thread
    /// with its engine waits for the next connection. `None` follows the
    /// mode: on with `--prepare` (a test suite, where the first command of a
    /// connection should not wait for an engine), off otherwise (the spare
    /// costs memory for as long as the server idles).
    pub spare_engine: Option<bool>,
    /// `--engine-reuse` (or `PYRO_ENGINE_REUSE`): a connection's
    /// browser thread and engine serve the next connection ([`Park`]).
    pub engine_reuse: EngineReuse,
    /// `--render-prewarm` (or `PYRO_RENDER_PREWARM`): warm the
    /// renderer's process-wide state at startup. `None` follows the mode
    /// like `spare_engine`.
    pub render_prewarm: Option<bool>,
    /// `--hyphen-digit-breaks` (or `PYRO_HYPHEN_DIGIT_BREAKS`):
    /// Chrome's line break between a hyphen and a digit
    /// (`pyro_render::set_hyphen_digit_breaks`). Off by default.
    pub hyphen_digit_breaks: bool,
    /// `--navigation-rate-limit` (or `PYRO_NAVIGATION_RATE_LIMIT`): Chrome's
    /// limit of 200 history updates and navigations in 10 seconds
    /// (`pyro_browser::set_navigation_rate_limit`). On by default.
    pub navigation_rate_limit: bool,
    /// `--text-antialiasing` (or `PYRO_TEXT_ANTIALIASING`): off draws the
    /// text of screenshots aliased, as Chrome under WPT's runner
    /// (`pyro_render::set_text_antialiasing`). On by default.
    pub text_antialiasing: bool,
    /// `--use-fake-device-for-media-stream` (or `PYRO_FAKE_MEDIA_DEVICES=1`): the fake camera and microphone
    /// (`pyro_webapi::set_fake_media_devices`). Off by default.
    pub fake_media_devices: bool,
    /// `--scrollbars` (or `PYRO_SCROLLBARS`): `classic` scrollbars take layout space, as
    /// Chrome's on Linux (wpt.fyi's runs); `overlay` (the default) take none
    /// (`pyro_render::set_classic_scrollbars`).
    pub classic_scrollbars: bool,
    /// `--font` files: fonts pages can use by name, as if installed
    /// (`pyro_render::add_font_file`).
    pub fonts: Vec<PathBuf>,
    /// `--parent-pid` (or `PYRO_PARENT_PID`): exit with this
    /// process ([`crate::lifetime`]).
    pub parent_pid: Option<crate::lifetime::Pid>,
}

impl ServeOptions {
    /// Whether a test suite is being served: prepared pages are what the
    /// test client takes. The eager startup work pays off there.
    fn test_suite_mode(&self) -> bool {
        !self.prepare.is_empty()
    }

    pub fn spare_engine(&self) -> bool {
        self.spare_engine.unwrap_or_else(|| self.test_suite_mode())
    }

    pub fn render_prewarm(&self) -> bool {
        self.render_prewarm.unwrap_or_else(|| self.test_suite_mode())
    }
}

/// `on`/`off` (also `1`/`0`, `true`/`false`).
fn parse_switch(flag: &str, value: &str) -> Result<bool, String> {
    match value.trim() {
        "on" | "1" | "true" => Ok(true),
        "off" | "0" | "false" => Ok(false),
        other => Err(format!("{flag}: '{other}' is not on or off")),
    }
}

/// What a connection's end leaves to the next connection ([`Park`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EngineReuse {
    /// Nothing: every connection has a new thread and a new engine.
    Off,
    /// Its browser thread. The engine is destroyed and the next connection
    /// makes one on the thread.
    ///
    /// Saves nothing measurable by itself (instructions per connection
    /// that opens one page: within 1% of a new thread each time), and a
    /// thread that keeps running pages competes worse for a processor than
    /// a new one unless it does what [`FreshStart`] does.
    Thread,
    /// Its browser thread and its engine when nothing used the engine
    /// (`pyro_js::Engine::untouched`: a client that connected and asked the
    /// browser things without ever making a page). A used engine is
    /// destroyed and its thread ends with it. An unused engine needs no
    /// proof: 3.7 M instructions for such a connection become 0.7 M.
    On,
    /// Its browser thread and its engine, a used one once
    /// `pyro_js::Engine::recycle` has proven it clean. The proof keeps the
    /// engine's code cache where it can account for it, so the next
    /// connection's realms parse neither JavaScriptCore's builtins nor a
    /// script the last connection also ran.
    ///
    /// Measured, connections that open one page one after another (macOS,
    /// 10 cores, load average 220 to 240; per connection, against a new
    /// thread and engine each time): 17.6 M instructions against 29.0 M,
    /// 13.6 to 14.4 M cycles against 20.2 to 21.7 M, 11.3 to 14.2 ms
    /// against 12.5 to 17.6 ms.
    #[default]
    Always,
}

impl EngineReuse {
    fn parse(flag: &str, value: &str) -> Result<Self, String> {
        match value.trim() {
            "thread" => Ok(Self::Thread),
            "always" => Ok(Self::Always),
            other => parse_switch(flag, other)
                .map(|on| if on { Self::On } else { Self::Off })
                .map_err(|_| format!("{flag}: '{other}' is not on, off, thread or always")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            host: IpAddr::from([127, 0, 0, 1]),
            port: 9222,
            server: ServerConfig::default(),
            log_level: LogLevel::Info,
            experimental_features: Vec::new(),
            load_resources: Vec::new(),
            local_storage: std::env::var_os(LOCAL_STORAGE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from),
            static_roots: std::env::var(STATIC_ENV)
                .ok()
                .map(|v| {
                    v.split(';').filter(|e| !e.trim().is_empty()).filter_map(|e| parse_static_root(e).ok()).collect()
                })
                .unwrap_or_default(),
            static_spa_fallback: true,
            proxy: None,
            proxy_bypass: None,
            prepare: std::env::var(PREPARE_ENV)
                .ok()
                .map(|v| v.split(';').map(str::trim).filter(|e| !e.is_empty()).map(str::to_owned).collect())
                .unwrap_or_default(),
            prepare_refill_after_close: std::env::var(PREPARE_REFILL_ENV).is_ok_and(|v| v.trim() == "after-close"),
            bytecode_cache: std::env::var_os(pyro_js::bytecode_cache::DIR_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            fork: std::env::var(FORK_ENV).is_ok_and(|v| v.trim() == "1"),
            template: None,
            spare_engine: std::env::var(SPARE_ENGINE_ENV).ok().and_then(|v| parse_switch(SPARE_ENGINE_ENV, &v).ok()),
            engine_reuse: std::env::var(ENGINE_REUSE_ENV)
                .ok()
                .and_then(|v| EngineReuse::parse(ENGINE_REUSE_ENV, &v).ok())
                .unwrap_or_default(),
            render_prewarm: std::env::var(RENDER_PREWARM_ENV)
                .ok()
                .and_then(|v| parse_switch(RENDER_PREWARM_ENV, &v).ok()),
            hyphen_digit_breaks: std::env::var(HYPHEN_DIGIT_BREAKS_ENV)
                .ok()
                .and_then(|v| parse_switch(HYPHEN_DIGIT_BREAKS_ENV, &v).ok())
                .unwrap_or(false),
            navigation_rate_limit: std::env::var(NAVIGATION_RATE_LIMIT_ENV)
                .ok()
                .and_then(|v| parse_switch(NAVIGATION_RATE_LIMIT_ENV, &v).ok())
                .unwrap_or(true),
            text_antialiasing: std::env::var(TEXT_ANTIALIASING_ENV)
                .ok()
                .and_then(|v| parse_switch(TEXT_ANTIALIASING_ENV, &v).ok())
                .unwrap_or(true),
            fake_media_devices: std::env::var("PYRO_FAKE_MEDIA_DEVICES").is_ok_and(|v| v.trim() == "1"),
            classic_scrollbars: std::env::var(SCROLLBARS_ENV)
                .ok()
                .and_then(|v| parse_scrollbars(SCROLLBARS_ENV, &v).ok())
                .unwrap_or(false),
            fonts: std::env::var_os(FONTS_ENV)
                .map(|v| std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).collect())
                .unwrap_or_default(),
            parent_pid: std::env::var(PARENT_PID_ENV).ok().and_then(|v| parse_pid(&v).ok()),
        }
    }
}

/// Environment equivalent of `--navigation-rate-limit` (`on`/`off`).
pub const NAVIGATION_RATE_LIMIT_ENV: &str = "PYRO_NAVIGATION_RATE_LIMIT";

/// Environment equivalent of `--hyphen-digit-breaks` (`on`/`off`).
pub const HYPHEN_DIGIT_BREAKS_ENV: &str = "PYRO_HYPHEN_DIGIT_BREAKS";

/// Environment equivalent of `--font` entries, separated as in `PATH` (flags add to it).
pub const FONTS_ENV: &str = "PYRO_FONTS";

/// Environment equivalent of `--text-antialiasing` (`on`/`off`).
pub const TEXT_ANTIALIASING_ENV: &str = "PYRO_TEXT_ANTIALIASING";

/// Environment equivalent of `--scrollbars` (`overlay`/`classic`).
pub const SCROLLBARS_ENV: &str = "PYRO_SCROLLBARS";

/// `--scrollbars` values: whether scrollbars are classic.
fn parse_scrollbars(flag: &str, value: &str) -> Result<bool, String> {
    match value.trim() {
        "classic" => Ok(true),
        "overlay" => Ok(false),
        other => Err(format!("{flag}: '{other}' is not overlay or classic")),
    }
}

/// Environment equivalent of `--parent-pid`.
pub const PARENT_PID_ENV: &str = "PYRO_PARENT_PID";

fn parse_pid(value: &str) -> Result<crate::lifetime::Pid, String> {
    match value.trim().parse::<crate::lifetime::Pid>() {
        Ok(pid) if pid > 0 => Ok(pid),
        _ => Err(format!("--parent-pid: '{value}' is not a process id")),
    }
}

/// Environment equivalent of `--fork` (`1`).
pub const FORK_ENV: &str = "PYRO_FORK";

/// Environment equivalent of `--spare-engine` (`on`/`off`).
pub const SPARE_ENGINE_ENV: &str = "PYRO_SPARE_ENGINE";

/// Environment equivalent of `--engine-reuse` (`on`/`off`).
pub const ENGINE_REUSE_ENV: &str = "PYRO_ENGINE_REUSE";

/// Environment equivalent of `--render-prewarm` (`on`/`off`).
pub const RENDER_PREWARM_ENV: &str = "PYRO_RENDER_PREWARM";

/// Environment equivalent of `--prepare-refill`.
pub const PREPARE_REFILL_ENV: &str = "PYRO_PREPARE_REFILL";

/// Environment equivalent of `--prepare` entries, separated by `;` (flags add to it).
pub const PREPARE_ENV: &str = "PYRO_PREPARE";

/// Environment equivalent of `--local-storage` (the flag wins).
pub const LOCAL_STORAGE_ENV: &str = "PYRO_LOCAL_STORAGE";
/// Environment equivalent of `--static` entries, separated by `;` (flags add to it).
pub const STATIC_ENV: &str = "PYRO_STATIC";

/// `ORIGIN=DIR` for `--static`. The first `=` after the origin's `://` splits.
fn parse_static_root(entry: &str) -> Result<(String, PathBuf), String> {
    let entry = entry.trim();
    let after_scheme = entry.find("://").map_or(0, |i| i + 3);
    let Some(eq) = entry[after_scheme..].find('=').map(|i| i + after_scheme) else {
        return Err(format!("--static: '{entry}' is not ORIGIN=DIR"));
    };
    let (origin, dir) = (entry[..eq].trim(), entry[eq + 1..].trim());
    if origin.is_empty() || dir.is_empty() {
        return Err(format!("--static: '{entry}' is not ORIGIN=DIR"));
    }
    Ok((origin.to_owned(), PathBuf::from(dir)))
}

pub fn parse_args(args: &[String]) -> Result<ServeOptions, String> {
    let mut o = ServeOptions::default();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{flag} needs a value"));
        let number = |v: String| v.parse::<usize>().map_err(|_| format!("{flag}: '{v}' is not a number"));
        match flag.as_str() {
            "--host" => {
                let v = value()?;
                o.host = if v == "localhost" {
                    IpAddr::from([127, 0, 0, 1])
                } else {
                    v.parse().map_err(|_| format!("--host: '{v}' is not an IP address"))?
                };
            }
            "--port" => {
                let v = value()?;
                o.port = v.parse().map_err(|_| format!("--port: '{v}' is not a port"))?;
            }
            "--advertise-host" => o.server.advertise_host = Some(value()?),
            "--cdp-max-connections" => o.server.max_connections = number(value()?)?.max(1),
            "--cdp-max-message-size" => o.server.ws = WsConfig { max_message_size: number(value()?)? },
            "--cdp-max-http-message-size" => o.server.max_http_message_size = number(value()?)?,
            "--log-level" => {
                o.log_level = match value()?.as_str() {
                    "debug" => LogLevel::Debug,
                    "info" => LogLevel::Info,
                    "warn" => LogLevel::Warn,
                    "error" => LogLevel::Error,
                    "fatal" => LogLevel::Fatal,
                    other => return Err(format!("--log-level: unknown level '{other}'")),
                }
            }
            "--experimental-features" => match value()?.as_str() {
                v @ "cors" => o.experimental_features.push(v.to_owned()),
                other => return Err(format!("--experimental-features: unknown feature '{other}'")),
            },
            "--load-resources" => match value()?.as_str() {
                v @ ("stylesheet" | "iframe") => o.load_resources.push(v.to_owned()),
                other => return Err(format!("--load-resources: unsupported kind '{other}'")),
            },
            "--local-storage" => o.local_storage = Some(PathBuf::from(value()?)),
            "--static" => o.static_roots.push(parse_static_root(&value()?)?),
            "--static-fallback" => match value()?.as_str() {
                "spa" => o.static_spa_fallback = true,
                "network" => o.static_spa_fallback = false,
                other => return Err(format!("--static-fallback: '{other}' is not spa or network")),
            },
            "--proxy" => o.proxy = Some(value()?),
            "--proxy-bypass" => o.proxy_bypass = Some(value()?),
            "--prepare" => o.prepare.push(value()?),
            "--prepare-refill" => match value()?.as_str() {
                "quiet" => o.prepare_refill_after_close = false,
                "after-close" => o.prepare_refill_after_close = true,
                other => return Err(format!("--prepare-refill: '{other}' is not quiet or after-close")),
            },
            "--bytecode-cache" => o.bytecode_cache = Some(PathBuf::from(value()?)),
            "--fork" => o.fork = true,
            "--use-fake-device-for-media-stream" => o.fake_media_devices = true,
            "--spare-engine" => o.spare_engine = Some(parse_switch("--spare-engine", &value()?)?),
            "--engine-reuse" => o.engine_reuse = EngineReuse::parse("--engine-reuse", &value()?)?,
            "--render-prewarm" => o.render_prewarm = Some(parse_switch("--render-prewarm", &value()?)?),
            "--hyphen-digit-breaks" => o.hyphen_digit_breaks = parse_switch("--hyphen-digit-breaks", &value()?)?,
            "--navigation-rate-limit" => o.navigation_rate_limit = parse_switch("--navigation-rate-limit", &value()?)?,
            "--text-antialiasing" => o.text_antialiasing = parse_switch("--text-antialiasing", &value()?)?,
            "--scrollbars" => o.classic_scrollbars = parse_scrollbars("--scrollbars", &value()?)?,
            "--font" => o.fonts.push(PathBuf::from(value()?)),
            "--parent-pid" => o.parent_pid = Some(parse_pid(&value()?)?),
            "--template" => o.template = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    Ok(o)
}

/// Parses the `--local-storage` document: `{origin: {key: value}}`. String
/// values are stored as they are; any other JSON value is stored as its
/// serialized text (apps commonly keep JSON objects in localStorage).
pub fn parse_local_storage(text: &str) -> Result<pyro_webapi::StorageSeed, String> {
    let doc: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let Some(origins) = doc.as_object() else {
        return Err("top level must be an object keyed by origin".into());
    };
    let mut seed = Vec::with_capacity(origins.len());
    for (origin, entries) in origins {
        let Some(entries) = entries.as_object() else {
            return Err(format!("'{origin}': value must be an object of localStorage entries"));
        };
        let entries = entries
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (key.clone(), value)
            })
            .collect();
        seed.push((origin.clone(), entries));
    }
    pyro_webapi::StorageSeed::new(seed)
}

fn validate_proxy(options: &ServeOptions) -> Result<Option<pyro_net::ProxyConfig>, String> {
    if options.proxy.is_none() && options.proxy_bypass.is_some() {
        return Err("--proxy-bypass needs --proxy".into());
    }
    pyro_net::ProxyConfig::resolve(options.proxy.as_deref(), options.proxy_bypass.as_deref())
        .map_err(|e| format!("--proxy: {e}"))
}

fn validate_local_storage(options: &ServeOptions) -> Result<Option<pyro_webapi::StorageSeed>, String> {
    let Some(path) = &options.local_storage else { return Ok(None) };
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("--local-storage: cannot read {}: {e}", path.display()))?;
    let seed = parse_local_storage(&text).map_err(|e| format!("--local-storage: {}: {e}", path.display()))?;
    Ok(Some(seed))
}

fn validate_prepare_urls(urls: &[String]) -> Result<(), String> {
    for url in urls {
        pyro_net::Url::parse(url).map_err(|e| format!("--prepare: '{url}' is not an absolute URL ({e})"))?;
    }
    Ok(())
}

/// Summary of a validated fork-mode profile without retaining preloaded assets
/// or spawning the static preload thread in the server process.
#[derive(Debug, PartialEq, Eq)]
pub struct ForkProfileSummary {
    pub local_storage: Vec<(String, usize)>,
    pub static_files: Vec<(String, PathBuf)>,
    pub prepared: Vec<String>,
}

/// Validates `--local-storage`, `--static`, `--proxy`, `--proxy-bypass`, and
/// `--prepare` for the fork-mode server process without spawning
/// `pyro-static-preload` or keeping `StaticFiles`/`StorageSeed` in memory.
pub fn validate_fork_profile(options: &ServeOptions) -> Result<ForkProfileSummary, String> {
    let local_storage = validate_local_storage(options)?.map_or_else(Vec::new, |s| s.summary());
    let static_files = if options.static_roots.is_empty() {
        Vec::new()
    } else {
        pyro_net::StaticFiles::validate(&options.static_roots).map_err(|e| format!("--static: {e}"))?
    };
    let _ = validate_proxy(options)?;
    validate_prepare_urls(&options.prepare)?;
    Ok(ForkProfileSummary { local_storage, static_files, prepared: options.prepare.clone() })
}

/// The browser profile for `options`: reads and validates the preload files.
pub fn browser_profile(options: &ServeOptions) -> Result<BrowserProfile, String> {
    let mut profile = BrowserProfile::default();
    if let Some(seed) = validate_local_storage(options)? {
        profile.local_storage = seed;
    }
    if !options.static_roots.is_empty() {
        profile.net.static_files = pyro_net::StaticFiles::new(options.static_roots.clone())
            .map_err(|e| format!("--static: {e}"))?
            .with_spa_fallback(options.static_spa_fallback);
    }
    profile.net.proxy = validate_proxy(options)?;
    validate_prepare_urls(&options.prepare)?;
    for url in &options.prepare {
        profile.prepared.push(crate::target::PreparedProfile {
            url: url.clone(),
            init_scripts: Vec::new(),
            cookies: Vec::new(),
            viewport: None,
            pool: 1,
            refill_after_close: options.prepare_refill_after_close,
            setup: Vec::new(),
            base: None,
            user_agent: None,
            proxy_server: None,
            proxy_bypass_list: None,
            locale: None,
            timezone_id: None,
        });
    }
    Ok(profile)
}

/// Entry point for `pyro serve`.
pub fn serve_main(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        let _ = std::io::Write::write_all(&mut std::io::stdout().lock(), USAGE.as_bytes());
        return ExitCode::SUCCESS;
    }
    let options = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("pyro serve: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    pyro_browser::set_navigation_rate_limit(options.navigation_rate_limit);
    // Before any page exists, in the template process too: its forks keep it.
    pyro_webapi::set_fake_media_devices(options.fake_media_devices);
    // Before any renderer exists, in the template process too (it gets the
    // same arguments): every renderer takes the default when it is made.
    #[cfg(feature = "render")]
    pyro_render::set_hyphen_digit_breaks(options.hyphen_digit_breaks);
    #[cfg(feature = "render")]
    pyro_render::set_text_antialiasing(options.text_antialiasing);
    #[cfg(feature = "render")]
    pyro_render::set_classic_scrollbars(options.classic_scrollbars);
    // Read now, loaded at the first font use (in the template and its forks too).
    #[cfg(feature = "render")]
    for path in &options.fonts {
        if let Err(e) = pyro_render::add_font_file(path) {
            eprintln!("pyro serve: --font {}: {e}", path.display());
            return ExitCode::from(2);
        }
    }
    // Before any engine, and before the template is forked: it and its
    // forks use the same cache. Only the directory is looked at here.
    if let Some(dir) = &options.bytecode_cache {
        if let Err(e) = pyro_js::bytecode_cache::use_dir(dir) {
            eprintln!("pyro serve: --bytecode-cache {}: {e}", dir.display());
            return ExitCode::from(2);
        }
    }
    if let Some(socket) = &options.template {
        return crate::fork::template_main(&options, socket);
    }
    // The template first, while this process has one thread and no engine:
    // it is a fork of this process, and it starts (half of a fork-mode
    // start) while the server gets ready to listen.
    let template = if options.fork {
        if !crate::fork::supported() {
            eprintln!("pyro serve: --fork needs the patched JavaScriptCore (scripts/jsc/build.sh)");
            return ExitCode::from(2);
        }
        // SAFETY: nothing above starts a thread or JavaScriptCore.
        match unsafe { crate::fork::Template::spawn(&options) } {
            Ok(t) => Some(Arc::new(t)),
            Err(e) => {
                eprintln!("pyro serve: --fork: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    // Before anything that can take a while: the process may already be gone.
    if let Some(pid) = options.parent_pid {
        if let Err(e) = crate::lifetime::exit_with(pid, crate::fork::cleanup_for_exit) {
            eprintln!("pyro serve: --parent-pid: {e}");
            return ExitCode::FAILURE;
        }
    }
    enum StartupProfile {
        Fork(ForkProfileSummary),
        Direct(BrowserProfile),
    }
    let startup_profile = if template.is_some() {
        validate_fork_profile(&options).map(StartupProfile::Fork)
    } else {
        browser_profile(&options).map(StartupProfile::Direct)
    };
    let startup_profile = match startup_profile {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pyro serve: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(template) = &template {
        // Killed by a signal, the server still removes its templates' sockets.
        if let Err(e) = crate::lifetime::cleanup_on_signals(crate::fork::cleanup_for_exit) {
            eprintln!("pyro serve: --fork: {e}");
        }
        // The server listens while the template starts: the first connection
        // waits for it. A template that cannot start ends the server.
        let waiting = template.clone();
        let watch = std::thread::Builder::new().name("pyro-template-wait".into()).spawn(move || {
            crate::fork::remove_stale_sockets();
            if let Err(e) = waiting.wait_ready() {
                eprintln!("pyro serve: --fork: {e}");
                crate::fork::cleanup_for_exit();
                #[cfg(unix)]
                // SAFETY: ends the process without static destructors
                // while the server thread runs.
                unsafe { libc::_exit(1) };
                #[cfg(not(unix))]
                std::process::exit(1);
            }
        });
        if let Err(e) = watch {
            eprintln!("pyro serve: --fork: {e}");
            return ExitCode::FAILURE;
        }
    }
    if options.log_level <= LogLevel::Info {
        match &startup_profile {
            StartupProfile::Fork(summary) => {
                for (origin, count) in &summary.local_storage {
                    eprintln!("pyro: localStorage preload for {origin}: {count} entries");
                }
                for (origin, dir) in &summary.static_files {
                    eprintln!("pyro: serving {origin} from {}", dir.display());
                }
                for url in &summary.prepared {
                    eprintln!("pyro: preparing a page at {url} per connection");
                }
            }
            StartupProfile::Direct(profile) => {
                for (origin, count) in profile.local_storage.summary() {
                    eprintln!("pyro: localStorage preload for {origin}: {count} entries");
                }
                for (origin, dir) in profile.net.static_files.summary() {
                    eprintln!("pyro: serving {origin} from {}", dir.display());
                }
                for prepared in &profile.prepared {
                    eprintln!("pyro: preparing a page at {} per connection", prepared.url);
                }
            }
        }
    }
    // With --render-prewarm, fonts and the other process-wide render state
    // load on a background thread, so the first screenshot does not pay for
    // them. Not in fork mode: connections are served by forks of a separate
    // template process, which must not start threads before it forks.
    #[cfg(feature = "render")]
    if template.is_none() && options.render_prewarm() {
        let _ = pyro_render::prewarm();
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("pyro serve: cannot start I/O runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        let addr = SocketAddr::new(options.host, options.port);
        let profile = match startup_profile {
            StartupProfile::Fork(_) => {
                let template = template.expect("fork profile implies template");
                let server = Server::bind(addr, options.server.clone(), ForkPerConnection { template }).await?;
                if options.log_level <= LogLevel::Info {
                    #[cfg(unix)]
                    eprintln!("pyro: CDP server listening on ws://{}/ (fork mode)", server.local_addr()?);
                    #[cfg(not(unix))]
                    eprintln!("pyro: CDP server listening on ws://{}/ (fork mode, thread-emulated)", server.local_addr()?);
                }
                return server.run().await;
            }
            StartupProfile::Direct(profile) => profile,
        };
        let factory = if options.spare_engine() {
            ThreadPerConnection::with_spare_and_reuse(profile, options.engine_reuse)?
        } else {
            ThreadPerConnection::without_spare(profile).reuse(options.engine_reuse)
        };
        let server = Server::bind(addr, options.server.clone(), factory).await?;
        if options.log_level <= LogLevel::Info {
            eprintln!("pyro: CDP server listening on ws://{}/", server.local_addr()?);
        }
        server.run().await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pyro serve: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Starts one browser thread per upgraded connection. One thread with its
/// engine already created waits in `spare`; a connection takes it and a new
/// spare starts, so engine start (~8 ms) overlaps the client's own setup
/// instead of delaying its first command.
///
/// A connection that ends leaves its thread and engine to the next one
/// ([`Park`]).
#[derive(Default)]
pub struct ThreadPerConnection {
    next: AtomicU64,
    spare: std::sync::Mutex<Option<std::sync::mpsc::Sender<Assignment>>>,
    profile: Arc<BrowserProfile>,
    park: Arc<Park>,
}

/// How long a browser thread waits with its engine for another connection.
/// After it the thread ends and the engine goes: a server nobody connects
/// to holds no engine, as before its first connection.
const PARK_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A parked thread that no connection took for this long collects its
/// engine's heap and returns the allocators' free pages to the system. Not at once: a client that
/// reconnects right away (a test runner, one connection per test) would pay
/// for the purge and for the page faults after it at every connection.
const PARK_RELEASE_AFTER: std::time::Duration = std::time::Duration::from_millis(250);

/// For how long into its next connection a kept thread keeps the priority
/// of a new one ([`FreshStart`]).
const FRESH_START: std::time::Duration = std::time::Duration::from_millis(100);

/// A kept thread's standing with the scheduler, on macOS.
///
/// There a thread's priority falls with the processor time it has used, and
/// a new thread has used none. With more busy threads than processors, a
/// thread that serves one connection after another therefore waits longer
/// for a processor than the new threads that would have served them:
/// measured with a load average of 265 to 300 on 10 cores, connections
/// that open one page one after another took 26.5 to 43.2 ms on a kept
/// thread (mean; p90 49 to 165 ms) against 13.4 to 22.9 ms on new threads
/// (p90 22 to 46 ms), while using a fifth less processor time. With what
/// follows: 12.1 to 21.4 ms (p90 24 to 51 ms).
///
/// So a thread that is kept gives that up for the stretch in which a new
/// thread would have been new: from the end of its connection, through the
/// proof and the wait, to [`FRESH_START`] into the next connection. In it
/// the thread has a fixed priority, the one every thread starts with. After
/// it, and when no connection comes soon, the scheduler is back to counting
/// what the thread uses.
#[derive(Default)]
pub(crate) struct FreshStart {
    held: std::cell::Cell<bool>,
    until: std::cell::Cell<Option<std::time::Instant>>,
}

impl FreshStart {
    /// The thread's priority stops following its use of the processor.
    fn hold(&self) {
        self.until.set(None);
        if !self.held.get() && set_timeshare(false) {
            self.held.set(true);
        }
    }

    /// A connection starts on the thread: the stretch ends [`FRESH_START`]
    /// from now ([`FreshStart::tick`]).
    fn connection_started(&self) {
        if self.held.get() {
            self.until.set(Some(std::time::Instant::now() + FRESH_START));
        }
    }

    /// Ends the stretch when its time is over. Cheap when none is running.
    fn tick(&self) {
        if self.until.get().is_some_and(|until| std::time::Instant::now() >= until) {
            self.release();
        }
    }

    /// The thread's priority follows its use of the processor again.
    fn release(&self) {
        self.until.set(None);
        if self.held.replace(false) {
            set_timeshare(true);
        }
    }
}

/// Whether the scheduler lowers the calling thread's priority with the
/// processor time it uses (the default) or leaves it where it started.
/// `false` when that cannot be chosen.
#[cfg(target_os = "macos")]
fn set_timeshare(on: bool) -> bool {
    unsafe extern "C" {
        fn pthread_mach_thread_np(thread: libc::pthread_t) -> u32;
        fn thread_policy_set(thread: u32, flavor: u32, policy: *const i32, count: u32) -> i32;
    }
    const THREAD_EXTENDED_POLICY: u32 = 1;
    // `thread_extended_policy`: one boolean, `timeshare`.
    let policy = [i32::from(on)];
    // SAFETY: the calling thread's own port (no reference is taken), and a
    // policy of the one word the flavor has.
    unsafe {
        thread_policy_set(pthread_mach_thread_np(libc::pthread_self()), THREAD_EXTENDED_POLICY, policy.as_ptr(), 1) == 0
    }
}

#[cfg(not(target_os = "macos"))]
fn set_timeshare(_on: bool) -> bool {
    false
}

/// Requests `QOS_CLASS_USER_INTERACTIVE` on macOS so browser threads stay on
/// performance cores instead of being scheduled onto efficiency cores.
#[cfg(target_os = "macos")]
fn set_interactive_qos() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

#[cfg(not(target_os = "macos"))]
fn set_interactive_qos() {}

/// What a thread that may be kept does during its connection for the one
/// after it.
pub(crate) struct Handover<'a> {
    fresh: &'a FreshStart,
    /// Called once the connection is over for its client, before anything
    /// of it is torn down.
    ended: &'a dyn Fn(),
}

/// A thread's place in the [`Park`]: the ticket to give it up with, and
/// where the thread's next turn arrives.
type Place = (u64, std::sync::mpsc::Receiver<Turn>);

/// What starts a browser thread's next turn: where its connection will
/// come from, and whether that connection exists yet.
struct Turn {
    assignment: std::sync::mpsc::Receiver<Assignment>,
    /// No connection waits yet (`ThreadPerConnection::spawn_thread`).
    ahead: bool,
}

/// The one browser thread that waits, with its engine, for the next
/// connection after its own ended.
///
/// A connection's end drops everything the connection had on its thread: the
/// protocol state (sessions, targets, interception, emulation, bindings,
/// permissions), the browser with its pages, contexts and storage, the
/// event loop with its timers and tasks, the network client with its cookie
/// jar, cache and sockets, the worker threads. Two things outlive it: the
/// thread, whose per-thread state is then proven empty or reset
/// (`pyro_webapi::thread_state`, `pyro_browser::reset_thread`), and the
/// engine, the JavaScriptCore VM with the classes registered in it, which
/// `pyro_js::Engine::recycle` proves to hold nothing of a script. An engine
/// or a thread that fails its proof is dropped and the thread ends, as
/// every thread did before; so does one that finds the place taken.
///
/// The engine never leaves its thread: a VM entered from two threads in
/// turn is where JavaScriptCore's lock takes a new thread for its owner.
pub struct Park {
    mode: std::sync::Mutex<EngineReuse>,
    waiting: std::sync::Mutex<Option<(u64, std::sync::mpsc::Sender<Turn>)>>,
    next: AtomicU64,
    parked: AtomicU64,
    reused: AtomicU64,
    dropped: AtomicU64,
    expired: AtomicU64,
    /// Words of browser threads' stacks that named a closed page's realm when an engine was proven
    /// clean ([`Park::stack_words`]).
    stack_words: AtomicU64,
    refusal: std::sync::Mutex<Option<&'static str>>,
}

impl Default for Park {
    fn default() -> Self {
        Self {
            mode: std::sync::Mutex::new(EngineReuse::default()),
            waiting: std::sync::Mutex::new(None),
            next: AtomicU64::new(1),
            parked: AtomicU64::new(0),
            reused: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            expired: AtomicU64::new(0),
            stack_words: AtomicU64::new(0),
            refusal: std::sync::Mutex::new(None),
        }
    }
}

impl Park {
    fn mode(&self) -> EngineReuse {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What connections' ends have done with their engines so far.
    pub fn stats(&self) -> EngineReuseStats {
        EngineReuseStats {
            parked: self.parked.load(Ordering::Relaxed),
            reused: self.reused.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            expired: self.expired.load(Ordering::Relaxed),
        }
    }

    /// How many words of the stacks of the threads that proved an engine clean named the realm of a page
    /// of the connection before, summed over every proof. The proof runs from a frame that holds nothing
    /// of the connection, so this is 0; a conservative collector counts each such word as a reference.
    pub fn stack_words(&self) -> u64 {
        self.stack_words.load(Ordering::Relaxed)
    }

    /// Why the last engine that was not kept was dropped.
    pub fn last_refusal(&self) -> Option<&'static str> {
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a thread holds the place now: it waits with its engine, or
    /// is still proving it clean.
    pub fn occupied(&self) -> bool {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    fn refuse(&self, why: &'static str) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
        reuse_log(why);
    }

    /// Takes the place if it is free.
    fn enter(&self) -> Option<Place> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if waiting.is_some() {
            return None;
        }
        let ticket = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        *waiting = Some((ticket, tx));
        Some((ticket, rx))
    }

    /// Gives the place up. `false` when a connection took the thread
    /// meanwhile: its turn is on the way.
    fn leave(&self, ticket: u64) -> bool {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if waiting.as_ref().is_some_and(|(t, _)| *t == ticket) {
            *waiting = None;
            return true;
        }
        false
    }

    fn take(&self) -> Option<std::sync::mpsc::Sender<Turn>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).take().map(|(_, tx)| tx)
    }
}

/// Counts of what connections' ends did with their engines
/// ([`Park::stats`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineReuseStats {
    /// Threads left waiting, with or without an engine.
    pub parked: u64,
    /// Connections served by an engine an earlier connection left.
    pub reused: u64,
    /// Threads that ended with their connection: the engine or the thread
    /// was not proven clean, or the place was taken.
    pub dropped: u64,
    /// Threads that ended after waiting [`PARK_LIMIT`] for nothing.
    pub expired: u64,
}

/// `PYRO_ENGINE_REUSE_LOG=1`: one line on stderr per connection
/// end, saying what became of its engine (diagnostic).
fn reuse_log(what: &str) {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("PYRO_ENGINE_REUSE_LOG").is_ok_and(|v| v.trim() == "1"));
    if *ON {
        eprintln!("pyro: engine reuse: {what}");
    }
}

/// Proves this thread and `engine` clean after their connection ended and
/// everything else of it was dropped, resetting what is theirs to reset.
/// The engine first: its collection is what frees the wrappers that keep
/// closed pages' state alive.
fn scrub(engine: &pyro_js::Engine, workers_joined: bool, park: &Park) -> Result<(), &'static str> {
    if !workers_joined {
        return Err("a worker thread is still running");
    }
    let proof = engine.recycle(pyro_browser::clean_heap());
    park.stack_words.fetch_add(engine.last_proof_stack_words() as u64, Ordering::Relaxed);
    if let Err(why) = proof {
        // Rare by design (the proof runs from a frame that holds nothing of the connection): say what
        // holds the survivor, where it is.
        if let Some(detail) = engine.take_refusal_detail() {
            eprintln!("pyro: engine reuse refused: {why}: {detail}");
        }
        return Err(why);
    }
    scrub_thread(workers_joined)
}

/// The thread's part of [`scrub`], after the engine's or after the engine
/// was dropped.
fn scrub_thread(workers_joined: bool) -> Result<(), &'static str> {
    if !workers_joined {
        return Err("a worker thread is still running");
    }
    EngineHost::forget_thread_state();
    pyro_webapi::thread_state::reset_thread()?;
    // Rendering state: every page's document was forgotten when it closed;
    // the renderer still holds the font collection with the web fonts pages
    // registered, and the fetcher of the old client's network.
    #[cfg(feature = "render")]
    pyro_layout::release_thread();
    pyro_browser::reset_thread()
}

/// What a prepared browser thread needs to serve a connection.
struct Assignment {
    socket: std::net::TcpStream,
    /// Bytes read past the upgrade request.
    buffered: Vec<u8>,
    config: ServerConfig,
    /// Dropped when the thread ends, however it ends: releases the slot.
    finished: oneshot::Sender<()>,
}

impl ThreadPerConnection {
    /// A factory whose first spare thread starts creating its engine now, so
    /// the first connection (TOS uses one per process) finds it ready.
    pub fn with_spare(profile: BrowserProfile) -> std::io::Result<Self> {
        Self::with_spare_and_reuse(profile, EngineReuse::default())
    }

    /// [`Self::with_spare`], with [`Self::engine_reuse`] decided before the
    /// first thread starts.
    pub fn with_spare_and_reuse(profile: BrowserProfile, reuse: EngineReuse) -> std::io::Result<Self> {
        let factory = Self { profile: Arc::new(profile), ..Self::default() }.reuse(reuse);
        let spare = factory.spawn_thread(true)?;
        *factory.spare.lock().unwrap_or_else(|e| e.into_inner()) = Some(spare);
        Ok(factory)
    }

    /// A factory that starts each browser thread when its connection arrives:
    /// nothing runs, and no engine exists, while the server is idle.
    pub fn without_spare(profile: BrowserProfile) -> Self {
        Self { profile: Arc::new(profile), ..Self::default() }
    }

    /// Whether a connection's end leaves its thread and engine to the next
    /// connection (on unless turned off here).
    pub fn engine_reuse(self, on: bool) -> Self {
        self.reuse(if on { EngineReuse::default() } else { EngineReuse::Off })
    }

    /// What a connection's end leaves to the next connection.
    pub fn reuse(self, mode: EngineReuse) -> Self {
        *self.park.mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
        self
    }

    /// Where this factory's threads wait between connections: its counts.
    pub fn park(&self) -> Arc<Park> {
        self.park.clone()
    }

    /// A browser thread that serves a later connection: the one that waits
    /// with its engine ([`Park`]) if there is one, else a new thread, which
    /// creates its engine now. `ahead` says no connection waits for it yet:
    /// only then is the first page's realm built here too
    /// (`prepare_thread_with`).
    fn spawn_thread(&self, ahead: bool) -> std::io::Result<std::sync::mpsc::Sender<Assignment>> {
        let (tx, rx) = std::sync::mpsc::channel::<Assignment>();
        let mut turn = Turn { assignment: rx, ahead };
        if let Some(parked) = self.park.take() {
            match parked.send(turn) {
                Ok(()) => return Ok(tx),
                Err(unsent) => turn = unsent.0, // the thread is gone (it panicked)
            }
        }
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let profile = self.profile.clone();
        let park = self.park.clone();
        let builder = std::thread::Builder::new().name(format!("pyro-browser-{n}")).stack_size(BROWSER_STACK_BYTES);
        builder.spawn(move || browser_thread(&profile, &park, turn))?;
        Ok(tx)
    }

    /// The spare thread (started earlier) or a fresh one; then starts the next spare.
    fn claim(&self) -> std::io::Result<std::sync::mpsc::Sender<Assignment>> {
        let taken = self.spare.lock().unwrap_or_else(|e| e.into_inner()).take();
        // With a spare taken, the new thread is the next spare; without one
        // it serves this connection, which is already waiting.
        let next = self.spawn_thread(taken.is_some());
        match taken {
            Some(tx) => {
                if let Ok(next) = next {
                    *self.spare.lock().unwrap_or_else(|e| e.into_inner()) = Some(next);
                }
                Ok(tx)
            }
            None => next,
        }
    }
}

/// A new browser thread for a turn that the thread it was given to cannot
/// take: that thread or its engine failed its proof with the turn already
/// on the way.
fn respawn(profile: &Arc<BrowserProfile>, park: &Arc<Park>, turn: Turn) {
    let n = park.next.fetch_add(1, Ordering::Relaxed);
    let (profile, park) = (profile.clone(), park.clone());
    let builder = std::thread::Builder::new().name(format!("pyro-browser-r{n}")).stack_size(BROWSER_STACK_BYTES);
    // A thread that cannot start drops the turn, and the connection ends as
    // one whose thread ended before it.
    let _ = builder.spawn(move || browser_thread(&profile, &park, turn));
}

/// A browser thread's life: one connection after another, each with a new
/// browser around the thread's engine, for as long as the engine and the
/// thread come out of a connection provably clean and [`Park`] has room.
///
/// This function's own frame holds nothing of a connection: every value a
/// connection makes (the browser thread's event loop and browser, moved by
/// value several times, each copy 1.5 KB) lives in [`serve_turn`]'s frame,
/// which is gone when [`scrub`] runs. `Engine::recycle`'s proof collects
/// with a collector that reads this thread's stack conservatively, up to its
/// base, and a copy that stays in a live frame names the first page's realm
/// for as long as the frame lives: the proof then refused a clean engine
/// ("a global object survived") in every build whose frame happened to keep
/// such a copy in a slot nothing wrote again (what decides it is the layout
/// of the compiled frame, so it came and went with unrelated changes).
fn browser_thread(profile: &Arc<BrowserProfile>, park: &Arc<Park>, first: Turn) {
    set_interactive_qos();
    let mut turn = first;
    let mut engine: Option<pyro_js::Engine> = None;
    let fresh = FreshStart::default();
    let mut turns_taken = 0u32;
    loop {
        turns_taken += 1;
        let ahead = turn.ahead;
        if ahead {
            // No connection waits: what is prepared now is prepared at the
            // priority its use of the processor gives the thread.
            fresh.release();
        } else if turns_taken > 1 {
            fresh.hold();
        }
        if engine.is_some() {
            park.reused.fetch_add(1, Ordering::Relaxed);
        }
        // Where the browser leaves the engine when it is dropped.
        let mode = park.mode();
        let Some(ended) = serve_turn(profile, park, &fresh, mode, turn, engine.take()) else { return };
        let TurnEnd { left, workers_joined, early, before } = ended;
        // Gives up a place taken early; a connection that took the
        // thread meanwhile is served by a new one.
        let give_up = |place: Option<Place>| {
            if let Some((ticket, turns)) = place {
                if !park.leave(ticket) {
                    if let Ok(turn) = turns.recv() {
                        respawn(profile, park, turn);
                    }
                }
            }
        };
        let Some(left) = left else {
            release_if_grown(before);
            give_up(early.flatten());
            return;
        };
        let keep = match mode {
            EngineReuse::Always => true,
            EngineReuse::On => left.untouched(),
            EngineReuse::Thread | EngineReuse::Off => false,
        };
        if !keep && mode == EngineReuse::On {
            // A thread that ran pages is not kept (`EngineReuse::On`).
            drop(left);
            release_if_grown(before);
            park.refuse("the engine was used");
            return;
        }
        // The place first, the proof after: a connection that arrives
        // during the proof takes this thread and starts when the proof
        // is done, instead of making a thread and an engine of its own;
        // and a thread that finds the place taken proves nothing.
        let place = early.unwrap_or_else(|| {
            fresh.hold();
            park.enter()
        });
        let Some(place) = place else {
            drop(left);
            release_if_grown(before);
            park.refuse("another engine already waits");
            return;
        };
        let verdict = if keep {
            match scrub(&left, workers_joined, park) {
                Ok(()) => Ok(Some(left)),
                Err(why) => {
                    drop(left);
                    Err(why)
                }
            }
        } else {
            // The engine goes; what its wrappers held goes with it.
            drop(left);
            scrub_thread(workers_joined).map(|()| None)
        };
        let (ticket, turns) = match verdict {
            Ok(kept) => {
                if kept.is_none() {
                    release_if_grown(before);
                }
                engine = kept;
                place
            }
            Err(why) => {
                release_if_grown(before);
                give_up(Some(place));
                park.refuse(why);
                return;
            }
        };
        park.parked.fetch_add(1, Ordering::Relaxed);
        reuse_log("parked");
        let waited = turns.recv_timeout(PARK_RELEASE_AFTER).or_else(|_| {
            // Collects, and returns the free pages of JavaScriptCore's
            // allocator and of the process's to the system.
            fresh.release();
            if let Some(engine) = &engine {
                engine.settle_idle();
            }
            turns.recv_timeout(PARK_LIMIT.saturating_sub(PARK_RELEASE_AFTER))
        });
        turn = match waited {
            Ok(turn) => turn,
            Err(_) => {
                if park.leave(ticket) {
                    park.expired.fetch_add(1, Ordering::Relaxed);
                    reuse_log("expired");
                    return;
                }
                // Taken at the last moment: the turn was or is being sent.
                let Ok(turn) = turns.recv() else { return };
                turn
            }
        };
    }
}

/// What a connection leaves for [`browser_thread`] to decide about.
struct TurnEnd {
    /// The engine, left by the connection's browser when it was dropped.
    left: Option<pyro_js::Engine>,
    workers_joined: bool,
    /// The place in the [`Park`] taken when the client was done, if it was
    /// (`None`: not asked yet).
    early: Option<Option<Place>>,
    /// The process footprint when the connection started.
    before: Option<u64>,
}

/// One connection, from its thread's preparation to the end of its teardown:
/// `None` when no connection ever claims the thread. Not inlined, and it
/// returns only [`TurnEnd`]: the caller proves the engine clean after this
/// frame, and every copy of the connection's values in it, is gone.
#[inline(never)]
fn serve_turn(
    profile: &Arc<BrowserProfile>,
    park: &Arc<Park>,
    fresh: &FreshStart,
    mode: EngineReuse,
    turn: Turn,
    engine: Option<pyro_js::Engine>,
) -> Option<TurnEnd> {
    let Turn { assignment: rx, ahead } = turn;
    let left = (mode != EngineReuse::Off).then(pyro_browser::EngineSlot::default);
    let mut prepared = EngineHost::prepare_thread_around(profile, ahead, engine).map(|mut thread| {
        if let Some(left) = &left {
            thread.return_engine(left.clone());
        }
        let prebooted = EngineHost::preboot(&mut thread, &profile.prepared);
        // On the heap from here on: `BrowserThread` is 1.5 KB (the browser thread's loop and browser), and a
        // by-value move of it, each a copy in some frame, is the residue the proof must not meet.
        (Box::new(thread), prebooted)
    });
    // Prepared pages boot while no connection exists yet; a
    // connection arriving mid-boot takes the thread at the next task.
    let claimed = RefCell::new(None);
    if let Ok((thread, prebooted)) = &mut prepared {
        if !prebooted.is_empty() {
            let deadline = std::time::Instant::now() + PREBOOT_LIMIT;
            let outcome = thread.run_until(Some(deadline), |_| {
                if claimed.borrow().is_none() {
                    if let Ok(a) = rx.try_recv() {
                        *claimed.borrow_mut() = Some(a);
                    }
                }
                claimed.borrow().is_some()
            });
            // Booted with nobody waiting: shrink to the live size now.
            if matches!(outcome, RunOutcome::Idle | RunOutcome::TimedOut) {
                thread.browser.engine.settle();
            }
        }
    }
    // No connection ever claims this thread when the sender is dropped.
    let a = match claimed.into_inner() {
        Some(a) => a,
        None => rx.recv().ok()?,
    };
    let finished = a.finished;
    let before = pyro_js::process_footprint();
    fresh.connection_started();
    // The place is taken the moment the client is done, where the
    // engine is kept whatever ran in it: a client that connects again
    // at once then finds this thread, and its connection starts when
    // the teardown and the proof are done, instead of on a new
    // thread with a new engine.
    let early: RefCell<Option<Option<Place>>> = RefCell::new(None);
    let ended = || {
        if mode == EngineReuse::Always {
            fresh.hold();
            *early.borrow_mut() = Some(park.enter());
        }
    };
    let handover = Handover { fresh, ended: &ended };
    let workers_joined = run_browser_thread(prepared, profile, a.socket, &a.buffered, a.config, Some(&handover));
    // The connection is over for its client and for the server's
    // count: what follows delays only a connection that takes this
    // thread's place in the park while it is still proving itself.
    drop(finished);
    let left = left.and_then(|left| left.borrow_mut().take());
    Some(TurnEnd { left, workers_joined, early: early.into_inner(), before })
}

impl SessionFactory for ThreadPerConnection {
    fn start(&self, _peer: SocketAddr) -> std::io::Result<SessionChannels> {
        Err(std::io::Error::other("ThreadPerConnection serves the upgraded socket itself (start_owned)"))
    }

    fn owns_sockets(&self) -> bool {
        true
    }

    fn start_owned(
        &self,
        _peer: SocketAddr,
        _path: &str,
        socket: std::net::TcpStream,
        buffered: Vec<u8>,
        config: &ServerConfig,
    ) -> Option<std::io::Result<oneshot::Receiver<()>>> {
        let (finished_tx, finished_rx) = oneshot::channel::<()>();
        let thread = match self.claim() {
            Ok(thread) => thread,
            Err(e) => return Some(Err(e)),
        };
        // `finished_tx` travels with the assignment and drops when the thread
        // ends, however it ends: that releases the connection slot.
        let assignment = Assignment { socket, buffered, config: config.clone(), finished: finished_tx };
        if thread.send(assignment).is_err() {
            return Some(Err(std::io::Error::other("browser thread ended before the connection started")));
        }
        Some(Ok(finished_rx))
    }
}

/// `serve --fork`: every upgraded connection goes to a fork of the template.
pub struct ForkPerConnection {
    template: Arc<crate::fork::Template>,
}

impl SessionFactory for ForkPerConnection {
    fn start(&self, _peer: SocketAddr) -> std::io::Result<SessionChannels> {
        Err(std::io::Error::other("ForkPerConnection serves the upgraded socket itself (start_owned)"))
    }

    fn owns_sockets(&self) -> bool {
        true
    }

    fn start_owned(
        &self,
        _peer: SocketAddr,
        path: &str,
        socket: std::net::TcpStream,
        buffered: Vec<u8>,
        _config: &ServerConfig,
    ) -> Option<std::io::Result<oneshot::Receiver<()>>> {
        // `ws://host/?profile=N` asks for a fork of that profile's snapshot.
        let profile = path
            .split_once('?')
            .and_then(|(_, query)| query.split('&').find_map(|kv| kv.strip_prefix("profile=")))
            .and_then(|v| v.parse().ok());
        Some(self.template.connect(socket, buffered, profile))
    }
}

/// Replies to pipelined commands are written at least every this many commands.
const FLUSH_EVERY: usize = 16;

/// Serves one connection on this (browser) thread until it ends: the
/// connection's socket is read and written here (see [`crate::conn`]).
pub(crate) fn run_browser_thread(
    prepared: Result<(Box<pyro_browser::BrowserThread>, Vec<crate::engine::Prebooted>), crate::msg::CdpError>,
    profile: &BrowserProfile,
    socket: std::net::TcpStream,
    buffered: &[u8],
    config: ServerConfig,
    handover: Option<&Handover<'_>>,
) -> bool {
    let (outbox, outbound) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
    let host = match prepared.and_then(|(t, prebooted)| {
        let mut host = EngineHost::with_thread(*t, outbox.clone(), EngineHost::body_budget())?;
        host.adopt_prebooted(prebooted);
        Ok(host)
    }) {
        Ok(host) => host,
        Err(e) => {
            eprintln!("pyro: {}", e.message);
            drop(outbox);
            if let Ok(conn) = Conn::new(socket, buffered, outbound, config) {
                conn.finish(); // a normal close, as when a session ends
            }
            return true;
        }
    };
    let browser = Browser::with_prepared(host, profile.prepared.clone());
    serve_browser(browser, outbox, outbound, socket, buffered, config, AfterServe::TearDown, handover)
}

/// What a connection's end leaves to do in the process that served it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterServe {
    /// The process lives on: every page is closed and its memory released.
    TearDown,
    /// The process exits right after (a forked connection's): its pages
    /// unload as when a tab closes, the connection closes cleanly, and the
    /// rest (disposing realms, collecting, dropping the engine) is left to
    /// the exit. The browser is leaked.
    Exit,
}

/// A connection's thread returns the free memory its engine leaves behind
/// when the process ends up this much larger than the connection found it
/// (`release_if_grown`).
const THREAD_END_RELEASE_GROWTH: u64 = 8 << 20;

/// For a browser thread whose connection ended and whose engine is gone
/// (not kept for the next connection): returns what the engine and its
/// pages left free, when the process grew by `THREAD_END_RELEASE_GROWTH`
/// since `before`. Nobody else returns it (the heap's pages of an exited
/// thread are purged only when another one collects). Measured after a run
/// of five SPA loads, the server idle again: 118 MB resident (64 MB
/// footprint) without this call, 83 MB (29 MB) with it. Only for a
/// connection that left the process larger: the release is 1.9M
/// instructions, half of what a connection that opens nothing costs. Where
/// the footprint cannot be read (not macOS) nothing is released, as before:
/// releasing at every connection's end is that cost with no measurement of
/// what it returns there. An engine that is kept releases while parked
/// (`Engine::settle_idle`).
fn release_if_grown(before: Option<u64>) {
    let grown = match (before, pyro_js::process_footprint()) {
        (Some(before), Some(after)) => after.saturating_sub(before) >= THREAD_END_RELEASE_GROWTH,
        _ => false,
    };
    if grown {
        pyro_js::release_thread_memory();
    }
}

/// Serves one connection with protocol state that already exists: `browser`
/// writes to `outbox`, whose frames `outbound` carries to the socket.
/// Whether every worker thread of its pages has ended (`TearDown` only;
/// `false` when one outlasted the wait for it).
pub(crate) fn serve_browser(
    mut browser: Browser<EngineHost>,
    outbox: Outbox,
    outbound: crate::outbox::OutboundRx,
    socket: std::net::TcpStream,
    buffered: &[u8],
    config: ServerConfig,
    after: AfterServe,
    handover: Option<&Handover<'_>>,
) -> bool {
    let conn = match Conn::new(socket, buffered, outbound, config) {
        Ok(conn) => conn,
        Err(e) => {
            eprintln!("pyro: CDP connection: {e}");
            return true;
        }
    };
    // Network threads that exceed the budget wake this loop to close (1008).
    let handle = browser.host().thread.handle();
    outbox.set_waker(Box::new(move || {
        let _ = handle.post(|_| {});
    }));
    let conn = Rc::new(RefCell::new(conn));
    browser.host_mut().thread.event_loop.watch_fd(Some(conn.borrow().watch()));
    // While JavaScript runs nothing else reads the socket: the watchdog asks
    // the connection whether the client left (or stalled, or cancelled the
    // run whose script it is) and stops the script.
    // It also answers the runs whose step timed out meanwhile: a step never
    // outlives its timeout because page JavaScript holds the thread.
    let check = conn.clone();
    let running = browser.host().running_command();
    let early = outbox.clone();
    browser.host().thread.browser.engine.set_interrupt_check(Some(Rc::new(move || {
        for (session, id, message) in running.expired(std::time::Instant::now()) {
            early.push(crate::msg::error_frame(Some(id), &crate::msg::CdpError::server(message), Some(&session)));
        }
        check.try_borrow_mut().is_ok_and(|mut c| c.check_during_script(&running))
    })));
    // A JavaScript dialog suspends its script while this connection is
    // served by a nested read loop until a session answers it (engine/dialog.rs).
    let paused = conn.clone();
    browser.host().set_dialog_pump(Some(Rc::new(move |take: &mut dyn FnMut(&str) -> crate::engine::PumpStep| {
        paused.try_borrow_mut().is_ok_and(|mut c| c.pause(take))
    })));

    let mut sink = outbox;
    let mut inbox: VecDeque<Inbound> = VecDeque::new();
    let closed = |inbox: &VecDeque<Inbound>| matches!(inbox.back(), Some(Inbound::Closed));
    // When the last command that was not a prepared-page status query
    // arrived.
    let mut quiet_since = std::time::Instant::now();
    // Watches for this thread going quiet with pages open (no command and
    // next to no CPU for a second): the VM is then collected if the process
    // grew since it last was (`Engine::settle_if_grown`).
    let mut idle = pyro_runtime::IdleWatch::new();
    // When a driver command was last seen parked on its page.
    let mut parked_at: Option<std::time::Instant> = None;
    'serve: loop {
        // A prepared page was taken: boot its replacement once no page is
        // open (the test closed its page), else only after a quiet moment
        // with no command, so a running test is not delayed. Loaded
        // prepared pages are settled at the same moments.
        let refill = browser.needs_refill();
        let quiet_at = (refill || browser.needs_settle()).then(|| {
            if refill && browser.no_open_pages() {
                quiet_since
            } else {
                quiet_since + REFILL_QUIET
            }
        });
        if quiet_at.is_some_and(|at| std::time::Instant::now() >= at) && inbox.is_empty() {
            browser.settle_prepared();
            browser.refill_prepared();
            continue;
        }
        // A driver command parked on its page (an `Pyro.run` between steps) is
        // the client waiting for the page, not a quiet client: no release is
        // due while one is, and the quiet moment starts at its reply. Counted
        // from the command's arrival, every run of over a second after a
        // reload ran the full collection the reload left pending in the
        // middle of the test, and one of over five dropped the page's
        // compiled code.
        let parked = browser.host().driver_parked();
        let idle_since = parked_at.map_or(quiet_since, |at| at.max(quiet_since));
        let engine = &browser.host().thread.browser.engine;
        // A closed context's service worker has ended: what it kept alive
        // on this thread is collectable only now, so its end counts as a
        // close. Measured closing a context whose page a service worker
        // controlled: 182 MB before this collection, 85 MB after; the one
        // inside the close itself had freed 71 of 317 MB. A worker that a
        // live page ended is not reported (`pyro_webapi::worker_ended`).
        if pyro_webapi::take_worker_ended() {
            engine.release_closed();
        }
        let code_at = (!parked && engine.code_release_pending()).then(|| idle_since + CODE_QUIET);
        let release_at = (!parked && engine.release_pending()).then(|| idle_since + RELEASE_QUIET).or(code_at);
        if release_at.is_some_and(|at| std::time::Instant::now() >= at) && inbox.is_empty() {
            if code_at.is_some_and(|at| std::time::Instant::now() >= at) {
                engine.settle_idle();
            } else {
                engine.settle();
            }
            continue;
        }
        // After the collections a close left pending: they settle the same
        // VM, and this one then finds no growth. Not while a driver command
        // is parked: the client is waiting for the page, not quiet.
        let idle_at = if parked { None } else { idle.deadline() };
        if idle_at.is_some_and(|at| std::time::Instant::now() >= at) && inbox.is_empty() {
            if idle.quiet(std::time::Instant::now()) && !engine.release_pending() {
                engine.settle_if_grown();
            }
            continue;
        }
        let quiet_at = [quiet_at, release_at, idle_at].into_iter().flatten().min();
        let deadline = match (conn.borrow().next_deadline(), quiet_at) {
            (Some(d), Some(q)) => Some(d.min(q)),
            (d, q) => d.or(q),
        };
        if let Some(handover) = handover {
            handover.fresh.tick();
        }
        let outcome = browser.host_mut().run_until_work(deadline, || {
            conn.borrow_mut().service(&mut inbox);
            !inbox.is_empty() || pyro_webapi::worker_ended()
        });
        if inbox.is_empty() || browser.host().has_pending_flush_work() {
            browser.host_mut().flush();
            if parked {
                let now = std::time::Instant::now();
                parked_at = Some(now);
                idle.note_work(now);
            }
            browser.adopt_popups(&mut sink);
            conn.borrow_mut().flush(&mut inbox);
        } else if parked {
            let now = std::time::Instant::now();
            parked_at = Some(now);
            idle.note_work(now);
        }
        if closed(&inbox) || (matches!(outcome, RunOutcome::Idle | RunOutcome::Stopped) && inbox.is_empty()) {
            break; // queued commands of a closed connection are not run
        }
        let mut unflushed = 0;
        while let Some(message) = inbox.pop_front() {
            match message {
                Inbound::Text(text) => {
                    pyro_browser::note_client_activity();
                    let received = std::time::Instant::now();
                    let handle = crate::perf::span("cdp.handle_text");
                    browser.handle_text(&text, &mut sink);
                    drop(handle);
                    // Polling the pool's status is not test activity. The
                    // parsed method says so (no scan of the message text).
                    if !browser.last_was_pool_poll() {
                        quiet_since = received;
                        idle.note_work(received);
                    }
                    let flush = crate::perf::span("host.flush");
                    browser.host_mut().flush();
                    drop(flush);
                    browser.adopt_popups(&mut sink);
                    // With more commands already decoded (a pipelining client),
                    // their replies go out together in one write.
                    unflushed += 1;
                    if inbox.is_empty() || unflushed >= FLUSH_EVERY {
                        unflushed = 0;
                        conn.borrow_mut().flush(&mut inbox);
                    }
                    if closed(&inbox) {
                        break 'serve;
                    }
                }
                Inbound::Closed => break 'serve,
            }
        }
        if conn.borrow().ended() {
            break;
        }
    }
    if crate::fork_stats::init() {
        crate::fork_stats::child_modules(browser.host().thread.browser.engine.module_precompile_stats());
    }
    crate::fork_stats::mark("served");
    if let Some(handover) = handover {
        (handover.ended)();
    }
    browser.host().thread.browser.engine.set_interrupt_check(None);
    browser.host().set_dialog_pump(None);
    browser.host_mut().thread.event_loop.watch_fd(None);
    if after == AfterServe::Exit {
        browser.host().thread.browser.engine.skip_release_until_exit();
        browser.shutdown_for_exit();
    } else {
        browser.shutdown();
    }
    let mut workers_joined = true;
    if after == AfterServe::TearDown {
        browser.host_mut().close_all();
        workers_joined = pyro_webapi::join_stopped(std::time::Duration::from_secs(1));
    }
    drop(sink);
    match Rc::try_unwrap(conn) {
        Ok(conn) => conn.into_inner().finish(),
        Err(_) => debug_assert!(false, "connection still shared at teardown"),
    }
    crate::fork_stats::mark("closed");
    if after == AfterServe::Exit {
        std::mem::forget(browser);
    }
    workers_joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_reuse_flag() {
        assert_eq!(parse_args(&[]).unwrap().engine_reuse, EngineReuse::Always);
        let with = |value: &str| parse_args(&["--engine-reuse".to_owned(), value.to_owned()]);
        assert_eq!(with("off").unwrap().engine_reuse, EngineReuse::Off);
        assert_eq!(with("on").unwrap().engine_reuse, EngineReuse::On);
        assert_eq!(with("thread").unwrap().engine_reuse, EngineReuse::Thread);
        assert_eq!(with("always").unwrap().engine_reuse, EngineReuse::Always);
        assert!(with("sometimes").is_err());
        assert!(parse_args(&["--engine-reuse".to_owned()]).is_err());
    }

    #[test]
    fn local_storage_flag_and_document() {
        let o = parse_args(&["--local-storage".to_owned(), "seed.json".to_owned()]).unwrap();
        assert_eq!(o.local_storage, Some(PathBuf::from("seed.json")));
        assert!(parse_args(&["--local-storage".to_owned()]).is_err());

        let seed = parse_local_storage(
            r#"{"http://localhost:3000/": {"token": "abc", "settings": {"theme": "dark"}, "n": 1},
                "http://api.test": {}}"#,
        )
        .unwrap();
        let mut summary = seed.summary();
        summary.sort();
        assert_eq!(summary, vec![("http://api.test".to_string(), 0), ("http://localhost:3000".to_string(), 3)]);
        let ns = pyro_webapi::StorageNamespace::seeded(&seed);
        assert_eq!(ns.get("http://localhost:3000", "settings").as_deref(), Some(r#"{"theme":"dark"}"#));
        assert_eq!(ns.get("http://localhost:3000", "n").as_deref(), Some("1"));

        assert!(parse_local_storage("[]").is_err());
        assert!(parse_local_storage(r#"{"http://a.test": "x"}"#).is_err());
        assert!(parse_local_storage(r#"{"data:text/html,x": {}}"#).is_err());
        assert!(parse_local_storage("{").is_err());

        let missing =
            ServeOptions { local_storage: Some(PathBuf::from("/nonexistent/seed.json")), ..Default::default() };
        assert!(browser_profile(&missing).is_err());
        assert!(browser_profile(&ServeOptions { local_storage: None, ..Default::default() })
            .unwrap()
            .local_storage
            .is_empty());
    }

    #[test]
    fn scrollbars_flag() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        if std::env::var_os(SCROLLBARS_ENV).is_none() {
            assert!(!args(&[]).unwrap().classic_scrollbars);
        }
        assert!(args(&["--scrollbars", "classic"]).unwrap().classic_scrollbars);
        assert!(!args(&["--scrollbars", "overlay"]).unwrap().classic_scrollbars);
        assert!(args(&["--scrollbars", "thin"]).is_err());
        assert!(args(&["--scrollbars"]).is_err());
    }

    #[test]
    fn hyphen_digit_breaks_flag() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        if std::env::var_os(HYPHEN_DIGIT_BREAKS_ENV).is_none() {
            assert!(!args(&[]).unwrap().hyphen_digit_breaks);
        }
        assert!(args(&["--hyphen-digit-breaks", "on"]).unwrap().hyphen_digit_breaks);
        assert!(!args(&["--hyphen-digit-breaks", "off"]).unwrap().hyphen_digit_breaks);
        assert!(args(&["--hyphen-digit-breaks", "maybe"]).is_err());
        assert!(args(&["--hyphen-digit-breaks"]).is_err());
    }

    #[test]
    fn navigation_rate_limit_flag() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        if std::env::var_os(NAVIGATION_RATE_LIMIT_ENV).is_none() {
            assert!(args(&[]).unwrap().navigation_rate_limit);
        }
        assert!(!args(&["--navigation-rate-limit", "off"]).unwrap().navigation_rate_limit);
        assert!(args(&["--navigation-rate-limit", "on"]).unwrap().navigation_rate_limit);
        assert!(args(&["--navigation-rate-limit", "maybe"]).is_err());
    }

    #[test]
    fn text_antialiasing_flag() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        if std::env::var_os(TEXT_ANTIALIASING_ENV).is_none() {
            assert!(args(&[]).unwrap().text_antialiasing);
        }
        assert!(!args(&["--text-antialiasing", "off"]).unwrap().text_antialiasing);
        assert!(args(&["--text-antialiasing", "on"]).unwrap().text_antialiasing);
        assert!(args(&["--text-antialiasing", "maybe"]).is_err());
        assert!(args(&["--text-antialiasing"]).is_err());
    }

    #[test]
    fn font_flag() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        if std::env::var_os(FONTS_ENV).is_none() {
            assert!(args(&[]).unwrap().fonts.is_empty());
        }
        let fonts = args(&["--font", "/a/Ahem.ttf", "--font", "b.otf"]).unwrap().fonts;
        assert!(fonts.ends_with(&[PathBuf::from("/a/Ahem.ttf"), PathBuf::from("b.otf")]));
        assert!(args(&["--font"]).is_err());
    }

    #[test]
    fn bytecode_cache_flag() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        // Off unless a directory is given.
        if std::env::var_os(pyro_js::bytecode_cache::DIR_ENV).is_none() {
            assert_eq!(args(&[]).unwrap().bytecode_cache, None);
        }
        assert_eq!(args(&["--bytecode-cache", "/tmp/c"]).unwrap().bytecode_cache, Some(PathBuf::from("/tmp/c")));
        assert!(args(&["--bytecode-cache"]).is_err());
    }

    #[test]
    fn prepare_refill_flag() {
        let o = parse_args(&["--prepare".to_owned(), "http://a.test/".to_owned()]).unwrap();
        assert!(!o.prepare_refill_after_close);
        let profile = browser_profile(&o).unwrap();
        assert!(!profile.prepared[0].refill_after_close);
        let o = parse_args(&[
            "--prepare-refill".to_owned(),
            "after-close".to_owned(),
            "--prepare".to_owned(),
            "http://a.test/".to_owned(),
        ])
        .unwrap();
        assert!(browser_profile(&o).unwrap().prepared[0].refill_after_close);
        assert!(parse_args(&["--prepare-refill".to_owned(), "later".to_owned()]).is_err());
        let proxy = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            browser_profile(&parse_args(&args).unwrap()).map(|p| p.net.proxy.is_some())
        };
        assert_eq!(proxy(&[]), Ok(false));
        assert_eq!(proxy(&["--proxy", "http://127.0.0.1:3128", "--proxy-bypass", "<-loopback>,*.test"]), Ok(true));
        assert!(proxy(&["--proxy", "socks5://127.0.0.1:1080"]).unwrap_err().contains("SOCKS"));
        assert!(proxy(&["--proxy-bypass", "*.test"]).is_err());
        assert!(parse_args(&["--prepare".to_owned(), "/relative".to_owned()]).is_ok());
        assert!(browser_profile(&parse_args(&["--prepare".to_owned(), "/relative".to_owned()]).unwrap()).is_err());
    }

    #[test]
    fn static_flag() {
        let o = parse_args(&["--static".to_owned(), "http://localhost:3000=/tmp/dist".to_owned()]).unwrap();
        assert_eq!(o.static_roots, vec![("http://localhost:3000".to_string(), PathBuf::from("/tmp/dist"))]);
        let o = parse_args(&[
            "--static".to_owned(),
            "http://a.test=/a".to_owned(),
            "--static".to_owned(),
            " http://b.test:8080/ = /b/with=equals ".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            o.static_roots,
            vec![
                ("http://a.test".to_string(), PathBuf::from("/a")),
                ("http://b.test:8080/".to_string(), PathBuf::from("/b/with=equals"))
            ]
        );
        assert!(parse_args(&["--static".to_owned(), "http://a.test".to_owned()]).is_err());
        assert!(parse_args(&["--static".to_owned(), "=/dir".to_owned()]).is_err());
        assert!(parse_args(&["--static".to_owned()]).is_err());

        let dir = std::env::temp_dir();
        let o = ServeOptions { static_roots: vec![("http://a.test".into(), dir.clone())], ..Default::default() };
        assert_eq!(
            browser_profile(&o).unwrap().net.static_files.summary(),
            vec![("http://a.test".to_string(), dir.clone())]
        );
        let o = ServeOptions {
            static_roots: vec![("http://a.test".into(), dir.join("no-such-dir"))],
            ..Default::default()
        };
        assert!(browser_profile(&o).is_err());
        assert!(validate_fork_profile(&o).is_err());

        let o = ServeOptions {
            static_roots: vec![("http://a.test".into(), dir.clone())],
            prepare: vec!["http://a.test/".into()],
            proxy: Some("http://127.0.0.1:3128".into()),
            proxy_bypass: Some("*.test".into()),
            ..Default::default()
        };
        assert_eq!(
            validate_fork_profile(&o).unwrap(),
            ForkProfileSummary {
                local_storage: Vec::new(),
                static_files: vec![("http://a.test".to_string(), dir)],
                prepared: vec!["http://a.test/".to_string()],
            }
        );
        let bad_prepare = ServeOptions { prepare: vec!["/relative".into()], ..Default::default() };
        assert!(validate_fork_profile(&bad_prepare).is_err());
        let bad_bypass = ServeOptions { proxy_bypass: Some("*.test".into()), ..Default::default() };
        assert!(validate_fork_profile(&bad_bypass).is_err());
    }
}

#[cfg(test)]
mod static_fallback_tests {
    use super::*;

    #[test]
    fn static_fallback_cli_preserves_spa_default_and_configures_network_misses() {
        let dir = std::env::temp_dir().join(format!("pyro-static-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<p>SPA").unwrap();
        let base = vec!["--static".to_owned(), format!("http://overlay.test={}", dir.display())];
        let spa = parse_args(&base).unwrap();
        assert!(spa.static_spa_fallback);
        let mut args = base;
        args.extend(["--static-fallback".to_owned(), "network".to_owned()]);
        let network = parse_args(&args).unwrap();
        assert!(!network.static_spa_fallback);
        let missing = pyro_net::Url::parse("http://overlay.test/api/media/proof?signature=value").unwrap();
        assert!(browser_profile(&spa).unwrap().net.static_files.lookup(&missing, true).unwrap().spa_fallback);
        assert!(browser_profile(&network).unwrap().net.static_files.lookup(&missing, true).is_none());
        assert!(parse_args(&["--static-fallback".into(), "unknown".into()]).is_err());
        assert!(parse_args(&["--static-fallback".into()]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
