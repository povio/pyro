//! `pyro-agent`: Native Rust `agent-browser`-compatible CLI and per-session daemon for Pyro.

pub mod annotate;
pub mod cdp_client;
pub mod cli;
pub mod client;
pub mod daemon;
pub mod profiles;
pub mod protocol;
pub mod security;
pub mod session;
pub mod snapshot;

pub use cli::{try_run, AGENT_COMMANDS_HELP};
