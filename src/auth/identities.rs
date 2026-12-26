//! `(provider, subject)` → user, one row per linked sign-in.

use crate::db::SqlitePool;
use crate::time;
use crate::{Result, UserId};
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Identity {
    pub provider: String,
    pub subject: String,
    pub user_id: UserId,
    pub email: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub struct Identities(pub SqlitePool);

impl Identities {
    pub async fn insert(&self, i: &Identity) -> Result<()> {
        sqlx::query(
            "INSERT INTO identities (provider, subject, user_id, email, created_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&i.provider)
        .bind(&i.subject)
        .bind(i.user_id)
        .bind(&i.email)
        .bind(time::to_db(i.created_at))
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn find(&self, provider: &str, subject: &str) -> Result<Option<Identity>> {
        Ok(
            sqlx::query_as("SELECT * FROM identities WHERE provider = ? AND subject = ?")
                .bind(provider)
                .bind(subject)
                .fetch_optional(&self.0)
                .await?,
        )
    }
}
