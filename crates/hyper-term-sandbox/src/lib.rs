//! Operating-system enforcement backends for explicit Agent operations.
//!
//! This crate is intentionally separate from the PTY and renderer layers. A
//! backend either compiles an enforced launch plan or fails closed; it never
//! silently falls back to an ordinary process spawn.

mod lima;
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod native;
mod worktree;

pub use lima::*;
#[cfg(any(target_os = "linux", test))]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
pub use native::*;
pub use worktree::*;
