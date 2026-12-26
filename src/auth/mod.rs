//! Sign in with Apple and device tokens; `http::routes` wraps these.

pub mod apple;
pub mod identities;

use std::sync::Arc;

use crate::db::Store;
use crate::time::Clock;
use crate::*;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub use apple::{AppleJwks, AppleKeys, StaticAppleKeys};
pub use identities::{Identities, Identity};

const APPLE: &str = "apple";
const DEV: &str = "dev";

/// Tokens are stored only as this hash.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// 64 hex chars, 244 random bits.
pub fn generate_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthDevice {
    pub device_id: DeviceId,
    pub user_id: UserId,
}

#[derive(Debug, Serialize)]
pub struct DeviceToken {
    pub device_id: DeviceId,
    pub token: String,
}

pub struct Auth {
    pub store: Store,
    pub clock: Clock,
    pub identities: Identities,
    pub apple_keys: Arc<dyn AppleKeys>,
    pub config: Arc<Config>,
}

impl Auth {
    pub async fn authenticate(&self, token: &str) -> Result<Option<AuthDevice>> {
        let devices = &self.store.devices;
        let Some(d) = devices
            .find_active_by_token_hash(&hash_token(token))
            .await?
        else {
            return Ok(None);
        };
        if let Err(e) = devices.touch_last_seen(d.id, self.clock.now()).await {
            tracing::warn!(device_id = %d.id, error = %e, "touch_last_seen failed");
        }
        Ok(Some(AuthDevice {
            device_id: d.id,
            user_id: d.user_id,
        }))
    }

    pub async fn issue_device(
        &self,
        user_id: UserId,
        name: &str,
        platform: Platform,
    ) -> Result<DeviceToken> {
        let name = check_device_name(name)?;
        let mut token = generate_token();
        if platform == Platform::WatchOs {
            token.truncate(20); // 80 random bits; easier on the watch
        }
        let device = Device {
            id: DeviceId::new(),
            user_id,
            name: name.to_owned(),
            platform,
            token_hash: hash_token(&token),
            created_at: self.clock.now(),
            last_seen_at: None,
            revoked_at: None,
            attrs: Attrs::new(),
        };
        self.store.devices.insert(&device).await?;
        Ok(DeviceToken {
            device_id: device.id,
            token,
        })
    }

    pub async fn sign_in_with_apple(
        &self,
        identity_token: &str,
        device_name: &str,
        platform: Platform,
    ) -> Result<DeviceToken> {
        // Before verifying: a first sign-in links the Apple ID, so fail before that.
        check_device_name(device_name)?;
        let c = apple::verify(
            self.apple_keys.as_ref(),
            &self.config.apple_client_ids,
            identity_token,
        )
        .await?;
        let user = match self.identities.find(APPLE, &c.sub).await? {
            Some(i) => i.user_id,
            None => {
                let user = self.new_user(None).await?;
                let email = c.email.as_deref().map(str::to_lowercase);
                self.link(APPLE, c.sub, user, email).await?;
                user
            }
        };
        let t = self.issue_device(user, device_name, platform).await?;
        tracing::info!(device_id = %t.device_id, %platform, "signed in with Apple");
        Ok(t)
    }

    /// One user per name (case-insensitive), created on first use. Routed only with `DEV_SIGN_IN`.
    pub async fn sign_in_dev(
        &self,
        name: &str,
        device_name: &str,
        platform: Platform,
    ) -> Result<DeviceToken> {
        check_device_name(device_name)?;
        let name = name.trim();
        if !(1..=100).contains(&name.chars().count()) {
            return Err(Error::invalid("name must be 1..=100 characters"));
        }
        let subject = name.to_lowercase();
        let user = match self.identities.find(DEV, &subject).await? {
            Some(i) => i.user_id,
            None => {
                let user = self.new_user(Some(name.to_owned())).await?;
                self.link(DEV, subject, user, None).await?;
                user
            }
        };
        let t = self.issue_device(user, device_name, platform).await?;
        tracing::info!(device_id = %t.device_id, %platform, "dev sign-in");
        Ok(t)
    }

    async fn new_user(&self, display_name: Option<String>) -> Result<UserId> {
        let u = User {
            display_name,
            ..User::new(&self.config.tz, self.clock.now())
        };
        self.store.users.insert(&u).await?;
        Ok(u.id)
    }

    async fn link(
        &self,
        provider: &str,
        subject: String,
        user_id: UserId,
        email: Option<String>,
    ) -> Result<()> {
        self.identities
            .insert(&Identity {
                provider: provider.into(),
                subject,
                user_id,
                email,
                created_at: self.clock.now(),
            })
            .await
    }
}

fn check_device_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if (1..=100).contains(&name.chars().count()) {
        Ok(name)
    } else {
        Err(Error::invalid("device name must be 1..=100 characters"))
    }
}
