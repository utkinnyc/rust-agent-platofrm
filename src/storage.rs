//! Blob storage on `object_store` (local folder, R2, in-memory) and signed URLs.
//! R2 URLs are SigV4-presigned with `aws-sigv4`, because object_store's signer won't sign
//! the exact `content-length`. Local URLs go through the API's own route with an HMAC over
//! key, expiry, content type and max bytes; the upload `sig` is `{max_bytes}.{hex hmac}`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    PercentEncodingMode, SignableBody, SignableRequest, SignatureLocation, SigningSettings,
    UriPathNormalizationMode, sign,
};
use aws_sigv4::sign::v4;
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, KeyInit, Mac};
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::{Attribute, ObjectStore, ObjectStoreExt, PutOptions};
use sha2::Sha256;

use crate::config::{R2Config, StorageBackend};
use crate::time::Clock;
use crate::{Config, Error, Result};

const LOCAL_ROUTE: &str = "/v1/uploads/local/";

/// The client must send exactly `method` with every header in `headers`.
#[derive(Debug, Clone, PartialEq)]
pub struct SignedUpload {
    pub url: String,
    pub method: String,
    pub headers: BTreeMap<String, String>,
    pub expires_at: DateTime<Utc>,
    pub blob_key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SignedUrl {
    pub url: String,
    pub expires_at: DateTime<Utc>,
}

/// Rejects keys that could escape a folder or need escaping in a URL.
fn validate_key(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.len() <= 512
        && !key
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(format!("bad blob key {key:?}")))
    }
}

enum Signer {
    Local { base_url: String, secret: String },
    R2(R2Config),
}

pub struct BlobStore {
    store: Arc<dyn ObjectStore>,
    signer: Signer,
    clock: Clock,
}

impl BlobStore {
    pub fn local(
        store: Arc<dyn ObjectStore>,
        public_base_url: &str,
        signing_secret: &str,
        clock: Clock,
    ) -> Self {
        let signer = Signer::Local {
            base_url: public_base_url.trim_end_matches('/').to_string(),
            secret: signing_secret.to_string(),
        };
        Self {
            store,
            signer,
            clock,
        }
    }

    pub fn r2(config: R2Config, clock: Clock) -> Result<Self> {
        let store = AmazonS3Builder::new()
            .with_endpoint(r2_endpoint(&config))
            .with_region("auto")
            .with_bucket_name(&config.bucket)
            .with_access_key_id(&config.access_key_id)
            .with_secret_access_key(&config.secret_access_key)
            .build()
            .map_err(|e| Error::Config(format!("R2: {e}")))?;
        Ok(Self {
            store: Arc::new(store),
            signer: Signer::R2(config),
            clock,
        })
    }

    pub fn from_config(config: &Config, clock: Clock) -> Result<Self> {
        match config.storage_backend {
            StorageBackend::Local => {
                std::fs::create_dir_all(&config.local_storage_dir)
                    .map_err(|e| Error::Config(format!("LOCAL_STORAGE_DIR: {e}")))?;
                let fs = LocalFileSystem::new_with_prefix(&config.local_storage_dir)
                    .map_err(|e| Error::Config(format!("LOCAL_STORAGE_DIR: {e}")))?;
                Ok(Self::local(
                    Arc::new(fs),
                    &config.public_base_url,
                    &config.local_signing_secret,
                    clock,
                ))
            }
            StorageBackend::R2 => Self::r2(
                config
                    .r2
                    .clone()
                    .expect("Config sets r2 for STORAGE_BACKEND=r2"),
                clock,
            ),
        }
    }

    #[tracing::instrument(name = "blob.put", skip_all)]
    pub async fn put(&self, key: &str, content_type: &str, bytes: Vec<u8>) -> Result<()> {
        let mut opts = PutOptions::default();
        // LocalFileSystem rejects attributes; callers should store the type separately.
        if let Signer::R2(_) = self.signer {
            opts.attributes
                .insert(Attribute::ContentType, content_type.to_string().into());
        }
        self.store
            .put_opts(&path(key)?, bytes.into(), opts)
            .await
            .map_err(|e| storage_err(key, e))?;
        Ok(())
    }

    /// `Error::NotFound` if missing.
    #[tracing::instrument(name = "blob.get", skip_all)]
    pub async fn get(&self, key: &str) -> Result<Vec<u8>> {
        let got = self
            .store
            .get(&path(key)?)
            .await
            .map_err(|e| storage_err(key, e))?;
        let bytes = got.bytes().await.map_err(|e| storage_err(key, e))?;
        Ok(bytes.to_vec())
    }

