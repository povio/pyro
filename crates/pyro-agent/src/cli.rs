//! Hand-rolled CLI parser for Pyro's `agent-browser`-compatible commands.

use std::io::Read;
use std::process::ExitCode;

use serde_json::{json, Value};

use crate::client::{close_all, list_sessions, run_command, write_stdout_line, OutputOptions};
use crate::protocol::{ExplicitInitOptions, SecurityConfig, SessionInitConfig};

pub const AGENT_COMMANDS_HELP: &str = "\
agent browser commands (persistent per-session daemon, agent-browser compatible):
  open <url>                   navigate to URL (alias: goto)
  back | forward | reload      history navigation and reload
  snapshot [-i] [-c] [-d N] [-s CSS]
                               compact accessibility tree with @eN refs
  diff snapshot [-i] [-c]      diff current snapshot against previous snapshot
  click|dblclick|hover|focus|blur|check|uncheck <@ref|css> [--snapshot] [--force]
  fill|type|select <@ref|css> <value> [--snapshot]
  press [<@ref|css>] <key>     press a key (or key chord like Control+a)
  drag <src> <dst>             drag element onto target
  scroll <up|down|left|right> [px] [--target <@ref|css>]
  scrollintoview <@ref|css>    scroll element into view
  upload <@ref|css> <files...> upload file(s) to file input
  dialog <accept|dismiss> [text]
  find <role|text|label|placeholder|testid|first|last|nth> <query> [action] [val]
  get <text|html|value|attr|title|url|count|box> [<@ref|css>] [attr]
  is <visible|enabled|checked> <@ref|css>
  wait [<@ref|css|ms>] [--text S] [--url P] [--load L] [--fn JS]
  eval|js <js>                 evaluate JavaScript in the active session page
  screenshot [path] [--full] [--clip x,y,w,h] [--element T] [--scale css|device] [--annotate] [--animations allow|disabled] [--settle-animations]
  pdf [path]                   save page as PDF
  tab [list|new [url]|close [n]|<n>]
  frame <css|main>             scope commands to an iframe or return to main
  resize <w> <h> [--dpr N]     resize viewport (and optional deviceScaleFactor)
  set <viewport|media|ua|headers|offline> ...
  console [--clear] | errors [--clear]
  network [requests [--clear] [--status S] [--type T] | route <url> [--abort|--status N|--body S|--json] | unroute [url]]
  cookies [get | set <name> <val> [--url U] | clear]
  storage <local|session> [get [key] | set <key> <val> | clear]
  state <save|load> <file>     save/load Playwright storageState JSON
  profile <list|load|save|delete> [name]
  batch [--no-bail]            execute multiple commands from stdin (JSON or lines)
  sessions                     list active session daemons
  close [--all]                close the current session (or all sessions)

session & security flags (locked when the session daemon starts):
  -s, --session <name>         isolated session name (default: 'default', env PYRO_SESSION)
  --json                       structured JSON output
  --fence                      fence untrusted page content (env PYRO_FENCE=1)
  --ws <url>                   attach to an existing `pyro serve` (env PYRO_WS)
  --profile <name>             start in stored identity (~/.pyro/profiles/<name>.json)
  --profile-dir <dir>          stored profiles directory (env PYRO_PROFILE_DIR)
  --allowed-origins <list>     comma-separated allowed origins (env PYRO_ALLOWED_ORIGINS)
  --blocked-origins <list>     comma-separated blocked origins (env PYRO_BLOCKED_ORIGINS)
  --output-dir <dir>           confine screenshots/PDFs/state writes (env PYRO_OUTPUT_DIR)
  --file-roots <list>          allowed directories for uploads (env PYRO_FILE_ROOTS)
  --caps <list>                capability groups: core,tabs,evaluate,files,profiles,network
  --isolated                   disable writing to profile directory (env PYRO_ISOLATED=1)
  --viewport <w>x<h>           initial viewport (default 1280x720)
  --device-scale-factor <n>    device pixels per CSS pixel (default 1)
  --user-agent <str>           initial User-Agent override
  --proxy <url>                HTTP forward proxy for the session (env HTTP_PROXY/HTTPS_PROXY)
  --proxy-bypass <list>        comma-separated proxy bypass list (env NO_PROXY)
  --idle-timeout <secs>        daemon idle auto-shutdown seconds (default 1800)
";

