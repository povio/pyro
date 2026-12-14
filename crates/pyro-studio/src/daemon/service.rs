//! Running `space-daemon` as a per-user macOS service: `install`, `uninstall`, `status`, `code`,
//! and the native pairing dialog. Everything that touches the system (`launchctl`, `osascript`) goes
//! through a small trait or closure, so tests run against temp directories and fakes.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const LABEL: &str = "com.povio.pyro-space";
pub const DEFAULT_PORT: u16 = 47600;
/// File in the data dir with the current pairing code (0600). The `code` subcommand reads it.
pub const CODE_FILE: &str = "pairing-code";

pub fn default_data_dir() -> PathBuf {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".pyro-space")).unwrap_or_else(|| ".".into())
}

pub fn default_launch_agents_dir() -> PathBuf {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/LaunchAgents")).unwrap_or_else(|| ".".into())
}

// ---------------------------------------------------------------- pairing code file

pub fn write_code_file(dir: &Path, code: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::create_dir_all(dir);
    let tmp = dir.join(format!("{CODE_FILE}.tmp"));
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp) {
        if f.write_all(code.as_bytes()).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join(CODE_FILE));
        }
    }
}

pub fn remove_code_file(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(CODE_FILE));
}

/// The pairing code of the service that runs on `data_dir`, or why there is none.
pub fn read_code(dir: &Path) -> Result<String, String> {
    let running = daemon_pid(dir).is_some_and(pid_alive);
    match std::fs::read_to_string(dir.join(CODE_FILE)) {
        Ok(c) if running && !c.trim().is_empty() => Ok(c.trim().to_string()),
        _ => Err(format!("The service is not running on {} (no pairing code). Start it, or run `space-daemon status`.", dir.display())),
    }
}

fn daemon_pid(dir: &Path) -> Option<i32> {
    let t = std::fs::read_to_string(dir.join("daemon.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&t).ok()?;
    v["pid"].as_i64().map(|p| p as i32)
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

// ---------------------------------------------------------------- pairing dialog

/// What the daemon does when an unpaired page asks for a code: `show(origin, code)` runs on its own
/// thread and may block until the user dismisses a dialog. At most one runs at a time, and not
/// more often than `min_interval`.
#[derive(Clone)]
pub struct PairingPrompt {
    pub show: Arc<dyn Fn(&str, &str) + Send + Sync>,
    pub min_interval: Duration,
}

impl std::fmt::Debug for PairingPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PairingPrompt(min_interval {:?})", self.min_interval)
    }
}

/// The program and arguments that show the dialog (`osascript`). Pure, so tests assert on it.
pub fn dialog_command(origin: &str, code: &str) -> (String, Vec<String>) {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        "display dialog \"The page at {}\" & return & \"asks to connect to Pyro Space.\" & return & return & \"Pairing code: {}\" & return & return & \"Type it into the Design page.\" with title \"Pyro Space\" buttons {{\"OK\"}} default button \"OK\" giving up after {}",
        esc(origin),
        esc(code),
        DIALOG_GIVE_UP_SECS
    );
    ("osascript".to_string(), vec!["-e".to_string(), script])
}

pub const DIALOG_GIVE_UP_SECS: u32 = 120;

impl PairingPrompt {
    /// The native macOS dialog; `run` starts the process (tests pass a recorder).
    pub fn osascript(run: Arc<dyn Fn(&str, &[String]) + Send + Sync>) -> PairingPrompt {
        PairingPrompt {
            show: Arc::new(move |origin, code| {
                let (prog, args) = dialog_command(origin, code);
                run(&prog, &args);
            }),
            min_interval: Duration::from_secs(30),
        }
    }

    pub fn system() -> PairingPrompt {
        PairingPrompt::osascript(Arc::new(|prog, args| {
            let _ = std::process::Command::new(prog)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }))
    }
}

/// One dialog at a time, and a pause between them.
#[derive(Default)]
pub struct PromptGate {
    active: Arc<AtomicBool>,
    last: Mutex<Option<Instant>>,
}

impl PromptGate {
    /// Runs `prompt.show` on a thread when allowed; says whether it did.
    pub fn request(&self, prompt: &PairingPrompt, origin: &str, code: &str) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < prompt.min_interval) {
            return false;
        }
        if self.active.swap(true, Ordering::SeqCst) {
            return false;
        }
        *last = Some(Instant::now());
        let (show, active, origin, code) = (prompt.show.clone(), self.active.clone(), origin.to_string(), code.to_string());
        let spawned = std::thread::Builder::new().name("space-daemon-dialog".into()).spawn({
            let active = active.clone();
            move || {
                show(&origin, &code);
                active.store(false, Ordering::SeqCst);
            }
        });
        if spawned.is_err() {
            active.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }
}

// ---------------------------------------------------------------- launchctl

pub trait Launchctl {
    /// Runs `launchctl <args>`: the exit code and the output.
    fn run(&self, args: &[String]) -> Result<(i32, String), String>;
}

pub struct SystemLaunchctl;

