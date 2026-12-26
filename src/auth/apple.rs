//! Apple identity tokens: RS256 JWTs signed with a key from Apple's JWKS.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::{Error, Result};
use async_trait::async_trait;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Deserializer};
use tracing::Instrument;

const ISSUER: &str = "https://appleid.apple.com";
const JWKS_URL: &str = "https://appleid.apple.com/auth/keys";

#[async_trait]
pub trait AppleKeys: Send + Sync {
    async fn key(&self, kid: &str) -> Result<Option<DecodingKey>>;
}

#[derive(Default, Clone)]
pub struct StaticAppleKeys(pub HashMap<String, DecodingKey>);

#[async_trait]
impl AppleKeys for StaticAppleKeys {
    async fn key(&self, kid: &str) -> Result<Option<DecodingKey>> {
        Ok(self.0.get(kid).cloned())
    }
}

/// Refetched on an unknown `kid` at most once a minute, so junk tokens can't hammer Apple.
#[derive(Default)]
pub struct AppleJwks {
    http: reqwest::Client,
    cache: tokio::sync::Mutex<(HashMap<String, DecodingKey>, Option<Instant>)>,
}

#[async_trait]
impl AppleKeys for AppleJwks {
    async fn key(&self, kid: &str) -> Result<Option<DecodingKey>> {
        let mut cache = self.cache.lock().await;
        let (keys, fetched) = &mut *cache;
        if !keys.contains_key(kid) && fetched.is_none_or(|t| t.elapsed() > Duration::from_secs(60))
        {
            *fetched = Some(Instant::now());
            let fail = |e: reqwest::Error| Error::Internal(format!("fetching Apple keys: {e}"));
            let fetch = async {
                let res = self.http.get(JWKS_URL).timeout(Duration::from_secs(10));
                res.send().await?.error_for_status()?.json::<JwkSet>().await
            };
            let set = fetch
                .instrument(tracing::info_span!("apple.jwks_fetch"))
                .await
                .map_err(fail)?;
            *keys = set
                .keys
                .iter()
                .filter_map(|k| Some((k.common.key_id.clone()?, DecodingKey::from_jwk(k).ok()?)))
                .collect();
        }
        Ok(keys.get(kid).cloned())
    }
}

#[derive(Debug, Deserialize)]
pub struct AppleClaims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    /// Apple sends `true` or `"true"`.
    #[serde(default, deserialize_with = "bool_or_string")]
    pub email_verified: bool,
}

fn bool_or_string<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum B {
        Bool(bool),
        Str(String),
    }
    Ok(match B::deserialize(d)? {
        B::Bool(b) => b,
        B::Str(s) => s == "true",
    })
}

pub async fn verify(
    keys: &dyn AppleKeys,
    client_ids: &[String],
    token: &str,
) -> Result<AppleClaims> {
    let kid = jsonwebtoken::decode_header(token)
        .ok()
        .and_then(|h| h.kid)
        .ok_or(Error::Unauthorized)?;
    let key = keys.key(&kid).await?.ok_or(Error::Unauthorized)?;
    let mut v = Validation::new(Algorithm::RS256);
    v.set_issuer(&[ISSUER]);
    v.set_audience(client_ids);
    v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    jsonwebtoken::decode::<AppleClaims>(token, &key, &v)
        .map(|d| d.claims)
        .map_err(|_| Error::Unauthorized)
}
