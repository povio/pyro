//! The fork server of a workspace: one `pyro serve --fork` process, started when the first
//! State is materialized, restarted when the workspace's dev server URL changes, signalled as a
//! whole process group on shutdown, and watching this process (`PYRO_PARENT_PID`) so that it
//! does not outlive the app even when the app is killed.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::remote::{LogBuf, Server};

/// Where the server is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ServerPhase {
    /// No app URL, or not started yet (it starts with the first use).
    Stopped,
    Starting,
    Running,
    /// It did not start or it died; the next use tries again.
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ServerStatus {
    pub phase: ServerPhase,
    /// The dev server URL the server's States load.
    pub app_url: Option<String>,
    pub pid: Option<u32>,
    pub message: String,
    /// How many times it was started since this object was made.
    pub starts: u32,
}

struct Inner {
    bin: Option<PathBuf>,
    app_url: Option<String>,
    server: Option<Arc<Server>>,
    phase: ServerPhase,
    message: String,
    starts: u32,
    /// Counts the processes: a cache keyed to an earlier one is void.
    epoch: u64,
}

/// One per workspace.
pub struct ForkServer {
    inner: Mutex<Inner>,
    log: LogBuf,
}

/// The `pyro` binary: `PYRO_BIN`, the one next to this executable, or this repository's own
/// build (newest of `target/{release,test-fast,debug}/pyro`) in development.
pub fn find_pyro() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("PYRO_BIN") {
        let p = PathBuf::from(p);
        return if p.is_file() { Ok(p) } else { Err(format!("PYRO_BIN={} is not a file", p.display())) };
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for candidate in [dir.join("pyro"), dir.join("../Resources/pyro"), dir.join("../MacOS/pyro")] {
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| repo.join("target"));
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for profile in ["release", "test-fast", "debug"] {
        let p = target.join(profile).join("pyro");
        if let Ok(m) = std::fs::metadata(&p) {
            let t = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(b, _)| t > *b) {
                best = Some((t, p));
            }
        }
    }
    best.map(|(_, p)| p).ok_or_else(|| "no pyro binary: set PYRO_BIN, or put `pyro` next to the app".to_owned())
}

impl ForkServer {
    pub fn new(bin: Option<PathBuf>) -> ForkServer {
        ForkServer {
            inner: Mutex::new(Inner { bin, app_url: None, server: None, phase: ServerPhase::Stopped, message: String::new(), starts: 0, epoch: 0 }),
            log: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// The URL of the workspace's dev server. A different one stops the server (it starts
    /// again with the next [`ForkServer::server`]); returns whether it did.
    pub fn set_app_url(&self, url: Option<&str>) -> bool {
        let mut i = self.inner.lock().unwrap();
        if i.app_url.as_deref() == url {
            return false;
        }
        i.app_url = url.map(str::to_owned);
        let had = i.server.take().is_some();
        i.epoch += 1;
        i.phase = ServerPhase::Stopped;
        i.message = if had { "restarting for another app URL".into() } else { String::new() };
        had
    }

    pub fn app_url(&self) -> Option<String> {
        self.inner.lock().unwrap().app_url.clone()
    }

    /// The running server and the epoch it belongs to; starts it when it is not running (also
    /// when it died: a new epoch then).
    pub fn server(&self) -> Result<(Arc<Server>, u64), String> {
        let mut i = self.inner.lock().unwrap();
        if let Some(s) = &i.server {
            if s.alive() {
                return Ok((s.clone(), i.epoch));
            }
            i.server = None;
            i.epoch += 1;
            i.message = "the server died; started again".into();
            self.log.lock().unwrap().push_back("pyro-studio: the fork server died".into());
        }
        if i.app_url.is_none() {
            return Err("the workspace has no dev server URL".into());
        }
        i.phase = ServerPhase::Starting;
        let bin = match i.bin.clone() {
            Some(b) => b,
            None => find_pyro().inspect_err(|e| {
                i.phase = ServerPhase::Failed;
                i.message.clone_from(e);
            })?,
        };
        match Server::spawn_logged(&bin, Some(self.log.clone())) {
            Ok(s) => {
                let s = Arc::new(s);
                i.server = Some(s.clone());
                i.phase = ServerPhase::Running;
                i.starts += 1;
                i.epoch += 1;
                i.message = format!("{}", bin.display());
                Ok((s, i.epoch))
            }
            Err(e) => {
                i.phase = ServerPhase::Failed;
                i.message.clone_from(&e);
                Err(e)
            }
        }
    }

    pub fn epoch(&self) -> u64 {
        self.inner.lock().unwrap().epoch
    }

    /// Phase and details; notices a server that died.
    pub fn status(&self) -> ServerStatus {
        let mut i = self.inner.lock().unwrap();
        if i.server.as_ref().is_some_and(|s| !s.alive()) {
            i.server = None;
            i.phase = ServerPhase::Failed;
            i.message = "the server died".into();
        }
        ServerStatus { phase: i.phase, app_url: i.app_url.clone(), pid: i.server.as_ref().map(|s| s.pid()), message: i.message.clone(), starts: i.starts }
    }

    /// The server's recent stderr, oldest first.
    pub fn logs(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().cloned().collect()
    }

    /// Stops the server and everything it forked.
    pub fn stop(&self) {
        let mut i = self.inner.lock().unwrap();
        if i.server.take().is_some() {
            i.epoch += 1;
        }
        i.phase = ServerPhase::Stopped;
    }
}

impl Drop for ForkServer {
    fn drop(&mut self) {
        self.stop();
    }
}