    #[tracing::instrument(name = "blob.exists", skip_all)]
    pub async fn exists(&self, key: &str) -> Result<bool> {
        match self.store.head(&path(key)?).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(storage_err(key, e)),
        }
    }

    /// R2 requires exactly `size` bytes; the local route accepts up to `size`.
    pub fn sign_upload(
        &self,
        key: &str,
        content_type: &str,
        size: u64,
        ttl: Duration,
    ) -> Result<SignedUpload> {
        validate_key(key)?;
        let (now, expires_at) = self.window(ttl);
        let url = match &self.signer {
            Signer::Local { base_url, secret } => {
                let expires = expires_at.timestamp();
                let mac = mac(secret, &upload_msg(key, expires, content_type, size));
                local_url(base_url, key, expires, &format!("{size}.{mac}"))
            }
            Signer::R2(cfg) => presign(
                cfg,
                "PUT",
                key,
                &[
                    ("content-length", &size.to_string()),
                    ("content-type", content_type),
                ],
                now,
                ttl,
            )?,
        };
        Ok(SignedUpload {
            url,
            method: "PUT".into(),
            // Clients must send Content-Length themselves (no chunked bodies).
            headers: [("Content-Type".to_string(), content_type.to_string())].into(),
            expires_at,
            blob_key: key.to_string(),
        })
    }

    pub fn sign_download(&self, key: &str, ttl: Duration) -> Result<SignedUrl> {
        validate_key(key)?;
        let (now, expires_at) = self.window(ttl);
        let url = match &self.signer {
            Signer::Local { base_url, secret } => {
                let expires = expires_at.timestamp();
                let mac = mac(secret, &download_msg(key, expires));
                local_url(base_url, key, expires, &mac)
            }
            Signer::R2(cfg) => presign(cfg, "GET", key, &[], now, ttl)?,
        };
        Ok(SignedUrl { url, expires_at })
    }

    /// `PUT /v1/uploads/local/{key}`; R2 stores refuse.
    pub async fn put_signed(
        &self,
        key: &str,
        expires: i64,
        sig: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let secret = self.local_secret()?;
        let bad = || Error::Forbidden("bad signature".into());
        let (max, mac_hex) = sig.split_once('.').ok_or_else(bad)?;
        // Canonical decimal only, so one grant has exactly one valid `sig`.
        if max.is_empty() || max.len() > 20 || (max.len() > 1 && max.starts_with('0')) {
            return Err(bad());
        }
        let max_bytes: u64 = max.parse().map_err(|_| bad())?;
        verify(
            secret,
            &upload_msg(key, expires, content_type, max_bytes),
            mac_hex,
        )?;
        self.check_expiry(expires, "upload")?;
        if bytes.len() as u64 > max_bytes {
            return Err(Error::TooLarge(format!(
                "{} bytes exceeds max {max_bytes}",
                bytes.len()
            )));
        }
        self.put(key, content_type, bytes).await
    }

    /// `GET /v1/uploads/local/{key}`.
    pub async fn get_signed(&self, key: &str, expires: i64, sig: &str) -> Result<Vec<u8>> {
        verify(self.local_secret()?, &download_msg(key, expires), sig)?;
        self.check_expiry(expires, "download")?;
        self.get(key).await
    }

    /// Whole seconds, so `expires_at` matches the URL's unix expiry.
    fn window(&self, ttl: Duration) -> (DateTime<Utc>, DateTime<Utc>) {
        let now = DateTime::from_timestamp(self.clock.now().timestamp(), 0).expect("in range");
        (now, now + TimeDelta::seconds(ttl.as_secs() as i64))
    }

    fn check_expiry(&self, expires: i64, what: &str) -> Result<()> {
        if self.clock.now().timestamp() >= expires {
            return Err(Error::Forbidden(format!("{what} URL expired")));
        }
        Ok(())
    }

    fn local_secret(&self) -> Result<&str> {
        match &self.signer {
            Signer::Local { secret, .. } => Ok(secret),
            Signer::R2(_) => Err(Error::Forbidden(
                "this blob store does not serve signed URLs itself".into(),
            )),
        }
    }
}

fn path(key: &str) -> Result<Path> {
    validate_key(key)?;
    Path::parse(key).map_err(|e| Error::Invalid(e.to_string()))
}

