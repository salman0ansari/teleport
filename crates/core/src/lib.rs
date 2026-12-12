//! Teleport file and directory transfer. Tickets are secret bearer capabilities.
//! Keep the Share alive until all intended recipients have finished.
mod manifest;
mod receive;
mod transport;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub use receive::receive;
pub use transport::{Share, share};

#[derive(Clone, Debug)]
pub struct Options {
    /// Only private/link-local and loopback IP addresses; no public relays.
    pub local_only: bool,
    /// Lifetime of a new share, starting after the initial scan and binding.
    pub expires: Duration,
    /// Aggregate payload bytes per second across workers, per process operation.
    pub limit_bps: Option<u64>,
    /// Number of concurrent chunk requests, from 1 through 16.
    pub parallelism: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            local_only: false,
            expires: Duration::from_secs(3600),
            limit_bps: None,
            parallelism: 4,
        }
    }
}
impl Options {
    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=16).contains(&self.parallelism),
            "parallelism must be 1–16"
        );
        ensure!(
            !self.expires.is_zero() && self.expires <= Duration::from_secs(365 * 86400),
            "expiry must be positive and no more than one year"
        );
        ensure!(self.limit_bps != Some(0), "rate limit must be positive");
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub files: usize,
    pub bytes: u64,
    pub names: Vec<String>,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub total: u64,
    /// Includes reused verified bytes.
    pub completed: u64,
    pub reused: u64,
}
