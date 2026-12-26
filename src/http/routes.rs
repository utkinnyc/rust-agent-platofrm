use axum::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use std::sync::Arc;

use super::extract::Json;
use crate::auth::{Auth, AuthDevice, DeviceToken};
use crate::db::Store;
use crate::{Platform, Result, UserId};

pub async fn liveness(State(store): State<Store>) -> (StatusCode, Json<Value>) {
    // Any read is a ping; a random id is simply absent.
    let ok = store.users.get(UserId::new()).await.is_ok();
    let (status, overall, db) = if ok {
        (StatusCode::OK, "ok", "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "degraded", "error")
    };
    let version = env!("CARGO_PKG_VERSION");
    let body = json!({ "status": overall, "version": version, "db": db });
    (status, Json(body))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppleSignInRequest {
    pub identity_token: String,
    pub device_name: String,
    pub platform: Platform,
}

pub async fn apple(
    State(auth): State<Arc<Auth>>,
    Json(r): Json<AppleSignInRequest>,
) -> Result<Json<DeviceToken>> {
    let t = auth.sign_in_with_apple(&r.identity_token, &r.device_name, r.platform);
    Ok(Json(t.await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevSignInRequest {
    pub name: String,
    pub device_name: String,
    pub platform: Platform,
}

pub async fn dev(
    State(auth): State<Arc<Auth>>,
    Json(r): Json<DevSignInRequest>,
) -> Result<Json<DeviceToken>> {
    let t = auth.sign_in_dev(&r.name, &r.device_name, r.platform);
    Ok(Json(t.await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDeviceRequest {
    pub name: String,
    pub platform: Platform,
}

/// A signed-in device mints a token for another (e.g. fsctl).
pub async fn create_device(
    State(auth): State<Arc<Auth>>,
    Extension(who): Extension<AuthDevice>,
    Json(r): Json<CreateDeviceRequest>,
) -> Result<(StatusCode, Json<DeviceToken>)> {
    let t = auth.issue_device(who.user_id, &r.name, r.platform).await?;
    Ok((StatusCode::CREATED, Json(t)))
}