fn storage_err(key: &str, e: object_store::Error) -> Error {
    match e {
        object_store::Error::NotFound { .. } => Error::not_found("blob", key),
        e => Error::Storage(format!("blob {key:?}: {e}")),
    }
}

fn r2_endpoint(cfg: &R2Config) -> String {
    format!("https://{}.r2.cloudflarestorage.com", cfg.account_id)
}

fn presign(
    cfg: &R2Config,
    method: &str,
    key: &str,
    headers: &[(&str, &str)],
    now: DateTime<Utc>,
    ttl: Duration,
) -> Result<String> {
    let fail = |e: String| Error::Internal(format!("presigning {key:?}: {e}"));
    let url = format!("{}/{}/{key}", r2_endpoint(cfg), cfg.bucket);
    let identity =
        Credentials::new(&cfg.access_key_id, &cfg.secret_access_key, None, None, "r2").into();
    let mut settings = SigningSettings::default();
    settings.signature_location = SignatureLocation::QueryParams;
    settings.expires_in = Some(ttl);
    // S3 rules: keys are encoded once and never normalized.
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region("auto")
        .name("s3")
        .time(now.into())
        .settings(settings)
        .build()
        .map_err(|e| fail(e.to_string()))?
        .into();
    let signable = SignableRequest::new(
        method,
        url.as_str(),
        headers.iter().copied(),
        SignableBody::UnsignedPayload,
    )
    .map_err(|e| fail(e.to_string()))?;
    let (instructions, _) = sign(signable, &params)
        .map_err(|e| fail(e.to_string()))?
        .into_parts();
    let mut req = http::Request::builder()
        .uri(url)
        .body(())
        .map_err(|e| fail(e.to_string()))?;
    instructions.apply_to_request_http1x(&mut req);
    Ok(req.uri().to_string())
}

fn local_url(base_url: &str, key: &str, expires: i64, sig: &str) -> String {
    format!("{base_url}{LOCAL_ROUTE}{key}?expires={expires}&sig={sig}")
}

fn upload_msg(key: &str, expires: i64, content_type: &str, max_bytes: u64) -> String {
    format!("platform-local-upload\n{key}\n{expires}\n{content_type}\n{max_bytes}")
}

fn download_msg(key: &str, expires: i64) -> String {
    format!("platform-local-download\n{key}\n{expires}")
}

fn hmac(secret: &str, msg: &str) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes())
        .expect("HMAC takes any key size");
    m.update(msg.as_bytes());
    m
}

fn mac(secret: &str, msg: &str) -> String {
    hex::encode(hmac(secret, msg).finalize().into_bytes())
}

