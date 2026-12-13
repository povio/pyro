//! Pyro Studio's core (engine spike): Pyro embedded in-process, driving live frames of an app
//! for an interactive canvas. `engine` is the Rust surface; `ffi` is what Swift sees (UniFFI).

#[cfg(unix)]
pub mod assistant;
#[cfg(unix)]
pub mod backend;
#[cfg(unix)]
pub mod boards;
#[cfg(unix)]
pub mod build;
#[cfg(unix)]
pub mod overview;
#[cfg(unix)]
pub mod demos;
#[cfg(unix)]
pub mod daemon;
pub mod edit;
#[cfg(unix)]
pub mod e2e;
#[cfg(target_os = "macos")]
mod e2e_ffi;
pub mod engine;
pub mod flows;
#[cfg(unix)]
pub mod frames;
pub mod host;
pub mod inspect;
pub mod palette;
pub mod review;
#[cfg(unix)]
pub mod structure;
#[cfg(target_os = "macos")]
mod ffi_error;
#[cfg(target_os = "macos")]
pub mod structure_ffi;
pub mod writeback;
#[cfg(unix)]
pub mod remote;
#[cfg(target_os = "macos")]
mod assistant_ffi;
#[cfg(target_os = "macos")]
mod backend_ffi;
#[cfg(target_os = "macos")]
mod boards_ffi;
#[cfg(target_os = "macos")]
mod build_ffi;
#[cfg(target_os = "macos")]
pub mod ffi;
#[cfg(target_os = "macos")]
mod surface;
#[cfg(unix)]
pub mod states;
#[cfg(target_os = "macos")]
pub mod states_ffi;
#[cfg(target_os = "macos")]
pub mod demos_ffi;
#[cfg(target_os = "macos")]
mod flows_ffi;
#[cfg(target_os = "macos")]
mod review_ffi;
#[cfg(unix)]
pub mod threads;
#[cfg(target_os = "macos")]
pub mod threads_ffi;
#[cfg(unix)]
pub mod workspace;
#[cfg(target_os = "macos")]
mod workspace_ffi;

#[cfg(target_os = "macos")]
uniffi::setup_scaffolding!();