impl Launchctl for SystemLaunchctl {
    fn run(&self, args: &[String]) -> Result<(i32, String), String> {
        let out = std::process::Command::new("launchctl").args(args).output().map_err(|e| format!("launchctl: {e}"))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok((out.status.code().unwrap_or(-1), text))
    }
}

// ---------------------------------------------------------------- plist, install, uninstall, status

#[derive(Clone, Debug)]
pub struct Options {
    pub data_dir: PathBuf,
    pub port: u16,
    pub launch_agents_dir: PathBuf,
    /// Pass `--pyro PATH` to the service.
    pub pyro: Option<PathBuf>,
    /// Extra `--allow-origin`s (a dev build of the fork).
    pub allow_origins: Vec<String>,
    /// `false`: write files only (`--no-launchctl`).
    pub launchctl: bool,
    pub uid: u32,
    /// The binary `install` copies; the running one.
    pub source_exe: PathBuf,
}

impl Options {
    pub fn plist_path(&self) -> PathBuf {
        self.launch_agents_dir.join(format!("{LABEL}.plist"))
    }
    pub fn installed_binary(&self) -> PathBuf {
        self.data_dir.join("bin").join("space-daemon")
    }
    pub fn log_path(&self) -> PathBuf {
        self.data_dir.join("logs").join("daemon.log")
    }
    fn domain(&self) -> String {
        format!("gui/{}", self.uid)
    }
    fn target(&self) -> String {
        format!("gui/{}/{LABEL}", self.uid)
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The argument list the agent runs: the installed binary and its flags.
pub fn program_arguments(o: &Options) -> Vec<String> {
    let mut a = vec![
        o.installed_binary().to_string_lossy().into_owned(),
        "--data-dir".into(),
        o.data_dir.to_string_lossy().into_owned(),
        "--port".into(),
        o.port.to_string(),
        "--pairing-prompt".into(),
    ];
    if let Some(p) = &o.pyro {
        a.push("--pyro".into());
        a.push(p.to_string_lossy().into_owned());
    }
    for origin in &o.allow_origins {
        a.push("--allow-origin".into());
        a.push(origin.clone());
    }
    a
}

/// The LaunchAgent. `LimitLoadToSessionType Aqua`: it needs the login session for the dialog.
/// `ProcessType Interactive`: it paints frames the user is looking at.
pub fn plist(o: &Options) -> String {
    let args: String = program_arguments(o).iter().map(|a| format!("        <string>{}</string>\n", xml(a))).collect();
    let log = xml(&o.log_path().to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>5</integer>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    </dict>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#
    )
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Copies the binary next to the data, through a temp file and a rename: a running copy keeps its
/// inode, and macOS never sees half a signed binary.
fn install_binary(o: &Options) -> Result<String, String> {
    let dest = o.installed_binary();
    std::fs::create_dir_all(dest.parent().unwrap_or(Path::new("."))).map_err(|e| format!("create {}: {e}", dest.display()))?;
    if same_file(&o.source_exe, &dest) {
        return Ok(format!("binary already at {}", dest.display()));
    }
    let tmp = dest.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(&o.source_exe, &tmp).map_err(|e| format!("copy {} to {}: {e}", o.source_exe.display(), tmp.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &dest).map_err(|e| format!("rename to {}: {e}", dest.display()))?;
    Ok(format!("copied the binary to {}", dest.display()))
}

fn bootout(o: &Options, lc: &dyn Launchctl) -> Result<bool, String> {
    let (code, _) = lc.run(&["bootout".into(), o.target()])?;
    Ok(code == 0)
}

/// Installs or upgrades: copy the binary, write the plist, unload any loaded agent, load it.
pub fn install(o: &Options, lc: &dyn Launchctl) -> Result<Vec<String>, String> {
    let mut said = Vec::new();
    std::fs::create_dir_all(o.data_dir.join("logs")).map_err(|e| format!("create {}: {e}", o.data_dir.display()))?;
    said.push(install_binary(o)?);
    std::fs::create_dir_all(&o.launch_agents_dir).map_err(|e| format!("create {}: {e}", o.launch_agents_dir.display()))?;
    let path = o.plist_path();
    let text = plist(o);
    let unchanged = std::fs::read_to_string(&path).is_ok_and(|t| t == text);
    std::fs::write(&path, &text).map_err(|e| format!("write {}: {e}", path.display()))?;
    said.push(format!("{} {}", if unchanged { "plist already up to date at" } else { "wrote" }, path.display()));
    if !o.launchctl {
        said.push("launchctl skipped (--no-launchctl)".into());
        return Ok(said);
    }
    if bootout(o, lc)? {
        said.push(format!("unloaded the running {LABEL}"));
    }
    // bootout is asynchronous: bootstrap can answer "Input/output error" while the old one is going.
    let mut last = String::new();
    for attempt in 0..10 {
        let (code, out) = lc.run(&["bootstrap".into(), o.domain(), path.to_string_lossy().into_owned()])?;
        if code == 0 {
            said.push(format!("loaded {LABEL} into {}; it starts at every login", o.domain()));
            return Ok(said);
        }
        last = out;
        if attempt < 9 {
            std::thread::sleep(Duration::from_millis(400));
        }
    }
    Err(format!("launchctl bootstrap failed: {}", last.trim()))
}

/// Stops the service and removes the plist. The data dir (pairings, States cache, logs) stays.
pub fn uninstall(o: &Options, lc: &dyn Launchctl) -> Result<Vec<String>, String> {
    let mut said = Vec::new();
    if o.launchctl {
        said.push(if bootout(o, lc)? { format!("unloaded {LABEL}") } else { format!("{LABEL} was not loaded") });
    }
    match std::fs::remove_file(o.plist_path()) {
        Ok(()) => said.push(format!("removed {}", o.plist_path().display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => said.push(format!("{} was not there", o.plist_path().display())),
        Err(e) => return Err(format!("remove {}: {e}", o.plist_path().display())),
    }
    said.push(format!("kept {} (pairings, logs, binary)", o.data_dir.display()));
    Ok(said)
}

#[derive(Debug)]
pub struct Status {
    pub installed: bool,
    /// `None`: not asked (`--no-launchctl`).
    pub loaded: Option<bool>,
    pub answering: bool,
    pub health: Option<String>,
}

/// `GET /health` on the loopback port, without a browser origin.
pub fn health(port: u16) -> Option<String> {
    let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(800)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    s.write_all(format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
    let mut text = String::new();
    s.read_to_string(&mut text).ok()?;
    text.starts_with("HTTP/1.1 200").then(|| text.split("\r\n\r\n").nth(1).unwrap_or("").to_string())
}

pub fn status(o: &Options, lc: &dyn Launchctl) -> Status {
    let loaded = o.launchctl.then(|| lc.run(&["print".into(), o.target()]).is_ok_and(|(c, _)| c == 0));
    let h = health(o.port);
    Status { installed: o.plist_path().exists(), loaded, answering: h.is_some(), health: h }
}

// ---------------------------------------------------------------- command line

pub fn is_subcommand(s: &str) -> bool {
    matches!(s, "install" | "uninstall" | "status" | "code")
}

/// Runs `install|uninstall|status|code` with its flags. The exit code and what to print.
pub fn run_cli(sub: &str, args: &[String], lc: &dyn Launchctl, source_exe: &Path) -> (i32, String) {
    let mut o = Options {
        data_dir: default_data_dir(),
        port: DEFAULT_PORT,
        launch_agents_dir: default_launch_agents_dir(),
        pyro: None,
        allow_origins: Vec::new(),
        launchctl: true,
        // SAFETY: getuid cannot fail.
        uid: unsafe { libc::getuid() },
        source_exe: source_exe.to_path_buf(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
        let r: Result<(), String> = (|| {
            match a.as_str() {
                "--data-dir" => o.data_dir = val("--data-dir")?.into(),
                "--port" => o.port = val("--port")?.parse().map_err(|_| "--port needs a number".to_string())?,
                "--launch-agents-dir" => o.launch_agents_dir = val("--launch-agents-dir")?.into(),
                "--no-launchctl" => o.launchctl = false,
                "--pyro" if sub == "install" => o.pyro = Some(absolute(&val("--pyro")?)),
                "--allow-origin" if sub == "install" => o.allow_origins.push(val("--allow-origin")?),
                other => return Err(format!("unknown argument {other} for {sub}")),
            }
            Ok(())
        })();
        if let Err(e) = r {
            return (2, format!("space-daemon {sub}: {e}\n"));
        }
    }
    let lines = |r: Result<Vec<String>, String>| match r {
        Ok(l) => (0, l.join("\n") + "\n"),
        Err(e) => (1, format!("space-daemon {sub}: {e}\n")),
    };
    match sub {
        "install" => lines(install(&o, lc)),
        "uninstall" => lines(uninstall(&o, lc)),
        "code" => match read_code(&o.data_dir) {
            Ok(c) => (0, format!("{c}\n")),
            Err(e) => (1, format!("{e}\n")),
        },
        _ => {
            let s = status(&o, lc);
            let yn = |b: bool| if b { "yes" } else { "no" };
            let mut t = format!("installed: {} ({})\n", yn(s.installed), o.plist_path().display());
            t.push_str(&match s.loaded {
                Some(l) => format!("loaded: {}\n", yn(l)),
                None => "loaded: not checked (--no-launchctl)\n".to_string(),
            });
            t.push_str(&format!("answering on 127.0.0.1:{}: {}\n", o.port, yn(s.answering)));
            if let Some(h) = &s.health {
                t.push_str(&format!("health: {}\n", h.trim()));
            }
            (if s.answering { 0 } else { 1 }, t)
        }
    }
}

fn absolute(p: &str) -> PathBuf {
    let p = PathBuf::from(p);
    if p.is_absolute() { p } else { std::env::current_dir().map(|d| d.join(&p)).unwrap_or(p) }
}
