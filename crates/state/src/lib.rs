//! Shared, synchronous local state for Teleport. Call these APIs off the UI
//! thread (e.g. Tokio's spawn_blocking). Opening history never starts mDNS.
#![forbid(unsafe_code)]

mod history;
mod nearby;

pub use history::{Direction, History, Transfer};
pub use nearby::{Announcement, Device, announce, discover};
