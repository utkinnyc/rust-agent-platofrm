//! Platform rows; field names match the columns in `migrations/`.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;

use crate::ids::*;

/// Free-form JSON object on every row; anything filtered or summed gets a typed column.
pub type Attrs = serde_json::Map<String, Value>;

/// Inclusive range of local calendar dates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRange {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

impl DateRange {
    pub fn new(from: NaiveDate, to: NaiveDate) -> crate::Result<Self> {
        if from > to {
            return Err(crate::Error::Invalid(format!("date range {from} > {to}")));
        }
        Ok(Self { from, to })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Upserted<T> {
    Created(T),
    Existing(T),
}

impl<T> Upserted<T> {
    pub fn into_inner(self) -> T {
        match self {
            Self::Created(t) | Self::Existing(t) => t,
        }
    }
    pub fn get(&self) -> &T {
        match self {
            Self::Created(t) | Self::Existing(t) => t,
        }
    }
    pub fn was_created(&self) -> bool {
        matches!(self, Self::Created(_))
    }
}

string_enum! {
    pub enum Platform {
        Ios => "ios",
        WatchOs => "watchos",
        TvOs => "tvos",
        Web => "web",
        Cli => "cli",
    }
}

string_enum! {
    pub enum JobStatus {
        Queued => "queued",
        Running => "running",
        Succeeded => "succeeded",
        Failed => "failed",
        Cancelled => "cancelled",
    }
}

impl JobStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

string_enum! {
    pub enum AgentExit {
        Success => "success",
        Error => "error",
        Timeout => "timeout",
        MaxTurns => "max_turns",
        Killed => "killed",
        SpawnFailed => "spawn_failed",
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct User {
    pub id: UserId,
    pub display_name: Option<String>,
    /// IANA zone; used when an event has no offset.
    pub tz: String,
    pub created_at: DateTime<Utc>,
    #[sqlx(json)]
    pub attrs: Attrs,
}

impl User {
    pub fn new(tz: &str, now: DateTime<Utc>) -> Self {
        Self {
            id: UserId::new(),
            display_name: None,
            tz: tz.into(),
            created_at: now,
            attrs: Attrs::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Device {
    pub id: DeviceId,
    pub user_id: UserId,
    pub name: String,
    pub platform: Platform,
    pub token_hash: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    #[sqlx(json)]
    pub attrs: Attrs,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewJob {
    pub user_id: UserId,
    pub kind: String,
    pub payload: Value,
    /// What the job is about (e.g. an input id).
    pub subject: Option<String>,
    /// Higher runs first.
    pub priority: i32,
    pub dedup_key: Option<String>,
    pub max_attempts: i32,
    pub run_after: DateTime<Utc>,
}

impl NewJob {
    pub fn new(user_id: UserId, kind: &str, payload: Value, now: DateTime<Utc>) -> Self {
        Self {
            user_id,
            kind: kind.into(),
            payload,
            subject: None,
            priority: 0,
            dedup_key: None,
            max_attempts: crate::jobs::DEFAULT_MAX_ATTEMPTS,
            run_after: now,
        }
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Job {
    pub id: JobId,
    pub user_id: UserId,
    pub kind: String,
    pub status: JobStatus,
    pub payload: Value,
    pub subject: Option<String>,
    pub priority: i32,
    pub dedup_key: Option<String>,
    /// Times leased so far.
    pub attempts: i32,
    pub max_attempts: i32,
    pub run_after: DateTime<Utc>,
    pub lease_owner: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub result: Option<Value>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    #[sqlx(json)]
    pub attrs: Attrs,
}

impl Job {
    pub fn from_new(n: NewJob, now: DateTime<Utc>) -> Self {
        Self {
            id: JobId::new(),
            user_id: n.user_id,
            kind: n.kind,
            status: JobStatus::Queued,
            payload: n.payload,
            subject: n.subject,
            priority: n.priority,
            dedup_key: n.dedup_key,
            attempts: 0,
            max_attempts: n.max_attempts.max(1),
            run_after: n.run_after,
            lease_owner: None,
            lease_expires_at: None,
            last_error: None,
            result: None,
            created_at: now,
            started_at: None,
            finished_at: None,
            updated_at: now,
            attrs: Attrs::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct AgentRun {
    pub id: AgentRunId,
    pub user_id: UserId,
    pub job_id: JobId,
    pub model: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub duration_ms: i64,
    pub turns: i32,
    pub cost_usd: f64,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub exit: AgentExit,
    #[sqlx(json)]
    pub denied_tools: Vec<String>,
    pub final_text: Option<String>,
    pub error: Option<String>,
    #[sqlx(json)]
    pub attrs: Attrs,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub user_id: UserId,
    pub job_id: JobId,
    pub agent_run_id: Option<AgentRunId>,
    /// Unqualified; may be an unknown name the agent attempted.
    pub tool: String,
    pub args: Value,
    pub ok: bool,
    pub error: Option<String>,
    pub result_summary: Option<String>,
    pub duration_ms: i64,
    pub called_at: DateTime<Utc>,
    #[sqlx(json)]
    pub attrs: Attrs,
}
