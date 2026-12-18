//! End-to-end integration tests for Pyro's native `agent-browser`-compatible CLI
//! and per-session Unix-socket daemon.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;

use serde_json::Value;

fn pyro_bin() -> &'static str {
    env!("CARGO_BIN_EXE_pyro")
}

struct TestEnv {
    root: PathBuf,
    session_dir: PathBuf,
    profile_dir: PathBuf,
    output_dir: PathBuf,
}

impl TestEnv {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "pyro-agent-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let session_dir = root.join("sessions");
        let profile_dir = root.join("profiles");
        let output_dir = root.join("out");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::create_dir_all(&output_dir).unwrap();
        Self {
            root,
            session_dir,
            profile_dir,
            output_dir,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(pyro_bin())
            .args(args)
            .env("PYRO_SESSION_DIR", &self.session_dir)
            .env("PYRO_PROFILE_DIR", &self.profile_dir)
            .output()
            .expect("spawn pyro")
    }

    fn run_stdin(&self, args: &[&str], stdin_data: &str) -> Output {
        let mut child = Command::new(pyro_bin())
            .args(args)
            .env("PYRO_SESSION_DIR", &self.session_dir)
            .env("PYRO_PROFILE_DIR", &self.profile_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pyro");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(stdin_data.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = self.run(&["close", "--all"]);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Tiny multi-request local HTTP server for deterministic offline tests.
fn start_test_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || serve_one(stream));
        }
    });
    format!("http://{addr}")
}

