#![doc = include_str!("../README.md")]

#[macro_use]
mod macros;

pub mod agent;
pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod http;
pub mod ids;
pub mod jobs;
pub mod mcp;
pub mod metrics;
pub mod model;
pub mod storage;
pub mod telemetry;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod time;

pub use config::Config;
pub use error::{Error, Result};
pub use ids::*;
pub use model::*;
pub use schemars;
pub use sqlx;
pub use uuid;
