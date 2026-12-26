use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use sqlx::types::Json;

use crate::time::to_db;
use crate::*;

#[derive(Clone)]
pub struct Users(pub SqlitePool);

impl Users {
    #[tracing::instrument(name = "db.users.insert", skip_all)]
    pub async fn insert(&self, user: &User) -> Result<()> {
        sqlx::query(
            "INSERT INTO users (id, display_name, tz, created_at, attrs) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(user.id)
        .bind(&user.display_name)
        .bind(&user.tz)
        .bind(to_db(user.created_at))
        .bind(Json(&user.attrs))
        .execute(&self.0)
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "db.users.get", skip_all)]
    pub async fn get(&self, id: UserId) -> Result<Option<User>> {
        Ok(sqlx::query_as("SELECT * FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.0)
            .await?)
    }

    #[tracing::instrument(name = "db.users.first", skip_all)]
    pub async fn first(&self) -> Result<Option<User>> {
        Ok(
            sqlx::query_as("SELECT * FROM users ORDER BY created_at, id LIMIT 1")
                .fetch_optional(&self.0)
                .await?,
        )
    }
}

#[derive(Clone)]
pub struct Devices(pub SqlitePool);

impl Devices {
    #[tracing::instrument(name = "db.devices.insert", skip_all)]
    pub async fn insert(&self, d: &Device) -> Result<()> {
        sqlx::query(
            "INSERT INTO devices (id, user_id, name, platform, token_hash, created_at, \
             last_seen_at, revoked_at, attrs) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(d.id)
        .bind(d.user_id)
        .bind(&d.name)
        .bind(d.platform)
        .bind(&d.token_hash)
        .bind(to_db(d.created_at))
        .bind(d.last_seen_at.map(to_db))
        .bind(d.revoked_at.map(to_db))
        .bind(Json(&d.attrs))
        .execute(&self.0)
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "db.devices.get", skip_all)]
    pub async fn get(&self, user: UserId, id: DeviceId) -> Result<Option<Device>> {
        Ok(
            sqlx::query_as("SELECT * FROM devices WHERE id = ? AND user_id = ?")
                .bind(id)
                .bind(user)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    #[tracing::instrument(name = "db.devices.find_active_by_token_hash", skip_all)]
    pub async fn find_active_by_token_hash(&self, token_hash: &str) -> Result<Option<Device>> {
        Ok(
            sqlx::query_as("SELECT * FROM devices WHERE token_hash = ? AND revoked_at IS NULL")
                .bind(token_hash)
                .fetch_optional(&self.0)
                .await?,
        )
    }

    #[tracing::instrument(name = "db.devices.touch_last_seen", skip_all)]
    pub async fn touch_last_seen(&self, id: DeviceId, at: DateTime<Utc>) -> Result<()> {
        let r = sqlx::query("UPDATE devices SET last_seen_at = ? WHERE id = ?")
            .bind(to_db(at))
            .bind(id)
            .execute(&self.0)
            .await?;
        if r.rows_affected() == 0 {
            return Err(Error::not_found("device", id));
        }
        Ok(())
    }

    /// Keeps the first `revoked_at`.
    #[tracing::instrument(name = "db.devices.revoke", skip_all)]
    pub async fn revoke(&self, id: DeviceId, at: DateTime<Utc>) -> Result<()> {
        let r = sqlx::query("UPDATE devices SET revoked_at = COALESCE(revoked_at, ?) WHERE id = ?")
            .bind(to_db(at))
            .bind(id)
            .execute(&self.0)
            .await?;
        if r.rows_affected() == 0 {
            return Err(Error::not_found("device", id));
        }
        Ok(())
    }

    #[tracing::instrument(name = "db.devices.list", skip_all)]
    pub async fn list(&self, user: UserId) -> Result<Vec<Device>> {
        Ok(
            sqlx::query_as("SELECT * FROM devices WHERE user_id = ? ORDER BY created_at, id")
                .bind(user)
                .fetch_all(&self.0)
                .await?,
        )
    }
}
