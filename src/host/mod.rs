//! Remote host support: the protocol, the hub that tracks hosts, and the
//! client that runs on a Mac.

pub mod client;
pub mod protocol;

use std::sync::Arc;
use tokio::sync::Notify;

/// Tracks connected hosts, dispatches calls and collects results.
#[derive(Debug)]
pub struct Hub {
    changed: Notify,
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            changed: Notify::new(),
        })
    }

    /// A `Notify` that fires when a host connects or a permit is dropped.
    pub const fn changed(&self) -> &Notify {
        &self.changed
    }
}