fn serve_one(mut stream: std::net::TcpStream) {
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");

    let (status, ctype, body) = match path {
        "/" => (
            "200 OK",
            "text/html; charset=utf-8",
            r#"<!doctype html>
<html>
<head><title>Pyro Agent Test</title></head>
<body>
  <h1>Login Form</h1>
  <label for="email">Email</label>
  <input id="email" type="text" placeholder="you@example.com" />
  <button id="submit" onclick="
    const v = document.getElementById('email').value;
    document.getElementById('status').textContent = 'Hello ' + v;
    localStorage.setItem('user', v);
    console.log('submitted:' + v);
  ">Sign in</button>
  <div id="status">Waiting</div>
  <a href="/next">Next Page</a>
</body>
</html>"#,
        ),
        "/next" => (
            "200 OK",
            "text/html; charset=utf-8",
            r#"<!doctype html>
<html>
<head><title>Next Page</title></head>
<body>
  <h1>Second Page</h1>
  <p id="msg">Arrived on next</p>
</body>
</html>"#,
        ),
        _ => ("404 Not Found", "text/plain", "not found"),
    };

    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn stdout_str(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn stderr_str(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).trim().to_string()
}

fn assert_ok(o: &Output, ctx: &str) -> String {
    assert!(
        o.status.success(),
        "{ctx} failed (code {:?})\nstdout: {}\nstderr: {}",
        o.status.code(),
        stdout_str(o),
        stderr_str(o)
    );
    stdout_str(o)
}

#[test]
fn full_agent_browser_workflow() {
    let base = start_test_server();
    let env = TestEnv::new("workflow");
    let sess = "wf1";

    // 1. Open URL (auto-spawns daemon)
    let out = assert_ok(&env.run(&["--session", sess, "open", &base]), "open");
    assert!(out.contains("Pyro Agent Test"), "unexpected open output: {out}");

    // 2. Interactive snapshot with @eN refs
    let snap = assert_ok(&env.run(&["--session", sess, "snapshot", "-i", "--json"]), "snapshot -i");
    let snap_json: Value = serde_json::from_str(&snap).unwrap();
    assert_eq!(snap_json["ok"], true);
    let refs = snap_json["data"]["refs"].as_object().unwrap();
    let email_ref = refs
        .iter()
        .find(|(_, v)| v["role"] == "textbox")
        .map(|(k, _)| format!("@{k}"))
        .expect("textbox ref not found");
    let btn_ref = refs
        .iter()
        .find(|(_, v)| v["role"] == "button")
        .map(|(k, _)| format!("@{k}"))
        .expect("button ref not found");

    // 3. Fill + click by @ref
    assert_ok(&env.run(&["--session", sess, "fill", &email_ref, "alice@pyro.dev"]), "fill");
    assert_ok(&env.run(&["--session", sess, "click", &btn_ref]), "click");

    // 4. Verify DOM update via `get text`, `is visible`, and `eval`
    let status = assert_ok(&env.run(&["--session", sess, "get", "text", "#status"]), "get text");
    assert_eq!(status, "Hello alice@pyro.dev");

    let vis = assert_ok(&env.run(&["--session", sess, "is", "visible", "#status"]), "is visible");
    assert_eq!(vis, "true");

    let eval_out = assert_ok(&env.run(&["--session", sess, "eval", "document.title"]), "eval");
    assert_eq!(eval_out, "Pyro Agent Test");

    // 5. Diff snapshot (take baseline full snapshot, mutate, diff)
    assert_ok(&env.run(&["--session", sess, "snapshot", "-c"]), "baseline snapshot");
    assert_ok(
        &env.run(&["--session", sess, "eval", "document.getElementById('status').textContent = 'Updated!'"]),
        "mutate",
    );
    let diff = assert_ok(&env.run(&["--session", sess, "diff", "snapshot", "-c"]), "diff snapshot");
    assert!(diff.contains("Updated!"), "diff should contain Updated!: {diff}");

    // 6. Bounding box (CSS + device pixels) & screenshot + annotated screenshot
    let box_json_str = assert_ok(
        &env.run(&["--session", sess, "get", "box", "#submit", "--json"]),
        "get box",
    );
    let box_json: Value = serde_json::from_str(&box_json_str).unwrap();
    assert!(box_json["data"]["css"]["width"].as_f64().unwrap() > 0.0);
    assert!(box_json["data"]["device"]["width"].as_f64().unwrap() > 0.0);

    let shot_path = env.output_dir.join("page.png");
    assert_ok(
        &env.run(&["--session", sess, "screenshot", shot_path.to_str().unwrap()]),
        "screenshot",
    );
    assert!(Path::new(&shot_path).metadata().unwrap().len() > 100);

    let ann_path = env.output_dir.join("annotated.png");
    assert_ok(
        &env.run(&["--session", sess, "screenshot", ann_path.to_str().unwrap(), "--annotate"]),
        "screenshot --annotate",
    );
    assert!(Path::new(&ann_path).metadata().unwrap().len() > 100);

    // 7. Storage, console, tabs, find, and batch
    let ls = assert_ok(&env.run(&["--session", sess, "storage", "local", "get", "user"]), "storage get");
    assert_eq!(ls, "alice@pyro.dev");

    let con = assert_ok(&env.run(&["--session", sess, "console"]), "console");
    assert!(con.contains("submitted:alice@pyro.dev"), "console output: {con}");

    assert_ok(&env.run(&["--session", sess, "find", "role", "link", "click"]), "find role click");
    let next_url = assert_ok(&env.run(&["--session", sess, "get", "url"]), "get url");
    assert!(next_url.ends_with("/next"), "expected /next, got {next_url}");

    let batch_out = assert_ok(
        &env.run_stdin(&["--session", sess, "batch"], "get title\nget text #msg\n"),
        "batch",
    );
    assert!(batch_out.contains("Next Page"));
    assert!(batch_out.contains("Arrived on next"));

    // 8. State save/load and profile save/list
    let state_file = env.output_dir.join("state.json");
    assert_ok(
        &env.run(&["--session", sess, "state", "save", state_file.to_str().unwrap()]),
        "state save",
    );
    assert!(state_file.exists());

    assert_ok(&env.run(&["--session", sess, "profile", "save", "alice"]), "profile save");
    let plist = assert_ok(&env.run(&["--session", sess, "profile", "list"]), "profile list");
    assert!(plist.contains("alice"), "profile list: {plist}");

    // 9. Sessions list & close
    let slist = assert_ok(&env.run(&["sessions"]), "sessions");
    assert!(slist.contains(sess), "sessions list: {slist}");

    assert_ok(&env.run(&["--session", sess, "close"]), "close");
}

#[test]
fn security_policies_and_immutability() {
    let base = start_test_server();
    let env = TestEnv::new("security");
    let sess = "sec1";

    // Start session locked to `base`, confined output-dir, and `-evaluate` capability off.
    assert_ok(
        &env.run(&[
            "--session",
            sess,
            "--allowed-origins",
            &base,
            "--output-dir",
            env.output_dir.to_str().unwrap(),
            "--caps",
            "-evaluate",
            "open",
            &base,
        ]),
        "open allowed origin",
    );

    // Disallowed origin is rejected.
    let blocked = env.run(&["--session", sess, "open", "https://example.com"]);
    assert!(!blocked.status.success(), "expected disallowed origin to fail");
    assert!(stderr_str(&blocked).contains("not in allowed list"));

    // Disabled capability (`-evaluate`) is rejected.
    let eval_denied = env.run(&["--session", sess, "eval", "1+1"]);
    assert!(!eval_denied.status.success(), "expected eval to be blocked by --caps -evaluate");

    // Attempting to change `--allowed-origins` mid-session is rejected with exit code 2.
    let tamper = env.run(&[
        "--session",
        sess,
        "--allowed-origins",
        "https://evil.example",
        "get",
        "url",
    ]);
    assert_eq!(tamper.status.code(), Some(2));
    assert!(stderr_str(&tamper).contains("cannot change --allowed-origins"));

    // Path traversal outside `--output-dir` is rejected.
    let escape = env.run(&["--session", sess, "screenshot", "../escape.png"]);
    assert!(!escape.status.success());
    assert!(stderr_str(&escape).contains("escapes --output-dir"));

    // `--fence` wraps untrusted page content.
    let fenced = assert_ok(&env.run(&["--session", sess, "--fence", "get", "text", "h1"]), "fenced get");
    assert!(fenced.contains("<<<untrusted-page-content-"));
    assert!(fenced.contains("Login Form"));

    assert_ok(&env.run(&["--session", sess, "close"]), "close");
}

#[test]
fn cli_global_flags_version_help_and_broken_pipe() {
    let env = TestEnv::new("cli-flags");

    // #583: -V, global flags before version/help, --json version, concise unknown command
    let v_short = assert_ok(&env.run(&["-V"]), "-V");
    assert!(v_short.contains("pyro "), "unexpected -V: {v_short}");

    let v_after_global = assert_ok(
        &env.run(&["--session", "s1", "--json", "version"]),
        "--session s1 --json version",
    );
    let vj: Value = serde_json::from_str(&v_after_global).unwrap();
    assert!(vj["version"].as_str().is_some(), "missing version in JSON: {vj}");

    let help_after_global = assert_ok(
        &env.run(&["-s", "s1", "--help"]),
        "-s s1 --help",
    );
    assert!(help_after_global.contains("usage: pyro"));

    let unknown = env.run(&["nonexistent-cmd"]);
    assert_eq!(unknown.status.code(), Some(2));
    let err = stderr_str(&unknown);
    assert!(err.contains("unknown command 'nonexistent-cmd'"), "err: {err}");
    assert!(err.lines().count() <= 3, "expected concise error, got: {err}");

    // #574: run-js rejects unknown -* flags unless after --
    let bad_flag = env.run(&["run-js", "--not-a-flag"]);
    assert_eq!(bad_flag.status.code(), Some(2));
    assert!(stderr_str(&bad_flag).contains("unexpected argument --not-a-flag"));

    // #584: broken pipe on --help exits 0 without panic
    let mut child = Command::new(pyro_bin())
        .arg("--help")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "broken pipe should exit 0, got {:?}, stderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn fence_session_locked_and_init_mismatch_warnings() {
    let base = start_test_server();
    let env = TestEnv::new("fence-lock");
    let sess = "fl1";

    // #585: start session with --fence; subsequent command without --fence must still fence.
    assert_ok(
        &env.run(&["-s", sess, "--fence", "--viewport", "800x600", "open", &base]),
        "open with --fence",
    );
    let fenced = assert_ok(&env.run(&["-s", sess, "get", "text", "h1"]), "fenced without flag");
    assert!(
        fenced.contains("<<<untrusted-page-content-"),
        "expected session-locked fence, got: {fenced}"
    );
    assert!(fenced.contains("Login Form"));

    // #574: mismatched --viewport / --proxy on running session emits warning to stderr.
    let mismatch = env.run(&["-s", sess, "--viewport", "1024x768", "get", "url"]);
    assert!(mismatch.status.success());
    let err = stderr_str(&mismatch);
    assert!(
        err.contains("warning:") && err.contains("--viewport"),
        "expected mismatch warning, got: {err}"
    );

    assert_ok(&env.run(&["-s", sess, "close"]), "close");
}

#[test]
fn daemon_init_stdin_hides_credentials_and_reports_errors() {
    let env = TestEnv::new("init-stdin");
    let sess = "cred1";

    // #575: proxy credentials passed via --proxy are sent over stdin, not argv,
    // and daemon starts cleanly for about:blank / eval.
    let out = assert_ok(
        &env.run(&[
            "-s",
            sess,
            "--proxy",
            "http://alice:supersecret@127.0.0.1:19999",
            "js",
            "1 + 2",
        ]),
        "js with proxy credentials",
    );
    assert_eq!(out, "3");
    assert_ok(&env.run(&["-s", sess, "close"]), "close");

    // #575: invalid --init-stdin exits 2 cleanly.
    let bad = env.run_stdin(&["__daemon", "--init-stdin"], "{not-json");
    assert_eq!(bad.status.code(), Some(2));
    assert!(stderr_str(&bad).contains("invalid init config"));
}