/// Constant-time.
fn verify(secret: &str, msg: &str, mac_hex: &str) -> Result<()> {
    let bad = || Error::Forbidden("bad signature".into());
    let mac = hex::decode(mac_hex).map_err(|_| bad())?;
    hmac(secret, msg).verify_slice(&mac).map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::memory::InMemory;

    const KEY: &str = "u/a/inputs/b";
    const TTL: Duration = Duration::from_secs(900);

    fn query(url: &str) -> BTreeMap<String, String> {
        url.split_once('?')
            .unwrap()
            .1
            .split('&')
            .map(|kv| {
                let (k, v) = kv.split_once('=').unwrap();
                (k.to_string(), v.to_string())
            })
            .collect()
    }

    #[test]
    fn r2_presigns_type_and_exact_size() {
        let cfg = R2Config {
            account_id: "acct".into(),
            bucket: "bkt".into(),
            access_key_id: "AKID".into(),
            secret_access_key: "wJalrSECRET".into(),
        };
        let s = BlobStore::r2(cfg, crate::testing::clock()).unwrap();
        let up = s.sign_upload(KEY, "video/mp4", 100, TTL).unwrap();
        assert!(
            up.url
                .starts_with("https://acct.r2.cloudflarestorage.com/bkt/u/a/inputs/b?")
        );
        let q = query(&up.url);
        assert_eq!(
            q["X-Amz-SignedHeaders"],
            "content-length%3Bcontent-type%3Bhost"
        );
        assert_eq!(
            q["X-Amz-Credential"],
            "AKID%2F20260105%2Fauto%2Fs3%2Faws4_request"
        );
        assert_eq!(q["X-Amz-Date"], "20260105T120000Z");
        assert_eq!(q["X-Amz-Expires"], "900");
        // What the earlier hand-written signer (checked against AWS's vectors) gave.
        assert_eq!(
            q["X-Amz-Signature"],
            "c7950ad89dab7c25b8c351de38494b0b5d2542bc100bc5e63459d96f6676375d"
        );
        assert_eq!(
            up.expires_at,
            crate::testing::start() + TimeDelta::seconds(900)
        );
        assert!(!up.url.contains("wJalr"));
        let dl = s.sign_download(KEY, TTL).unwrap();
        assert_eq!(query(&dl.url)["X-Amz-SignedHeaders"], "host");
    }

    #[tokio::test]
    async fn local_upload_sig_binds_key_expiry_type_and_size() {
        let s = BlobStore::local(
            Arc::new(InMemory::new()),
            "http://x",
            "secret",
            crate::testing::clock(),
        );
        let up = s.sign_upload(KEY, "image/png", 10, TTL).unwrap();
        let q = query(&up.url);
        let (e, sig): (i64, &str) = (q["expires"].parse().unwrap(), &q["sig"]);
        let mac = sig.split_once('.').unwrap().1;
        let dl = query(&s.sign_download(KEY, TTL).unwrap().url)["sig"].clone();
        #[rustfmt::skip]
        let cases = [
            ("u/a/inputs/c", e, sig.to_string(), "image/png"),
            (KEY, e + 1, sig.to_string(), "image/png"),
            (KEY, e, sig.to_string(), "text/html"),
            (KEY, e, format!("11.{mac}"), "image/png"),
            (KEY, e, format!("010.{mac}"), "image/png"),
            (KEY, e, mac.to_string(), "image/png"),
            (KEY, e, dl, "image/png"),
        ];
        for (k, e, sg, ct) in cases {
            let err = s.put_signed(k, e, &sg, ct, vec![1]).await.unwrap_err();
            assert!(
                matches!(err, Error::Forbidden(_)),
                "{k} {e} {sg} {ct}: {err}"
            );
        }
        s.put_signed(KEY, e, sig, "image/png", vec![1])
            .await
            .unwrap();
        assert_eq!(s.get(KEY).await.unwrap(), vec![1]);
    }

    /// `R2_ACCOUNT_ID=.. R2_BUCKET=.. R2_ACCESS_KEY_ID=.. R2_SECRET_ACCESS_KEY=.. \
    ///  cargo test -p rust-agent-platform -- --ignored live_r2`
    #[tokio::test]
    #[ignore = "needs real R2 credentials and network"]
    async fn live_r2_round_trip() {
        let var = |k: &str| std::env::var(k).unwrap();
        let cfg = R2Config {
            account_id: var("R2_ACCOUNT_ID"),
            bucket: var("R2_BUCKET"),
            access_key_id: var("R2_ACCESS_KEY_ID"),
            secret_access_key: var("R2_SECRET_ACCESS_KEY"),
        };
        let s = BlobStore::r2(cfg, Clock::system()).unwrap();
        let key = format!("example-live-test/{}", Utc::now().timestamp_millis());
        assert!(!s.exists(&key).await.unwrap());
        s.put(&key, "text/plain", b"direct".to_vec()).await.unwrap();
        assert_eq!(s.get(&key).await.unwrap(), b"direct");

        let up = s.sign_upload(&key, "image/png", 9, TTL).unwrap();
        let http = reqwest::Client::new();
        let put = |ct: &'static str, body: &'static [u8]| {
            http.put(&up.url)
                .header("Content-Type", ct)
                .body(body)
                .send()
        };
        assert!(
            !put("text/html", b"presigned")
                .await
                .unwrap()
                .status()
                .is_success()
        );
        assert!(
            !put("image/png", b"presigned!")
                .await
                .unwrap()
                .status()
                .is_success()
        );
        assert!(
            put("image/png", b"presigned")
                .await
                .unwrap()
                .status()
                .is_success()
        );
        let dl = s.sign_download(&key, TTL).unwrap();
        let body = http
            .get(&dl.url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(&body[..], b"presigned");
        s.store.delete(&path(&key).unwrap()).await.unwrap();
    }

    #[test]
    fn rejects_bad_keys() {
        for bad in [
            "",
            "../x",
            "u/../x",
            "/etc/passwd",
            "u/./x",
            "u//x",
            "u\\x",
            "u/x?y",
        ] {
            assert!(validate_key(bad).is_err(), "{bad}");
        }
        validate_key(KEY).unwrap();
    }
}
