//! `space-daemon`: the core as a local service. Frames reach a browser `<canvas>` as dirty tiles
//! over a loopback WebSocket (protocol in `docs/plans/studio/daemon-protocol.md`).
//!
//! * `proto`: the binary tile message (header, tile table, padded payloads) and its parser.
//! * `encode`: tile encodings (`raw`, `rle`, `deflate`, `png`) and the decoders the tests use.
//! * `hub`: the engine's [`Sink`](crate::engine::Sink), a shadow copy of each frame, and per
//!   connection backpressure: at most N unacked messages per frame, dirty regions coalesced
//!   while the client is behind.
//! * `states`: the `states.*` messages: a project's States over the core's `StatesCore`, and frames that show them.
//! * `dev`: the open project's dev server: found running, or started in the user's login environment, with `devServer` events.
//! * `instances`: other copies of the app (the base branch for Compare, variants), each a git worktree with its own dev server.
//! * `pages`: the app's routes, read from its source (React Router, TanStack Router, Next.js file routes).
//! * `service`: `install`/`uninstall`/`status`/`code` (the macOS LaunchAgent), the pairing code file and the pairing dialog.
//! * `server`: HTTP (`/health`, CORS), the WebSocket upgrade, auth, and the JSON commands.

pub mod dev;
pub mod encode;
pub mod hub;
pub mod instances;
pub mod pages;
pub mod proto;
pub mod server;
pub mod service;
pub mod states;

pub const PROTOCOL: u32 = 1;