const AGENT_COMMANDS: &[&str] = &[
    "open",
    "goto",
    "back",
    "forward",
    "reload",
    "close",
    "sessions",
    "snapshot",
    "diff",
    "click",
    "dblclick",
    "hover",
    "focus",
    "blur",
    "check",
    "uncheck",
    "fill",
    "type",
    "press",
    "select",
    "drag",
    "scroll",
    "scrollintoview",
    "upload",
    "dialog",
    "find",
    "get",
    "is",
    "wait",
    "eval",
    "js",
    "screenshot",
    "pdf",
    "tab",
    "frame",
    "resize",
    "set",
    "console",
    "errors",
    "network",
    "cookies",
    "storage",
    "state",
    "profile",
    "batch",
];

/// Returns `Some(ExitCode)` if `args` invokes an agent-browser command (or `__daemon`).
pub fn try_run(args: &[String]) -> Option<ExitCode> {
    if args.first().map(String::as_str) == Some("__daemon") {
        return Some(crate::daemon::daemon_main(&args[1..]));
    }

    // Find the first non-flag token to see if it's an agent command.
    let first_cmd = find_command_token(args)?;
    if !AGENT_COMMANDS.contains(&first_cmd) {
        return None;
    }

    Some(dispatch(args))
}

fn find_command_token(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(
            a,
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
                | "--timeout-navigation"
        ) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(a);
    }
    None
}

struct ParsedGlobal {
    init: SessionInitConfig,
    explicit_security: Option<SecurityConfig>,
    explicit_init: Option<ExplicitInitOptions>,
    out: OutputOptions,
    timeout: Option<u64>,
    cmd: String,
    rest: Vec<String>,
}

