//! Per-session Unix-socket daemon (`pyro __daemon`).
//!
//! Starts an in-process `pyro-cdp` server on `127.0.0.1:0` (or connects to an
//! external `--ws <url>`), binds `~/.pyro/sessions/<name>.sock` (mode 0600),
//! and serves NDJSON [`CommandRequest`]s until `pyro close`, SIGTERM/SIGINT,
//! or the idle timeout expires.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use crate::client::{meta_path, session_dir, socket_path};
use crate::protocol::{
    CommandRequest, CommandResponse, DeferredData, ExplicitInitOptions, SessionInitConfig,
    SessionMeta, PROTOCOL_VERSION,
};
use crate::security::SecurityGuard;
use crate::session::AgentSession;

const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 1800; // 30 minutes

pub fn daemon_main(args: &[String]) -> ExitCode {
    let mut init_json: Option<String> = None;
    let mut init_stdin = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--init-stdin" => init_stdin = true,
            "--init-json" => {
                i += 1;
                init_json = args.get(i).cloned();
            }
            _ => {}
        }
        i += 1;
    }
    let raw = if init_stdin {
        let mut buf = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf) {
            eprintln!("pyro __daemon: failed to read --init-stdin: {e}");
            return ExitCode::from(2);
        }
        buf
    } else if let Some(raw) = init_json {
        raw
    } else {
        eprintln!("pyro __daemon: missing --init-stdin or --init-json");
        return ExitCode::from(2);
    };
    let init: SessionInitConfig = match serde_json::from_str(&raw) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("pyro __daemon: invalid init config: {e}");
            return ExitCode::from(2);
        }
    };

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("pyro __daemon: cannot build tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(run_daemon(init)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pyro __daemon: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run_daemon(init: SessionInitConfig) -> Result<(), String> {
    let dir = session_dir()?;
    fs::create_dir_all(&dir).map_err(|e| format!("create session dir: {e}"))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));

    let sock = socket_path(&dir, &init.session);
    let meta = meta_path(&dir, &init.session);
    if sock.exists() {
        let _ = fs::remove_file(&sock);
    }

    let cwd = std::env::current_dir().ok();
    let guard = SecurityGuard::new(init.security.clone(), cwd.as_deref())?;

    // Connect directly to an in-process Browser<EngineHost> unless --ws was provided.
    let mut session = if let Some(ref ws) = init.ws {
        AgentSession::connect(ws, init.clone(), guard).await?
    } else {
        AgentSession::connect_local(init.clone(), guard).await?
    };

    let listener = UnixListener::bind(&sock)
        .map_err(|e| format!("bind socket '{}': {e}", sock.display()))?;
    let _ = fs::set_permissions(&sock, fs::Permissions::from_mode(0o600));

    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut last_written_url = session.active_url();
    write_meta(&meta, &init, started_at, &last_written_url);

    let idle_secs = init.idle_timeout_secs.unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS);
    let idle_dur = Duration::from_secs(idle_secs.max(5));

    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let mut sigint =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

    let mut should_exit = false;
    while !should_exit {
        let accept_res = tokio::select! {
            res = listener.accept() => Some(res),
            _ = tokio::time::sleep(idle_dur) => None,
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => None,
            _ = async {
                if let Some(ref mut s) = sigint {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => None,
        };

        let Some(Ok((stream, _))) = accept_res else {
            break;
        };

        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let mut line = String::with_capacity(512);
        let mut resp_buf: Vec<u8> = Vec::with_capacity(1024);
        while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                line.clear();
                continue;
            }
            let mut resp = match serde_json::from_str::<CommandRequest>(trimmed) {
                Ok(req) => {
                    if let Some(ref explicit) = req.explicit_security {
                        if let Err(msg) = session.guard.check_immutable(explicit) {
                            CommandResponse::err(req.id, 2, msg)
                        } else {
                            let mut r = handle_request(&mut session, &req, &mut should_exit).await;
                            if req.cmd != "close" {
                                if let Some(ref exp_init) = req.explicit_init {
                                    r.warnings.extend(init_mismatch_warnings(&session.init, exp_init));
                                }
                            }
                            r
                        }
                    } else {
                        let mut r = handle_request(&mut session, &req, &mut should_exit).await;
                        if req.cmd != "close" {
                            if let Some(ref exp_init) = req.explicit_init {
                                r.warnings.extend(init_mismatch_warnings(&session.init, exp_init));
                            }
                        }
                        r
                    }
                }
                Err(e) => CommandResponse::err(0, 2, format!("invalid request JSON: {e}")),
            };
            if session.guard.raw.fence {
                resp.fence = true;
            }
            resp_buf.clear();
            if resp.write_json(&mut resp_buf).is_err() {
                resp_buf.clear();
                let fallback = format!(
                    "{{\"v\":{PROTOCOL_VERSION},\"id\":0,\"ok\":false,\"exitCode\":1,\"error\":\"serialize failed\"}}"
                );
                resp_buf.extend_from_slice(fallback.as_bytes());
            }
            resp_buf.push(b'\n');
            let _ = w.write_all(&resp_buf).await;
            let _ = w.flush().await;
            if resp_buf.capacity() > 256 * 1024 {
                resp_buf.clear();
                resp_buf.shrink_to(16 * 1024);
            }

            let cur_url = session.active_url();
            if cur_url != last_written_url {
                write_meta(&meta, &init, started_at, &cur_url);
                last_written_url = cur_url;
            }
            line.clear();
            if should_exit {
                break;
            }
        }
    }

    cleanup_files(&sock, &meta);
    Ok(())
}

