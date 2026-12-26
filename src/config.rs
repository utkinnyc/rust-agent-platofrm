//! Runtime configuration from the environment.

use std::time::Duration;

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageBackend {
    Local,
    R2,
}

#[derive(Clone, PartialEq, Eq)]
pub struct R2Config {
    pub account_id: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

impl std::fmt::Debug for R2Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("R2Config")
            .field("account_id", &self.account_id)
            .field("bucket", &self.bucket)
            .field("access_key_id", &"<redacted>")
            .field("secret_access_key", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, PartialEq)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub mcp_port: u16,
    pub public_base_url: String,
    pub database_url: String,
    pub storage_backend: StorageBackend,
    pub local_storage_dir: String,
    pub local_signing_secret: String,
    pub r2: Option<R2Config>,
    pub claude_bin: String,
    pub plugin_dir: Option<String>,
    pub agent_model: String,
    pub agent_max_turns: u32,
    pub agent_timeout: Duration,
    pub max_concurrent_jobs: u32,
    pub daily_job_cap: u32,
    pub daily_budget_usd: f64,
    pub upload_max_bytes: u64,
    pub upload_url_ttl: Duration,
    pub tz: String,
    pub api_rate_burst: u32,
    pub api_rate_per_sec: f64,
    pub api_json_body_limit: usize,
    pub apple_client_ids: Vec<String>,
    /// `POST /v1/auth/dev`: sign in as any named test user, no Apple. Local dev only.
    pub dev_sign_in: bool,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("port", &self.port)
            .field("storage_backend", &self.storage_backend)
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Empty values count as unset.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let get = |k: &str| get(k).filter(|v| !v.trim().is_empty());
        let s = |k: &str, d: &str| get(k).unwrap_or_else(|| d.to_string());
        fn num<T: std::str::FromStr>(
            get: impl Fn(&str) -> Option<String>,
            k: &str,
            d: T,
        ) -> Result<T> {
            get(k).map_or(Ok(d), |v| {
                v.trim()
                    .parse()
                    .map_err(|_| Error::Config(format!("{k}={v:?} is not a valid number")))
            })
        }

        let storage_backend = match s("STORAGE_BACKEND", "local").as_str() {
            "local" => StorageBackend::Local,
            "r2" => StorageBackend::R2,
            other => {
                return Err(Error::Config(format!(
                    "STORAGE_BACKEND={other:?} (expected local|r2)"
                )));
            }
        };
        let r2 = if storage_backend == StorageBackend::R2 {
            let req = |k: &str| {
                get(k).ok_or_else(|| {
                    Error::Config(format!("{k} is required when STORAGE_BACKEND=r2"))
                })
            };
            Some(R2Config {
                account_id: req("R2_ACCOUNT_ID")?,
                bucket: req("R2_BUCKET")?,
                access_key_id: req("R2_ACCESS_KEY_ID")?,
                secret_access_key: req("R2_SECRET_ACCESS_KEY")?,
            })
        } else {
            None
        };