fn parse_global(args: &[String]) -> Result<ParsedGlobal, String> {
    let fence_env = env_bool("PYRO_FENCE");
    let mut init = SessionInitConfig {
        session: std::env::var("PYRO_SESSION")
            .or_else(|_| std::env::var("AGENT_BROWSER_SESSION"))
            .unwrap_or_else(|_| "default".into()),
        ws: std::env::var("PYRO_WS").ok().filter(|s| !s.is_empty()),
        profile: std::env::var("PYRO_PROFILE").ok().filter(|s| !s.is_empty()),
        profile_dir: std::env::var("PYRO_PROFILE_DIR").ok().filter(|s| !s.is_empty()),
        idle_timeout_secs: std::env::var("PYRO_IDLE_TIMEOUT").ok().and_then(|s| s.parse().ok()),
        security: SecurityConfig {
            allowed_origins: env_csv("PYRO_ALLOWED_ORIGINS"),
            blocked_origins: env_csv("PYRO_BLOCKED_ORIGINS"),
            output_dir: std::env::var("PYRO_OUTPUT_DIR").ok().filter(|s| !s.is_empty()),
            file_roots: env_csv("PYRO_FILE_ROOTS"),
            caps: std::env::var("PYRO_CAPS").ok().filter(|s| !s.is_empty()),
            isolated: env_bool("PYRO_ISOLATED"),
            fence: fence_env,
        },
        ..Default::default()
    };

    let mut explicit_sec = SecurityConfig::default();
    let mut has_explicit_sec = false;
    let mut explicit_init = ExplicitInitOptions::default();
    let mut has_explicit_init = false;

    let mut out = OutputOptions {
        json: false,
        fence: fence_env,
    };
    let mut timeout: Option<u64> = None;
    let mut cmd: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        // Global flags accepted anywhere (before or after command).
        match a {
            "-s" | "--session" => {
                i += 1;
                init.session = next_val(args, i, a)?;
            }
            "--json" => {
                // Note: `network route --json` means JSON body; keep `--json` in rest for `network route`.
                if cmd.as_deref() == Some("network") && rest.first().map(String::as_str) == Some("route") {
                    rest.push(a.to_string());
                } else {
                    out.json = true;
                }
            }
            "--fence" => {
                out.fence = true;
                init.security.fence = true;
            }
            "--ws" => {
                i += 1;
                init.ws = Some(next_val(args, i, "--ws")?);
            }
            "--fork" => init.fork = true,
            "--viewport" => {
                i += 1;
                let v = next_val(args, i, "--viewport")?;
                let vp = parse_viewport(&v)?;
                init.viewport = Some(vp);
                explicit_init.viewport = Some(vp);
                has_explicit_init = true;
            }
            "--device-scale-factor" => {
                i += 1;
                let v = next_val(args, i, "--device-scale-factor")?;
                let dpr = v.parse().map_err(|_| format!("invalid dpr '{v}'"))?;
                init.device_scale_factor = Some(dpr);
                explicit_init.device_scale_factor = Some(dpr);
                has_explicit_init = true;
            }
            "--user-agent" => {
                i += 1;
                let ua = next_val(args, i, "--user-agent")?;
                init.user_agent = Some(ua.clone());
                explicit_init.user_agent = Some(ua);
                has_explicit_init = true;
            }
            "--proxy" => {
                i += 1;
                let p = next_val(args, i, "--proxy")?;
                init.proxy = Some(p.clone());
                explicit_init.proxy = Some(p);
                has_explicit_init = true;
            }
            "--proxy-bypass" => {
                i += 1;
                let b = next_val(args, i, "--proxy-bypass")?;
                init.proxy_bypass = Some(b.clone());
                explicit_init.proxy_bypass = Some(b);
                has_explicit_init = true;
            }
            "--profile" => {
                i += 1;
                init.profile = Some(next_val(args, i, "--profile")?);
            }
            "--profile-dir" => {
                i += 1;
                init.profile_dir = Some(next_val(args, i, "--profile-dir")?);
            }
            "--allowed-origins" => {
                i += 1;
                let list = parse_csv(&next_val(args, i, "--allowed-origins")?);
                init.security.allowed_origins = list.clone();
                explicit_sec.allowed_origins = list;
                has_explicit_sec = true;
            }
            "--blocked-origins" => {
                i += 1;
                let list = parse_csv(&next_val(args, i, "--blocked-origins")?);
                init.security.blocked_origins = list.clone();
                explicit_sec.blocked_origins = list;
                has_explicit_sec = true;
            }
            "--output-dir" => {
                i += 1;
                let dir = next_val(args, i, "--output-dir")?;
                init.security.output_dir = Some(dir.clone());
                explicit_sec.output_dir = Some(dir);
                has_explicit_sec = true;
            }
            "--file-roots" => {
                i += 1;
                let list = parse_csv(&next_val(args, i, "--file-roots")?);
                init.security.file_roots = list.clone();
                explicit_sec.file_roots = list;
                has_explicit_sec = true;
            }
            "--caps" => {
                i += 1;
                let c = next_val(args, i, "--caps")?;
                init.security.caps = Some(c.clone());
                explicit_sec.caps = Some(c);
                has_explicit_sec = true;
            }
            "--isolated" => {
                init.security.isolated = true;
                explicit_sec.isolated = true;
                has_explicit_sec = true;
            }
            "--idle-timeout" => {
                i += 1;
                let v = next_val(args, i, "--idle-timeout")?;
                init.idle_timeout_secs = Some(v.parse().map_err(|_| format!("invalid idle timeout '{v}'"))?);
            }
            "--timeout" => {
                i += 1;
                let v = next_val(args, i, "--timeout")?;
                timeout = Some(v.parse().map_err(|_| format!("invalid timeout '{v}'"))?);
            }
            "--timeout-action" => {
                i += 1;
                let v = next_val(args, i, "--timeout-action")?;
                init.action_timeout_ms = Some(v.parse().map_err(|_| format!("invalid timeout '{v}'"))?);
            }
            "--timeout-navigation" => {
                i += 1;
                let v = next_val(args, i, "--timeout-navigation")?;
                init.navigation_timeout_ms = Some(v.parse().map_err(|_| format!("invalid timeout '{v}'"))?);
            }
            _ => {
                if cmd.is_none() && !a.starts_with('-') {
                    cmd = Some(a.to_string());
                } else {
                    rest.push(a.to_string());
                }
            }
        }
        i += 1;
    }

    if init.proxy.is_none() {
        let (env_proxy, env_bypass) = env_proxy_strings();
        init.proxy = env_proxy;
        if init.proxy_bypass.is_none() {
            init.proxy_bypass = env_bypass;
        }
    } else if init.proxy.as_deref() == Some("direct://") {
        init.proxy = None;
    } else if init.proxy_bypass.is_none() {
        let (_, env_bypass) = env_proxy_strings();
        init.proxy_bypass = env_bypass;
    }

    let cmd = cmd.ok_or_else(|| "missing command".to_string())?;
    Ok(ParsedGlobal {
        init,
        explicit_security: has_explicit_sec.then_some(explicit_sec),
        explicit_init: has_explicit_init.then_some(explicit_init),
        out,
        timeout,
        cmd,
        rest,
    })
}

