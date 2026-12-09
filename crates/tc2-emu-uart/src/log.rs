//! Where messages are in the UART's log. Every device's log takes its sequence numbers from
//! one counter, so a place in the log means the same whichever device is plugged in.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A message's place in the UART's log. Counts up from 1 for as long as the emulator runs,
/// so a test can read only what came after a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LogSeq(u64);

impl LogSeq {
    /// Before the first message: reading after it gives the whole log.
    pub const START: Self = Self(0);
    /// After every message: reading after it gives none of the log.
    pub const END: Self = Self(u64::MAX);
}

/// Hands out the next [`LogSeq`]. Clones share the count.
#[derive(Debug, Clone, Default)]
pub struct Sequence(Arc<AtomicU64>);

impl Sequence {
    pub fn next(&self) -> LogSeq {
        LogSeq(self.0.fetch_add(1, Ordering::Relaxed) + 1)
    }
}
