use std::time::Duration;

use crate::{DeviceId, Error};
use axum::body::Body;
use axum::extract::Request;
use axum::response::IntoResponse;
use governor::clock::QuantaInstant;
use governor::middleware::NoOpMiddleware;
use tower_governor::GovernorLayer;
use tower_governor::errors::GovernorError;
use tower_governor::governor::GovernorConfigBuilder;
use tower_governor::key_extractor::KeyExtractor;

use crate::Config;
use crate::auth::AuthDevice;

/// Buckets per device; unauthenticated requests (public sign-in) share one.
#[derive(Clone)]
pub struct DeviceKey;

impl KeyExtractor for DeviceKey {
    type Key = DeviceId;

    fn extract<T>(&self, req: &Request<T>) -> Result<DeviceId, GovernorError> {
        Ok(req
            .extensions()
            .get::<AuthDevice>()
            .map_or(DeviceId(Default::default()), |d| d.device_id))
    }
}

/// tower_governor, answering 429 in the contract's error format. Goes after auth.
pub fn rate_limit(cfg: &Config) -> GovernorLayer<DeviceKey, NoOpMiddleware<QuantaInstant>, Body> {
    let config = GovernorConfigBuilder::default()
        .key_extractor(DeviceKey)
        .period(Duration::from_secs_f64(1.0 / cfg.api_rate_per_sec))
        .burst_size(cfg.api_rate_burst)
        .finish()
        .expect("rate limit burst and rate are > 0");
    GovernorLayer::new(config).error_handler(|e| match e {
        GovernorError::TooManyRequests { wait_time, .. } => {
            Error::rate_limited("too many requests from this device", wait_time).into_response()
        }
        other => Error::Internal(other.to_string()).into_response(),
    })
}