fn dispatch(args: &[String]) -> ExitCode {
    let parsed = match parse_global(args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pyro: {e}");
            return ExitCode::from(2);
        }
    };

    if parsed.cmd == "sessions" {
        return list_sessions(&parsed.out);
    }
    if parsed.cmd == "close" && parsed.rest.iter().any(|r| r == "--all") {
        return close_all(&parsed.out);
    }

    let cmd_args = match build_command_args(&parsed.cmd, &parsed.rest, parsed.timeout) {
        Ok(v) => v,
        Err(e) => {
            if parsed.out.json {
                write_stdout_line(json!({ "ok": false, "exitCode": 2, "error": e }));
            } else {
                eprintln!("pyro {}: {e}", parsed.cmd);
            }
            return ExitCode::from(2);
        }
    };

    let cmd_name = if parsed.cmd == "js" { "eval" } else { parsed.cmd.as_str() };
    run_command(
        &parsed.init,
        parsed.explicit_security,
        parsed.explicit_init,
        cmd_name,
        cmd_args,
        &parsed.out,
    )
}

pub fn build_command_args(cmd: &str, rest: &[String], timeout: Option<u64>) -> Result<Value, String> {
    let mut obj = serde_json::Map::new();
    if let Some(t) = timeout {
        obj.insert("timeout".into(), json!(t));
    }

    match cmd {
        "open" | "goto" => {
            let mut url = None;
            for a in rest {
                if a == "--snapshot" {
                    obj.insert("snapshot".into(), json!(true));
                } else if !a.starts_with('-') && url.is_none() {
                    url = Some(a.clone());
                }
            }
            obj.insert("url".into(), json!(url.ok_or("missing URL")?));
        }
        "back" | "forward" | "reload" => {
            if rest.iter().any(|a| a == "--snapshot") {
                obj.insert("snapshot".into(), json!(true));
            }
        }
        "close" => {}
        "snapshot" => parse_snapshot_flags(rest, &mut obj)?,
        "diff" => {
            let sub = rest.first().map(String::as_str).unwrap_or("snapshot");
            obj.insert("sub".into(), json!(sub));
            if rest.len() > 1 {
                parse_snapshot_flags(&rest[1..], &mut obj)?;
            }
        }
        "click" | "dblclick" | "hover" | "focus" | "blur" | "check" | "uncheck" => {
            let mut target = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--snapshot" => { obj.insert("snapshot".into(), json!(true)); }
                    "--force" => { obj.insert("force".into(), json!(true)); }
                    "--button" => {
                        i += 1;
                        obj.insert("button".into(), json!(next_val(rest, i, "--button")?));
                    }
                    a if target.is_none() => target = Some(a.to_string()),
                    _ => {}
                }
                i += 1;
            }
            obj.insert("target".into(), json!(target.ok_or("missing target (@ref or CSS selector)")?));
        }
        "fill" | "type" | "select" => {
            let mut pos = Vec::new();
            for a in rest {
                if a == "--snapshot" {
                    obj.insert("snapshot".into(), json!(true));
                } else if a == "--force" {
                    obj.insert("force".into(), json!(true));
                } else {
                    pos.push(a.clone());
                }
            }
            if pos.len() < 2 {
                return Err(format!("{cmd} requires <target> <value>"));
            }
            obj.insert("target".into(), json!(pos[0]));
            obj.insert("value".into(), json!(pos[1..].join(" ")));
        }
        "press" => {
            let mut pos = Vec::new();
            for a in rest {
                if a == "--snapshot" {
                    obj.insert("snapshot".into(), json!(true));
                } else {
                    pos.push(a.clone());
                }
            }
            match pos.len() {
                0 => return Err("press requires <key> or <target> <key>".into()),
                1 => {
                    obj.insert("value".into(), json!(pos[0]));
                }
                _ => {
                    obj.insert("target".into(), json!(pos[0]));
                    obj.insert("value".into(), json!(pos[1]));
                }
            }
        }
        "drag" => {
            if rest.len() < 2 {
                return Err("drag requires <source> <target>".into());
            }
            obj.insert("source".into(), json!(rest[0]));
            obj.insert("target".into(), json!(rest[1]));
        }
        "scroll" => {
            let mut pos = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--target" {
                    i += 1;
                    obj.insert("target".into(), json!(next_val(rest, i, "--target")?));
                } else {
                    pos.push(rest[i].clone());
                }
                i += 1;
            }
            if let Some(d) = pos.first() {
                obj.insert("direction".into(), json!(d));
            }
            if let Some(amt) = pos.get(1) {
                let px: f64 = amt.parse().map_err(|_| format!("invalid scroll amount '{amt}'"))?;
                obj.insert("amount".into(), json!(px));
            }
        }
        "scrollintoview" => {
            let t = rest.first().ok_or("scrollintoview requires <target>")?;
            obj.insert("target".into(), json!(t));
        }
        "upload" => {
            if rest.len() < 2 {
                return Err("upload requires <target> <file1> [file2...]".into());
            }
            obj.insert("target".into(), json!(rest[0]));
            obj.insert("files".into(), json!(&rest[1..]));
        }
        "dialog" => {
            let action = rest.first().map(String::as_str).unwrap_or("accept");
            obj.insert("action".into(), json!(action));
            if rest.len() > 1 {
                obj.insert("text".into(), json!(rest[1..].join(" ")));
            }
        }
        "find" => {
            let mut pos = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--name" => {
                        i += 1;
                        obj.insert("name".into(), json!(next_val(rest, i, "--name")?));
                    }
                    "--exact" => { obj.insert("exact".into(), json!(true)); }
                    "--snapshot" => { obj.insert("snapshot".into(), json!(true)); }
                    a => pos.push(a.to_string()),
                }
                i += 1;
            }
            if pos.len() < 2 {
                return Err("find requires <role|text|label|placeholder|testid|first|last|nth> <query> [action] [value]".into());
            }
            obj.insert("by".into(), json!(pos[0]));
            if pos[0] == "nth" {
                if pos.len() < 3 {
                    return Err("find nth requires <n> <selector> [action] [value]".into());
                }
                let n: i64 = pos[1].parse().map_err(|_| format!("invalid nth '{}'", pos[1]))?;
                obj.insert("nth".into(), json!(n));
                obj.insert("query".into(), json!(pos[2]));
                if let Some(act) = pos.get(3) {
                    obj.insert("action".into(), json!(act));
                }
                if pos.len() > 4 {
                    obj.insert("value".into(), json!(pos[4..].join(" ")));
                }
            } else {
                obj.insert("query".into(), json!(pos[1]));
                if let Some(act) = pos.get(2) {
                    obj.insert("action".into(), json!(act));
                }
                if pos.len() > 3 {
                    obj.insert("value".into(), json!(pos[3..].join(" ")));
                }
            }
        }
        "get" => {
            let what = rest.first().ok_or("get requires text|html|value|attr|title|url|count|box")?;
            obj.insert("what".into(), json!(what));
            if let Some(t) = rest.get(1) {
                obj.insert("target".into(), json!(t));
            }
            if let Some(attr) = rest.get(2) {
                obj.insert("attr".into(), json!(attr));
            }
        }
        "is" => {
            if rest.len() < 2 {
                return Err("is requires <visible|enabled|checked> <target>".into());
            }
            obj.insert("what".into(), json!(rest[0]));
            obj.insert("target".into(), json!(rest[1]));
        }
        "wait" => {
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--text" => {
                        i += 1;
                        obj.insert("text".into(), json!(next_val(rest, i, "--text")?));
                    }
                    "--url" => {
                        i += 1;
                        obj.insert("url".into(), json!(next_val(rest, i, "--url")?));
                    }
                    "--load" => {
                        i += 1;
                        obj.insert("load".into(), json!(next_val(rest, i, "--load")?));
                    }
                    "--fn" => {
                        i += 1;
                        obj.insert("fn".into(), json!(next_val(rest, i, "--fn")?));
                    }
                    a => {
                        if let Ok(ms) = a.parse::<u64>() {
                            obj.insert("ms".into(), json!(ms));
                        } else {
                            obj.insert("target".into(), json!(a));
                        }
                    }
                }
                i += 1;
            }
        }
        "eval" | "js" => {
            if rest.is_empty() {
                return Err("eval requires a JS expression".into());
            }
            obj.insert("expression".into(), json!(rest.join(" ")));
        }
        "screenshot" => {
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--full" | "--full-page" => { obj.insert("full".into(), json!(true)); }
                    "--annotate" => { obj.insert("annotate".into(), json!(true)); }
                    "--settle-animations" => { obj.insert("settleAnimations".into(), json!(true)); }
                    "--animations" => {
                        i += 1;
                        let v = next_val(rest, i, "--animations")?;
                        match v.as_str() {
                            "disabled" => { obj.insert("settleAnimations".into(), json!(true)); }
                            "allow" => { obj.insert("settleAnimations".into(), json!(false)); }
                            _ => return Err(format!("invalid --animations '{v}' (expected allow|disabled)")),
                        }
                    }
                    "--clip" => {
                        i += 1;
                        obj.insert("clip".into(), json!(next_val(rest, i, "--clip")?));
                    }
                    "--element" => {
                        i += 1;
                        obj.insert("element".into(), json!(next_val(rest, i, "--element")?));
                    }
                    "--scale" => {
                        i += 1;
                        obj.insert("scale".into(), json!(next_val(rest, i, "--scale")?));
                    }
                    a if !a.starts_with('-') => {
                        obj.insert("path".into(), json!(a));
                    }
                    other => return Err(format!("unknown screenshot flag '{other}'")),
                }
                i += 1;
            }
        }
        "pdf" => {
            if let Some(p) = rest.first() {
                obj.insert("path".into(), json!(p));
            }
        }
        "tab" => {
            if let Some(sub) = rest.first() {
                obj.insert("sub".into(), json!(sub));
            }
            if let Some(arg) = rest.get(1) {
                obj.insert("arg".into(), json!(arg));
            }
        }
        "frame" => {
            let sel = rest.first().map(String::as_str).unwrap_or("main");
            obj.insert("selector".into(), json!(sel));
        }
        "resize" => {
            let mut pos = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--dpr" {
                    i += 1;
                    let v = next_val(rest, i, "--dpr")?;
                    let d: f64 = v.parse().map_err(|_| format!("invalid dpr '{v}'"))?;
                    obj.insert("dpr".into(), json!(d));
                } else {
                    pos.push(rest[i].clone());
                }
                i += 1;
            }
            if pos.len() < 2 {
                return Err("resize requires <width> <height>".into());
            }
            let w: u64 = pos[0].parse().map_err(|_| format!("invalid width '{}'", pos[0]))?;
            let h: u64 = pos[1].parse().map_err(|_| format!("invalid height '{}'", pos[1]))?;
            obj.insert("width".into(), json!(w));
            obj.insert("height".into(), json!(h));
        }
        "set" => {
            let sub = rest.first().ok_or("set requires viewport|media|ua|headers|offline")?;
            obj.insert("sub".into(), json!(sub));
            if sub == "viewport" {
                if rest.len() < 3 {
                    return Err("set viewport requires <width> <height>".into());
                }
                let w: u64 = rest[1].parse().map_err(|_| format!("invalid width '{}'", rest[1]))?;
                let h: u64 = rest[2].parse().map_err(|_| format!("invalid height '{}'", rest[2]))?;
                obj.insert("width".into(), json!(w));
                obj.insert("height".into(), json!(h));
            } else if rest.len() > 1 {
                obj.insert("value".into(), json!(rest[1..].join(" ")));
            }
        }
        "console" | "errors" => {
            if rest.iter().any(|a| a == "--clear") {
                obj.insert("clear".into(), json!(true));
            }
        }
        "network" => {
            let sub = rest.first().map(String::as_str).unwrap_or("requests");
            if sub == "--clear" {
                obj.insert("sub".into(), json!("requests"));
                obj.insert("clear".into(), json!(true));
            } else {
                obj.insert("sub".into(), json!(sub));
                let mut i = 1;
                while i < rest.len() {
                    match rest[i].as_str() {
                        "--clear" => { obj.insert("clear".into(), json!(true)); }
                        "--abort" => { obj.insert("abort".into(), json!(true)); }
                        "--json" if sub == "route" => { obj.insert("jsonBody".into(), json!(true)); }
                        "--status" => {
                            i += 1;
                            let v = next_val(rest, i, "--status")?;
                            if sub == "route" {
                                let st: u64 = v.parse().map_err(|_| format!("invalid status '{v}'"))?;
                                obj.insert("status".into(), json!(st));
                            } else {
                                obj.insert("status".into(), json!(v));
                            }
                        }
                        "--type" => {
                            i += 1;
                            obj.insert("type".into(), json!(next_val(rest, i, "--type")?));
                        }
                        "--body" => {
                            i += 1;
                            obj.insert("body".into(), json!(next_val(rest, i, "--body")?));
                        }
                        a if !a.starts_with('-') => {
                            obj.insert("url".into(), json!(a));
                        }
                        _ => {}
                    }
                    i += 1;
                }
            }
        }
        "cookies" => {
            let sub = rest.first().map(String::as_str).unwrap_or("get");
            obj.insert("sub".into(), json!(sub));
            if sub == "set" {
                let mut pos = Vec::new();
                let mut i = 1;
                while i < rest.len() {
                    if rest[i] == "--url" {
                        i += 1;
                        obj.insert("url".into(), json!(next_val(rest, i, "--url")?));
                    } else {
                        pos.push(rest[i].clone());
                    }
                    i += 1;
                }
                if pos.len() < 2 {
                    return Err("cookies set requires <name> <value>".into());
                }
                obj.insert("name".into(), json!(pos[0]));
                obj.insert("value".into(), json!(pos[1]));
            }
        }
        "storage" => {
            if rest.is_empty() {
                return Err("storage requires <local|session> [get|set|clear]".into());
            }
            obj.insert("kind".into(), json!(rest[0]));
            let sub = rest.get(1).map(String::as_str).unwrap_or("get");
            obj.insert("sub".into(), json!(sub));
            if let Some(k) = rest.get(2) {
                obj.insert("key".into(), json!(k));
            }
            if let Some(v) = rest.get(3) {
                obj.insert("value".into(), json!(v));
            }
        }
        "state" => {
            if rest.len() < 2 {
                return Err("state requires <save|load> <file>".into());
            }
            obj.insert("sub".into(), json!(rest[0]));
            obj.insert("file".into(), json!(rest[1]));
        }
        "profile" => {
            let sub = rest.first().map(String::as_str).unwrap_or("list");
            obj.insert("sub".into(), json!(sub));
            for a in rest.iter().skip(1) {
                if a == "--all" {
                    obj.insert("all".into(), json!(true));
                } else if !a.starts_with('-') {
                    obj.insert("name".into(), json!(a));
                }
            }
        }
        "batch" => {
            let bail = !rest.iter().any(|a| a == "--no-bail");
            obj.insert("bail".into(), json!(bail));
            let mut input = String::new();
            std::io::stdin()
                .read_to_string(&mut input)
                .map_err(|e| format!("read batch stdin: {e}"))?;
            let trimmed = input.trim();
            let commands = parse_batch_input(trimmed)?;
            obj.insert("commands".into(), Value::Array(commands));
        }
        _ => {}
    }

    Ok(Value::Object(obj))
}

