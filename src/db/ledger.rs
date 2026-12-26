//! Agent run cost ledger and the MCP tool-call audit log.

use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use sqlx::types::Json;

use crate::time::to_db;
use crate::*;

#[derive(Clone)]
pub struct Usage(pub SqlitePool);

impl Usage {
    #[tracing::instrument(name = "db.usage.record_run", skip_all)]
    pub async fn record_run(&self, run: &AgentRun) -> Result<()> {
        sqlx::query(
            "INSERT INTO agent_runs (id, user_id, job_id, model, started_at, finished_at, \
             duration_ms, turns, cost_usd, input_tokens, output_tokens, exit, denied_tools, \
             final_text, error, attrs) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(run.id)
        .bind(run.user_id)
        .bind(run.job_id)
        .bind(&run.model)
        .bind(to_db(run.started_at))
        .bind(to_db(run.finished_at))
        .bind(run.duration_ms)
        .bind(run.turns)
        .bind(run.cost_usd)
        .bind(run.input_tokens)
        .bind(run.output_tokens)
        .bind(run.exit)
        .bind(Json(&run.denied_tools))
        .bind(&run.final_text)
        .bind(&run.error)
        .bind(Json(&run.attrs))
        .execute(&self.0)
        .await?;
        Ok(())
    }

    /// `user = None` sums all users.
    #[tracing::instrument(name = "db.usage.cost_since", skip_all)]
    pub async fn cost_since(&self, user: Option<UserId>, since: DateTime<Utc>) -> Result<f64> {
        Ok(sqlx::query_scalar(
            "SELECT CAST(COALESCE(SUM(cost_usd), 0) AS REAL) FROM agent_runs \
             WHERE started_at >= ? AND (?2 IS NULL OR user_id = ?2)",
        )
        .bind(to_db(since))
        .bind(user)
        .fetch_one(&self.0)
        .await?)
    }

    #[tracing::instrument(name = "db.usage.runs_since", skip_all)]
    pub async fn runs_since(&self, user: Option<UserId>, since: DateTime<Utc>) -> Result<u32> {
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_runs WHERE started_at >= ? AND (?2 IS NULL OR user_id = ?2)",
        )
        .bind(to_db(since))
        .bind(user)
        .fetch_one(&self.0)
        .await?)
    }

    #[tracing::instrument(name = "db.usage.list_for_job", skip_all)]
    pub async fn list_for_job(&self, job: JobId) -> Result<Vec<AgentRun>> {
        Ok(
            sqlx::query_as("SELECT * FROM agent_runs WHERE job_id = ? ORDER BY started_at, id")
                .bind(job)
                .fetch_all(&self.0)
                .await?,
        )
    }
}

#[derive(Clone)]
pub struct Audit(pub SqlitePool);

impl Audit {
    #[tracing::instrument(name = "db.audit.record", skip_all)]
    pub async fn record(&self, c: &ToolCall) -> Result<()> {
        sqlx::query(
            "INSERT INTO tool_calls (id, user_id, job_id, agent_run_id, tool, args, ok, error, \
             result_summary, duration_ms, called_at, attrs) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(c.id)
        .bind(c.user_id)
        .bind(c.job_id)
        .bind(c.agent_run_id)
        .bind(&c.tool)
        .bind(&c.args)
        .bind(c.ok)
        .bind(&c.error)
        .bind(&c.result_summary)
        .bind(c.duration_ms)
        .bind(to_db(c.called_at))
        .bind(Json(&c.attrs))
        .execute(&self.0)
        .await?;
        Ok(())
    }

    #[tracing::instrument(name = "db.audit.list_for_job", skip_all)]
    pub async fn list_for_job(&self, job: JobId) -> Result<Vec<ToolCall>> {
        Ok(
            sqlx::query_as("SELECT * FROM tool_calls WHERE job_id = ? ORDER BY called_at, id")
                .bind(job)
                .fetch_all(&self.0)
                .await?,
        )
    }
}
