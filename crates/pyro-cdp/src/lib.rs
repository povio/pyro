//! Chrome DevTools Protocol server for pyro.
//!
//! Protocol behavior follows Lightpanda (lightpanda-io/browser at
//! 2ad38773fd674d3c9cea26a263b814ee46f6ba84, AGPL-3.0-only) and the CDP
//! surface Playwright 1.59 drives; see `docs/automation/` for coverage.
//!
//! The engine-independent protocol lives in `pyro-cdp-protocol` and is
//! re-exported here under the same module paths.

mod conn;
pub mod engine;
#[cfg(unix)]
pub mod fork;
#[doc(hidden)]
pub mod fork_emulated;
#[cfg(not(unix))]
pub use fork_emulated as fork;
#[cfg(unix)]
mod fork_call;
#[cfg(unix)]
mod fork_stats;
#[cfg(not(unix))]
#[allow(dead_code)]
mod fork_stats {
    pub(crate) fn init() -> bool {
        false
    }
    pub(crate) fn child_modules(_stats: pyro_js::ModulePrecompileStats) {}
    pub(crate) fn mark(_name: &str) {}
    pub(crate) fn thread_cpu() -> std::time::Duration {
        std::time::Duration::ZERO
    }
}
pub mod lifetime;
#[cfg(pyro_pgo_training)]
mod pgo_training;
pub mod serve;

pub use pyro_cdp_protocol::{
    fetch_protocol, http, msg, network_protocol, outbox, perf, runtime_protocol, server, target, ws,
};
pub use serve::serve_main;