async fn handle_request(
    session: &mut AgentSession,
    req: &CommandRequest,
    should_exit: &mut bool,
) -> CommandResponse {
    if req.cmd == "close" {
        *should_exit = true;
        return CommandResponse::ok(
            req.id,
            format!("Closed session '{}'", session.init.session),
            json!({ "closed": true, "session": session.init.session }),
        );
    }
    if req.cmd == "ping" {
        return CommandResponse::ok(
            req.id,
            "pong",
            json!({ "session": session.init.session, "url": session.active_url() }),
        );
    }
    if req.cmd == "batch" {
        let Some(items) = req.args.get("commands").and_then(Value::as_array) else {
            return CommandResponse::err(req.id, 2, "batch requires an array of commands");
        };
        let bail = req.args.get("bail").and_then(Value::as_bool).unwrap_or(true);
        let want_data = req.want_data;
        let mut results: Vec<Box<serde_json::value::RawValue>> = if want_data {
            Vec::with_capacity(items.len())
        } else {
            Vec::new()
        };
        let mut lines = Vec::new();
        let mut all_ok = true;
        let mut any_untrusted = false;
        for (idx, item) in items.iter().enumerate() {
            let cmd_name = item.get("cmd").and_then(Value::as_str).unwrap_or("").to_string();
            let sub_req = CommandRequest {
                v: PROTOCOL_VERSION,
                id: req.id + idx as u64 + 1,
                cmd: cmd_name,
                args: item.get("args").cloned().unwrap_or(Value::Null),
                explicit_security: None,
                explicit_init: None,
                cwd: req.cwd.clone(),
                want_data,
            };
            let r = if sub_req.cmd == "close" {
                *should_exit = true;
                CommandResponse::ok(
                    sub_req.id,
                    "Closed session",
                    if want_data { json!({ "closed": true }) } else { Value::Null },
                )
            } else {
                session.execute(&sub_req).await
            };
            let ok = r.ok;
            any_untrusted |= r.untrusted;
            if !r.text.is_empty() {
                lines.push(r.text.clone());
            } else if let Some(ref e) = r.error {
                lines.push(format!("ERROR: {e}"));
            }
            if want_data {
                if let Ok(raw) = r.to_raw_value() {
                    results.push(raw);
                }
            }
            if !ok {
                all_ok = false;
                if bail {
                    break;
                }
            }
        }
        let mut resp = if want_data {
            #[derive(serde::Serialize)]
            struct BatchData {
                results: Vec<Box<serde_json::value::RawValue>>,
            }
            let raw = serde_json::value::to_raw_value(&BatchData { results }).ok();
            let mut r = CommandResponse::ok(req.id, lines.join("\n"), Value::Null);
            r.deferred_data = raw.map(DeferredData::Raw);
            r
        } else {
            CommandResponse::ok(req.id, lines.join("\n"), Value::Null)
        };
        resp.untrusted = any_untrusted;
        if !all_ok {
            resp.ok = false;
            resp.exit_code = 1;
        }
        return resp;
    }

    session.execute(req).await
}

fn init_mismatch_warnings(init: &SessionInitConfig, explicit: &ExplicitInitOptions) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Some(ref p) = explicit.proxy {
        let req_proxy = (p != "direct://").then_some(p.as_str());
        let active_proxy = init.proxy.as_deref().filter(|s| *s != "direct://");
        if req_proxy != active_proxy {
            warnings.push(format!(
                "--proxy ignored: session '{}' is already running (close the session first)",
                init.session
            ));
        }
    }
    if let Some(ref b) = explicit.proxy_bypass {
        if Some(b.as_str()) != init.proxy_bypass.as_deref() {
            warnings.push(format!(
                "--proxy-bypass ignored: session '{}' is already running (close the session first)",
                init.session
            ));
        }
    }
    if let Some(v) = explicit.viewport {
        if Some(v) != init.viewport {
            warnings.push(format!(
                "--viewport {}x{} ignored: session '{}' is already running (close the session first)",
                v.0, v.1, init.session
            ));
        }
    }
    if let Some(dpr) = explicit.device_scale_factor {
        if Some(dpr) != init.device_scale_factor {
            warnings.push(format!(
                "--device-scale-factor {dpr} ignored: session '{}' is already running (close the session first)",
                init.session
            ));
        }
    }
    if let Some(ref ua) = explicit.user_agent {
        if Some(ua.as_str()) != init.user_agent.as_deref() {
            warnings.push(format!(
                "--user-agent ignored: session '{}' is already running (close the session first)",
                init.session
            ));
        }
    }
    warnings
}

fn write_meta(path: &Path, init: &SessionInitConfig, started_at: u64, url: &str) {
    let meta = SessionMeta {
        pid: std::process::id(),
        session: init.session.clone(),
        started_at_unix: started_at,
        ws: init.ws.clone(),
        profile: init.profile.clone(),
        url: url.to_string(),
    };
    if let Ok(bytes) = serde_json::to_vec(&meta) {
        let _ = fs::write(path, bytes);
    }
}

fn cleanup_files(sock: &PathBuf, meta: &PathBuf) {
    let _ = fs::remove_file(sock);
    let _ = fs::remove_file(meta);
}
