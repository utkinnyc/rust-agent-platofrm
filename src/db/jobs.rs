//! The SQLite job queue.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::SqliteConnection;
use sqlx::SqlitePool;
use sqlx::types::Json;

use crate::time::to_db;
use crate::*;

async fn load(conn: &mut SqliteConnection, id: JobId) -> Result<Job> {
    sqlx::query_as("SELECT * FROM jobs WHERE id = ?")
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| Error::not_found("job", id))
}

async fn load_leased(conn: &mut SqliteConnection, id: JobId, owner: &str) -> Result<Job> {
    let j = load(conn, id).await?;
    if j.status != JobStatus::Running || j.lease_owner.as_deref() != Some(owner) {
        return Err(Error::Conflict(format!(
            "job {id} is not leased by {owner}"
        )));
    }
    Ok(j)
}

async fn save(conn: &mut SqliteConnection, j: &Job) -> Result<()> {
    sqlx::query(
        "UPDATE jobs SET status = ?, attempts = ?, run_after = ?, lease_owner = ?, \
         lease_expires_at = ?, last_error = ?, result = ?, started_at = ?, finished_at = ?, \
         updated_at = ? WHERE id = ?",
    )
    .bind(j.status)
    .bind(j.attempts)
    .bind(to_db(j.run_after))
    .bind(&j.lease_owner)
    .bind(j.lease_expires_at.map(to_db))
    .bind(&j.last_error)
    .bind(&j.result)
    .bind(j.started_at.map(to_db))
    .bind(j.finished_at.map(to_db))
    .bind(to_db(j.updated_at))
    .bind(j.id)
    .execute(conn)
    .await?;
    Ok(())
}

fn clear_lease(j: &mut Job) {
    j.lease_owner = None;
    j.lease_expires_at = None;
}

#[derive(Clone)]
pub struct Jobs(pub SqlitePool);

impl Jobs {
    /// A live job with the same `dedup_key` is returned as `Existing` instead.
    #[tracing::instrument(name = "db.jobs.enqueue", skip_all)]
    pub async fn enqueue(&self, job: NewJob, now: DateTime<Utc>) -> Result<Upserted<Job>> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(key) = &job.dedup_key
            && let Some(existing) = sqlx::query_as(
                "SELECT * FROM jobs WHERE dedup_key = ? AND status IN ('queued', 'running')",
            )
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?
        {
            return Ok(Upserted::Existing(existing));
        }
        let mut j = Job::from_new(job, now);
        // The worker continues the enqueuing request's trace.
        if let Some(tp) = crate::telemetry::traceparent() {
            j.attrs.insert("traceparent".into(), tp.into());
        }
        sqlx::query(
            "INSERT INTO jobs (id, user_id, kind, status, payload, subject, priority, dedup_key, attempts, max_attempts, run_after, lease_owner, \
             lease_expires_at, last_error, result, created_at, started_at, finished_at, \
             updated_at, attrs) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(j.id)
        .bind(j.user_id)
        .bind(&j.kind)
        .bind(j.status)
        .bind(&j.payload)
        .bind(&j.subject)
        .bind(j.priority)
        .bind(&j.dedup_key)
        .bind(j.attempts)
        .bind(j.max_attempts)
        .bind(to_db(j.run_after))
        .bind(&j.lease_owner)
        .bind(j.lease_expires_at.map(to_db))
        .bind(&j.last_error)
        .bind(&j.result)
        .bind(to_db(j.created_at))
        .bind(j.started_at.map(to_db))
        .bind(j.finished_at.map(to_db))
        .bind(to_db(j.updated_at))
        .bind(Json(&j.attrs))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        tracing::info!(job_id = %j.id, kind = %j.kind, "job enqueued");
        Ok(Upserted::Created(j))
    }