        let dev_sign_in = match get("DEV_SIGN_IN").as_deref().map(str::trim) {
            None | Some("false") => false,
            Some("true") => true,
            Some(v) => {
                return Err(Error::Config(format!(
                    "DEV_SIGN_IN={v:?} (expected true|false)"
                )));
            }
        };
        let port: u16 = num(get, "PORT", 8787)?;
        let cfg = Self {
            host: s("HOST", "127.0.0.1"),
            port,
            mcp_port: num(get, "MCP_PORT", 8788)?,
            public_base_url: s("PUBLIC_BASE_URL", &format!("http://localhost:{port}"))
                .trim_end_matches('/')
                .to_string(),
            database_url: s("DATABASE_URL", "sqlite://data/platform.db"),
            storage_backend,
            local_storage_dir: s("LOCAL_STORAGE_DIR", "data/blobs"),
            local_signing_secret: get("LOCAL_SIGNING_SECRET")
                .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()),
            r2,
            claude_bin: s("CLAUDE_BIN", "claude"),
            plugin_dir: get("AGENT_PLUGIN_DIR"),
            agent_model: s("AGENT_MODEL", "sonnet"),
            agent_max_turns: num(get, "AGENT_MAX_TURNS", 30)?,
            agent_timeout: Duration::from_secs(num(get, "AGENT_TIMEOUT_SECS", 600)?),
            max_concurrent_jobs: num(get, "MAX_CONCURRENT_JOBS", 1)?,
            daily_job_cap: num(get, "DAILY_JOB_CAP", 60)?,
            daily_budget_usd: num(get, "DAILY_BUDGET_USD", 5.0)?,
            upload_max_bytes: num(get, "UPLOAD_MAX_BYTES", 200 * 1024 * 1024)?,
            upload_url_ttl: Duration::from_secs(num(get, "UPLOAD_URL_TTL_SECS", 900)?),
            tz: s("TZ", "UTC").trim().trim_start_matches(':').to_string(),
            api_rate_burst: num(get, "API_RATE_BURST", 120)?,
            api_rate_per_sec: num(get, "API_RATE_PER_SEC", 2.0)?,
            api_json_body_limit: num(get, "API_JSON_BODY_LIMIT", 8 * 1024 * 1024)?,
            apple_client_ids: get("APPLE_CLIENT_IDS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            dev_sign_in,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if !(1..=2).contains(&self.max_concurrent_jobs) {
            return Err(Error::Config("MAX_CONCURRENT_JOBS must be 1 or 2".into()));
        }
        if self.agent_max_turns == 0 || self.agent_timeout.is_zero() {
            return Err(Error::Config(
                "AGENT_MAX_TURNS and AGENT_TIMEOUT_SECS must be > 0".into(),
            ));
        }
        if self.api_rate_burst == 0
            || !self.api_rate_per_sec.is_finite()
            || self.api_rate_per_sec <= 0.0
        {
            return Err(Error::Config(
                "API_RATE_BURST and API_RATE_PER_SEC must be > 0".into(),
            ));
        }
        // SigV4 presigned URLs last at most 7 days.
        if !(1..=604_800).contains(&self.upload_url_ttl.as_secs()) {
            return Err(Error::Config(
                "UPLOAD_URL_TTL_SECS must be 1..=604800".into(),
            ));
        }
        if !self.daily_budget_usd.is_finite() || self.daily_budget_usd < 0.0 {
            return Err(Error::Config("DAILY_BUDGET_USD must be >= 0".into()));
        }
        // Keep test identities local.
        if self.dev_sign_in && self.storage_backend == StorageBackend::R2 {
            return Err(Error::Config(
                "DEV_SIGN_IN needs STORAGE_BACKEND=local".into(),
            ));
        }
        crate::time::parse_zone(&self.tz)
            .map_err(|_| Error::Config(format!("TZ={:?} is not an IANA zone name", self.tz)))?;
        Ok(())
    }

    pub fn defaults() -> Self {
        Self::from_lookup(|_| None).expect("defaults are valid")
    }

    pub fn api_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub fn mcp_addr(&self) -> String {
        format!("127.0.0.1:{}", self.mcp_port)
    }

    pub fn mcp_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.mcp_port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn from(pairs: &[(&str, &str)]) -> Result<Config> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| m.get(k).cloned())
    }

    #[test]
    fn local_signing_keys_are_ephemeral_unless_configured() {
        let a = Config::defaults();
        let b = Config::defaults();
        assert!(!a.local_signing_secret.is_empty());
        assert!(a.local_signing_secret != b.local_signing_secret);
        let c = from(&[("LOCAL_SIGNING_SECRET", "test-only-marker")]).unwrap();
        assert_eq!(c.local_signing_secret, "test-only-marker");
        assert!(!format!("{c:?}").contains("test-only-marker"));
    }

    #[test]
    fn overrides_and_validation() {
        let c = from(&[
            ("PORT", "9000"),
            ("DAILY_BUDGET_USD", "2.5"),
            ("HOST", ""),
            ("APPLE_CLIENT_IDS", "a, b,"),
        ])
        .unwrap();
        assert_eq!(c.apple_client_ids, ["a", "b"]);
        assert_eq!(c.port, 9000);
        assert_eq!(c.daily_budget_usd, 2.5);
        assert_eq!(c.host, "127.0.0.1");
        assert!(from(&[("PORT", "x")]).is_err());
        assert!(from(&[("MAX_CONCURRENT_JOBS", "3")]).is_err());
        assert!(from(&[("STORAGE_BACKEND", "s3")]).is_err());
        assert!(from(&[("TZ", "Mars/Base")]).is_err());
        assert_eq!(from(&[("TZ", ":UTC")]).unwrap().tz, "UTC");
        assert!(from(&[("STORAGE_BACKEND", "r2")]).is_err());
        let r2 = from(&[
            ("STORAGE_BACKEND", "r2"),
            ("R2_ACCOUNT_ID", "a"),
            ("R2_BUCKET", "b"),
            ("R2_ACCESS_KEY_ID", "c"),
            ("R2_SECRET_ACCESS_KEY", "d"),
        ])
        .unwrap();
        assert!(!format!("{:?}", r2.r2).contains("\"d\""));
        assert!(from(&[("DEV_SIGN_IN", "true")]).unwrap().dev_sign_in);
        assert!(from(&[("DEV_SIGN_IN", "yes")]).is_err());
        let r2_pairs = [
            ("STORAGE_BACKEND", "r2"),
            ("R2_ACCOUNT_ID", "a"),
            ("R2_BUCKET", "b"),
            ("R2_ACCESS_KEY_ID", "c"),
            ("R2_SECRET_ACCESS_KEY", "d"),
        ];
        assert!(from(&[&r2_pairs[..], &[("DEV_SIGN_IN", "true")]].concat()).is_err());
    }
}