fn parse_snapshot_flags(rest: &[String], obj: &mut serde_json::Map<String, Value>) -> Result<(), String> {
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-i" | "--interactive" => { obj.insert("interactive".into(), json!(true)); }
            "-c" | "--compact" => { obj.insert("compact".into(), json!(true)); }
            "-d" | "--depth" => {
                i += 1;
                let v = next_val(rest, i, "--depth")?;
                let d: u64 = v.parse().map_err(|_| format!("invalid depth '{v}'"))?;
                obj.insert("depth".into(), json!(d));
            }
            "-s" | "--selector" => {
                i += 1;
                obj.insert("selector".into(), json!(next_val(rest, i, "--selector")?));
            }
            "--max-chars" => {
                i += 1;
                let v = next_val(rest, i, "--max-chars")?;
                let m: u64 = v.parse().map_err(|_| format!("invalid max-chars '{v}'"))?;
                obj.insert("maxChars".into(), json!(m));
            }
            other => return Err(format!("unknown snapshot flag '{other}'")),
        }
        i += 1;
    }
    Ok(())
}

/// Parses `batch` stdin as either:
/// - JSON array of string arrays: `[["open", "https://example.com"], ["snapshot", "-i"]]`
/// - JSON array of objects: `[{"cmd": "open", "args": {"url": "..."}}]`
/// - Plain newline-separated commands: `open https://example.com\nsnapshot -i`
fn parse_batch_input(input: &str) -> Result<Vec<Value>, String> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    if input.starts_with('[') {
        let arr: Vec<Value> = serde_json::from_str(input)
            .map_err(|e| format!("invalid batch JSON: {e}"))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(tokens) = item.as_array() {
                let strs: Vec<String> = tokens
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
                if let Some((c, r)) = strs.split_first() {
                    let args = build_command_args(c, r, None)?;
                    out.push(json!({ "cmd": c, "args": args }));
                }
            } else if item.is_object() && item.get("cmd").is_some() {
                out.push(item);
            } else {
                return Err("batch JSON items must be [\"cmd\", ...] arrays or {\"cmd\", \"args\"} objects".into());
            }
        }
        return Ok(out);
    }

    let mut out = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens = split_shell_words(trimmed);
        if let Some((c, r)) = tokens.split_first() {
            let args = build_command_args(c, r, None)?;
            out.push(json!({ "cmd": c, "args": args }));
        }
    }
    Ok(out)
}