    #[tracing::instrument(name = "db.jobs.get", skip_all)]
    pub async fn get(&self, id: JobId) -> Result<Option<Job>> {
        Ok(sqlx::query_as("SELECT * FROM jobs WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.0)
            .await?)
    }

    /// Reclaims expired leases, then claims the best runnable job in the same write
    /// transaction, so no two workers (even across processes) get the same job.
    // Not traced: the worker polls it, so each poll would be a new trace.
    pub async fn lease(
        &self,
        owner: &str,
        now: DateTime<Utc>,
        lease: Duration,
    ) -> Result<Option<Job>> {
        let expires = to_db(now + lease);
        let now = to_db(now);
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "UPDATE jobs SET \
             status = CASE WHEN attempts < max_attempts THEN 'queued' ELSE 'failed' END, \
             run_after = CASE WHEN attempts < max_attempts THEN ? ELSE run_after END, \
             last_error = CASE WHEN attempts < max_attempts THEN last_error \
                          ELSE 'lease expired' END, \
             finished_at = CASE WHEN attempts < max_attempts THEN finished_at ELSE ? END, \
             lease_owner = NULL, lease_expires_at = NULL, updated_at = ? \
             WHERE status = 'running' AND lease_expires_at <= ?",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let job = sqlx::query_as(
            "UPDATE jobs SET status = 'running', lease_owner = ?, lease_expires_at = ?, \
             attempts = attempts + 1, started_at = COALESCE(started_at, ?), updated_at = ? \
             WHERE status = 'queued' AND id = ( \
                 SELECT id FROM jobs WHERE status = 'queued' AND run_after <= ? \
                 ORDER BY priority DESC, run_after ASC, id ASC LIMIT 1) \
             RETURNING *",
        )
        .bind(owner)
        .bind(&expires)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(job)
    }

    /// `Error::Conflict` unless `running` under `owner` (also for `complete` and `fail`).
    #[tracing::instrument(name = "db.jobs.heartbeat", skip_all)]
    pub async fn heartbeat(
        &self,
        id: JobId,
        owner: &str,
        now: DateTime<Utc>,
        lease: Duration,
    ) -> Result<()> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let mut j = load_leased(&mut tx, id, owner).await?;
        j.lease_expires_at = Some(now + lease);
        j.updated_at = now;
        save(&mut tx, &j).await?;
        tx.commit().await?;
        Ok(())
    }

    #[tracing::instrument(name = "db.jobs.complete", skip_all)]
    pub async fn complete(
        &self,
        id: JobId,
        owner: &str,
        now: DateTime<Utc>,
        result: Option<serde_json::Value>,
    ) -> Result<Job> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let mut j = load_leased(&mut tx, id, owner).await?;
        j.status = JobStatus::Succeeded;
        clear_lease(&mut j);
        j.result = result;
        j.finished_at = Some(now);
        j.updated_at = now;
        save(&mut tx, &j).await?;
        tx.commit().await?;
        Ok(j)
    }

    /// Requeued with backoff while retryable and attempts remain, else `failed`.
    #[tracing::instrument(name = "db.jobs.fail", skip_all)]
    pub async fn fail(
        &self,
        id: JobId,
        owner: &str,
        now: DateTime<Utc>,
        error: &str,
        retryable: bool,
    ) -> Result<Job> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let mut j = load_leased(&mut tx, id, owner).await?;
        clear_lease(&mut j);
        j.last_error = Some(error.to_string());
        j.updated_at = now;
        if retryable && j.attempts < j.max_attempts {
            j.status = JobStatus::Queued;
            j.run_after = now + crate::jobs::backoff(j.attempts);
        } else {
            j.status = JobStatus::Failed;
            j.finished_at = Some(now);
        }
        save(&mut tx, &j).await?;
        tx.commit().await?;
        Ok(j)
    }

    /// Terminal jobs are returned unchanged.
    #[tracing::instrument(name = "db.jobs.cancel", skip_all)]
    pub async fn cancel(&self, id: JobId, now: DateTime<Utc>) -> Result<Job> {
        let mut tx = self.0.begin_with("BEGIN IMMEDIATE").await?;
        let mut j = load(&mut tx, id).await?;
        if !j.status.is_terminal() {
            j.status = JobStatus::Cancelled;
            clear_lease(&mut j);
            j.finished_at = Some(now);
            j.updated_at = now;
            save(&mut tx, &j).await?;
        }
        tx.commit().await?;
        Ok(j)
    }

    #[tracing::instrument(name = "db.jobs.find_live_by_dedup_key", skip_all)]
    pub async fn find_live_by_dedup_key(&self, dedup_key: &str) -> Result<Option<Job>> {
        // At most one row: `jobs_dedup_live` is unique over live jobs.
        Ok(sqlx::query_as(
            "SELECT * FROM jobs WHERE dedup_key = ? AND status IN ('queued', 'running') LIMIT 1",
        )
        .bind(dedup_key)
        .fetch_optional(&self.0)
        .await?)
    }

    #[tracing::instrument(name = "db.jobs.merge_attrs", skip_all)]
    pub async fn merge_attrs(&self, id: JobId, attrs: &Attrs) -> Result<Job> {
        // `json_patch` replaces top-level keys and deletes keys set to null.
        sqlx::query_as("UPDATE jobs SET attrs = json_patch(attrs, ?) WHERE id = ? RETURNING *")
            .bind(Json(attrs))
            .bind(id)
            .fetch_optional(&self.0)
            .await?
            .ok_or_else(|| Error::not_found("job", id))
    }

    #[tracing::instrument(name = "db.jobs.list_for_subject", skip_all)]
    pub async fn list_for_subject(&self, subject: &str) -> Result<Vec<Job>> {
        Ok(
            sqlx::query_as("SELECT * FROM jobs WHERE subject = ? ORDER BY created_at, id")
                .bind(subject)
                .fetch_all(&self.0)
                .await?,
        )
    }
}
