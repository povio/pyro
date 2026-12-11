//! Pyro Studio's core (engine spike): Pyro embedded in-process, driving live frames of an app
//! for an interactive canvas. `engine` is the Rust surface; `ffi` is what Swift sees (UniFFI).

pub mod engine;
#[cfg(target_os = "macos")]
mod ffi;
#[cfg(target_os = "macos")]
mod surface;

#[cfg(target_os = "macos")]
uniffi::setup_scaffolding!();