fn split_shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn next_val(args: &[String], idx: usize, flag: &str) -> Result<String, String> {
    args.get(idx)
        .cloned()
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_viewport(v: &str) -> Result<(u32, u32), String> {
    let (w, h) = v
        .split_once('x')
        .or_else(|| v.split_once('X'))
        .ok_or_else(|| format!("invalid viewport '{v}' (expected WxH, e.g. 1280x720)"))?;
    let w: u32 = w.parse().map_err(|_| format!("invalid viewport width '{w}'"))?;
    let h: u32 = h.parse().map_err(|_| format!("invalid viewport height '{h}'"))?;
    Ok((w, h))
}

fn parse_csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect()
}

fn env_csv(key: &str) -> Vec<String> {
    std::env::var(key).map(|v| parse_csv(&v)).unwrap_or_default()
}

fn env_bool(key: &str) -> bool {
    matches!(
        std::env::var(key).ok().as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

fn env_proxy_strings() -> (Option<String>, Option<String>) {
    fn first_env(keys: &[&str]) -> Option<String> {
        for k in keys {
            if let Ok(v) = std::env::var(k) {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
        None
    }
    let proxy = first_env(&["https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"]);
    let no_proxy = first_env(&["no_proxy", "NO_PROXY"]);
    (proxy, no_proxy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn short_session_flag_and_js_alias() {
        let p = parse_global(&strs(&["-s", "mysess", "js", "1+1"])).unwrap();
        assert_eq!(p.init.session, "mysess");
        assert_eq!(p.cmd, "js");
        let args = build_command_args(&p.cmd, &p.rest, p.timeout).unwrap();
        assert_eq!(args["expression"], "1+1");
    }

    #[test]
    fn network_requests_filters_and_json_flag() {
        let p = parse_global(&strs(&[
            "network", "requests", "--status", "4xx", "--type", "xhr", "--json",
        ]))
        .unwrap();
        assert!(p.out.json);
        let args = build_command_args(&p.cmd, &p.rest, p.timeout).unwrap();
        assert_eq!(args["sub"], "requests");
        assert_eq!(args["status"], "4xx");
        assert_eq!(args["type"], "xhr");
        assert!(args.get("jsonBody").is_none());

        let route = parse_global(&strs(&[
            "network", "route", "https://a.test", "--status", "200", "--json",
        ]))
        .unwrap();
        assert!(!route.out.json);
        let rargs = build_command_args(&route.cmd, &route.rest, route.timeout).unwrap();
        assert_eq!(rargs["sub"], "route");
        assert_eq!(rargs["status"], 200);
        assert_eq!(rargs["jsonBody"], true);
    }

    #[test]
    fn screenshot_animations_flags() {
        let a = build_command_args("screenshot", &strs(&["out.png", "--animations", "disabled"]), None)
            .unwrap();
        assert_eq!(a["settleAnimations"], true);
        let b = build_command_args("screenshot", &strs(&["out.png", "--settle-animations"]), None)
            .unwrap();
        assert_eq!(b["settleAnimations"], true);
        let c = build_command_args("screenshot", &strs(&["out.png", "--animations", "allow"]), None)
            .unwrap();
        assert_eq!(c["settleAnimations"], false);
        assert!(build_command_args("screenshot", &strs(&["--animations", "bad"]), None).is_err());
    }

    #[test]
    fn fence_and_proxy_bypass_recorded_in_init() {
        let p = parse_global(&strs(&[
            "--fence",
            "--proxy",
            "http://127.0.0.1:8080",
            "--proxy-bypass",
            "*.local",
            "get",
            "url",
        ]))
        .unwrap();
        assert!(p.out.fence);
        assert!(p.init.security.fence);
        assert_eq!(p.init.proxy.as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(p.init.proxy_bypass.as_deref(), Some("*.local"));
        let exp = p.explicit_init.unwrap();
        assert_eq!(exp.proxy.as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(exp.proxy_bypass.as_deref(), Some("*.local"));
    }
}
