//! Shared plumbing for every larp crate and tool.
//!
//! * [`effective`]: the requested-vs-effective truth table for picture choices.
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`pacer`]: frame generation's pure picture-timing logic, testable
//!   off Windows.
//! * [`recording`]: the title's recording threads by the PC's processors.

pub mod config;
pub mod diag;
pub mod effective;
pub mod frametime;
pub mod i18n;
pub mod logging;
pub mod pacer;
pub mod pad;
pub mod policy;
pub mod recording;
pub mod switch;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};

/// Native ultrawide output selected and verified by the runner before GPU startup.
pub static NATIVE_OUTPUT: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
