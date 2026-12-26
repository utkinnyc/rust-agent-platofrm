//! Fakes and fixtures for tests (feature `testing`).

mod agent;

pub use agent::*;

use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};

use crate::storage::BlobStore;
use crate::time::Clock;

/// Monday 2026-01-05 12:00 UTC.
pub fn start() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 5, 12, 0, 0).unwrap()
}

pub fn clock() -> Clock {
    Clock::fixed(start())
}

/// In-memory blobs signed like `Config::defaults()`.
pub fn blobs(clock: Clock) -> BlobStore {
    let store = Arc::new(object_store::memory::InMemory::new());
    BlobStore::local(
        store,
        "http://localhost:8787",
        &crate::Config::defaults().local_signing_secret,
        clock,
    )
}
