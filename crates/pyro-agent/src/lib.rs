//! `pyro-agent`: Native Rust `agent-browser`-compatible CLI and per-session daemon for Pyro.

#[cfg(unix)]
pub mod annotate;
#[cfg(unix)]
pub mod cdp_client;
#[cfg(unix)]
pub mod cli;
#[cfg(unix)]
pub mod client;
#[cfg(unix)]
pub mod daemon;
#[cfg(unix)]
pub mod profiles;
#[cfg(unix)]
pub mod protocol;
#[cfg(unix)]
pub mod security;
#[cfg(unix)]
pub mod session;
#[cfg(unix)]
pub mod snapshot;

#[cfg(unix)]
pub use cli::{try_run, AGENT_COMMANDS_HELP};

#[cfg(not(unix))]
pub const AGENT_COMMANDS_HELP: &str = "";

#[cfg(not(unix))]
pub fn try_run(_args: &[String]) -> Option<std::process::ExitCode> {
    None
}
