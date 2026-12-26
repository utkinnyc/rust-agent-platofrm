//! The job worker: leases queued jobs and runs the agent for each, within the daily caps.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crate::agent::{AgentOutcome, AgentRequest, AgentRunner, McpEndpoint};
use crate::db::Store;
use crate::mcp::{JobGrant, JobTokens};
use crate::time::Clock;
use crate::{AgentExit, AgentRun, AgentRunId, Attrs, Config, Error, Job, JobStatus, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use opentelemetry::KeyValue;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::{Instant, interval_at};
use tracing::Instrument;

pub const DEFAULT_MAX_ATTEMPTS: i32 = 3;
pub const DEFAULT_LEASE: Duration = Duration::from_secs(120);
const TOKEN_MARGIN: Duration = Duration::from_secs(120);
/// Backstop beyond the agent timeout, which the runner itself enforces.
const RUNNER_SLACK: Duration = Duration::from_secs(60);

/// 30s after the first failed attempt, doubling, at most 1h.
pub fn backoff(attempts: i32) -> Duration {
    let exp = (attempts - 1).clamp(0, 7) as u32;
    Duration::from_secs((30u64 << exp).min(3600))
}

#[derive(Clone)]
pub struct WorkerDeps {
    pub config: Arc<Config>,
    pub store: Store,
    pub agent: Arc<dyn AgentRunner>,
    pub clock: Clock,
    pub tokens: Arc<JobTokens>,
}

#[derive(Debug, Clone)]
pub struct WorkerSettings {
    pub owner: String,
    pub max_concurrent: u32,
    pub poll_interval: Duration,
    pub lease: Duration,
    pub heartbeat_interval: Duration,
    /// Jobs still running after this are abandoned until their leases expire.
    pub shutdown_grace: Duration,
}

impl WorkerSettings {
    pub fn from_config(config: &Config) -> Self {
        Self {
            owner: format!("worker-{}", std::process::id()),
            max_concurrent: config.max_concurrent_jobs,
            poll_interval: Duration::from_secs(1),
            lease: DEFAULT_LEASE,
            heartbeat_interval: DEFAULT_LEASE / 3,
            shutdown_grace: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum JobOutcome {
    Succeeded(Job),
    Failed { job: Job, retrying: bool },
    Refused { job: Job, reason: String },
}

impl JobOutcome {
    pub fn job(&self) -> &Job {
        match self {
            Self::Succeeded(job) | Self::Failed { job, .. } | Self::Refused { job, .. } => job,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Succeeded(_) => "succeeded",
            Self::Failed { retrying: true, .. } => "retrying",
            Self::Failed { .. } => "failed",
            Self::Refused { .. } => "refused",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobProgress {
    Running,
    Retrying,
    Succeeded,
    /// For good, or refused by the cap/budget.
    Failed,
}

/// One job kind: what the agent is asked and may touch.
#[async_trait]
pub trait JobHandler: Send + Sync {
    fn kind(&self) -> &'static str;
    /// Unqualified MCP tool names.
    fn tools(&self) -> &'static [&'static str];
    /// The worker overwrites `job_id`, `user_id` and `mcp`.
    async fn build_request(&self, job: &Job) -> Result<AgentRequest>;
    async fn on_status(&self, _job: &Job, _progress: JobProgress, _error: Option<&str>) {}
}

pub struct Worker {
    deps: WorkerDeps,
    settings: WorkerSettings,
    handlers: HashMap<&'static str, Arc<dyn JobHandler>>,
}

impl Worker {
    pub fn new(
        deps: WorkerDeps,
        settings: WorkerSettings,
        handlers: impl IntoIterator<Item = Arc<dyn JobHandler>>,
    ) -> Self {
        Self {
            deps,
            settings,
            handlers: handlers.into_iter().map(|h| (h.kind(), h)).collect(),
        }
    }

    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<()> {
        let max = self.settings.max_concurrent.clamp(1, 2) as usize;
        let (poll, grace) = (self.settings.poll_interval, self.settings.shutdown_grace);
        let me = Arc::new(self);
        let slots = Arc::new(Semaphore::new(max));
        let mut tasks = JoinSet::new();
        tokio::pin!(shutdown);
        tracing::info!(owner = %me.settings.owner, max_concurrent = max, "job worker started");

        loop {
            while let Some(r) = tasks.try_join_next() {
                log_join(r);
            }
            let permit = tokio::select! {
                biased;
                _ = &mut shutdown => break,
                p = slots.clone().acquire_owned() => p.expect("semaphore is never closed"),
            };
            match me.lease_next().await {
                Ok(Some(job)) => {
                    let w = me.clone();
                    tasks.spawn(async move {
                        let _permit = permit;
                        if let Err(e) = w.process(job).await {
                            tracing::error!(error = %e, "job bookkeeping failed");
                        }
                    });
                    continue;
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "lease failed"),
            }
            tokio::select! {
                biased;
                _ = &mut shutdown => break,
                _ = tokio::time::sleep(poll) => {}
            }
        }

        tracing::info!(running = tasks.len(), "job worker stopping; no new leases");
        let drain = async {
            while let Some(r) = tasks.join_next().await {
                log_join(r);
            }
        };
        if tokio::time::timeout(grace, drain).await.is_err() {
            tracing::warn!(
                abandoned = tasks.len(),
                "shutdown grace elapsed; abandoning running jobs"
            );
            tasks.shutdown().await;
        }
        tracing::info!("job worker stopped");
        Ok(())
    }

    pub async fn run_once(&self) -> Result<Option<JobOutcome>> {
        match self.lease_next().await? {
            Some(job) => self.process(job).await.map(Some),
            None => Ok(None),
        }
    }

    async fn lease_next(&self) -> Result<Option<Job>> {
        let now = self.deps.clock.now();
        self.deps
            .store
            .jobs
            .lease(&self.settings.owner, now, self.settings.lease)
            .await
    }

    async fn process(&self, job: Job) -> Result<JobOutcome> {
        let span = tracing::info_span!(
            "job",
            job_id = %job.id,
            kind = %job.kind,
            attempt = job.attempts,
            max_attempts = job.max_attempts,
        );
        let parent = job.attrs.get("traceparent").and_then(|v| v.as_str());
        crate::telemetry::follow(&span, parent);
        let metrics = crate::metrics::get();
        let kind = KeyValue::new("kind", job.kind.clone());
        let waited = (self.deps.clock.now() - job.run_after)
            .num_milliseconds()
            .max(0);
        metrics
            .job_queue_wait
            .record(waited as f64 / 1000.0, std::slice::from_ref(&kind));
        async move {
            let started = Instant::now();
            tracing::info!("job started");
            let res = self.process_inner(job).await;
            let duration_ms = started.elapsed().as_millis() as u64;
            let outcome = res.as_ref().map_or("error", JobOutcome::label);
            let attrs = [kind, KeyValue::new("outcome", outcome)];
            metrics
                .job_duration
                .record(started.elapsed().as_secs_f64(), &attrs);
            match &res {
                Ok(o @ JobOutcome::Succeeded(_)) => {
                    tracing::info!(outcome = o.label(), duration_ms, "job finished")
                }
                Ok(o) => tracing::warn!(
                    outcome = o.label(),
                    duration_ms,
                    error = o.job().last_error.as_deref(),
                    "job finished"
                ),
                Err(e) => {
                    tracing::error!(outcome = "error", duration_ms, error = %e, "job finished")
                }
            }
            res
        }
        .instrument(span)
        .await
    }

    async fn process_inner(&self, job: Job) -> Result<JobOutcome> {
        let deps = &self.deps;

        let Some(handler) = self.handlers.get(job.kind.as_str()).cloned() else {
            let msg = format!("no handler registered for job kind {}", job.kind);
            let job = self.fail_job(&job, &msg, false).await?;
            return Ok(JobOutcome::Failed {
                job,
                retrying: false,
            });
        };

        if let Some(err) = self.over_limit(&job).await? {
            let reason = err.to_string();
            let job = self.fail_job(&job, &reason, false).await?;
            handler
                .on_status(&job, JobProgress::Failed, Some(&reason))
                .await;
            return Ok(JobOutcome::Refused { job, reason });
        }

        handler.on_status(&job, JobProgress::Running, None).await;

        let mut req = match handler.build_request(&job).await {
            Ok(r) => r,
            Err(e) => {
                let retryable = !matches!(e, Error::NotFound { .. } | Error::Invalid(_));
                let msg = format!("building agent request: {e}");
                return self.finish_failed(&*handler, &job, &msg, retryable).await;
            }
        };

        let run_id = AgentRunId::new();
        let started_at = deps.clock.now();
        let token = deps.tokens.issue(JobGrant {
            job_id: job.id,
            user_id: job.user_id,
            agent_run_id: Some(run_id),
            tools: handler.tools().iter().map(|t| t.to_string()).collect(),
            expires_at: started_at + deps.config.agent_timeout + TOKEN_MARGIN,
            traceparent: crate::telemetry::traceparent(),
        });
        req.job_id = job.id;
        req.user_id = job.user_id;
        req.mcp = McpEndpoint {
            url: deps.config.mcp_url(),
            token: token.clone(),
        };
        let model = req.model.clone();

        let outcome = self.run_agent(&job, req).await;
        deps.tokens.revoke(&token);

        // Cost counts even when the run failed.
        let run = agent_run_row(run_id, &job, model, started_at, deps.clock.now(), &outcome);
        if let Err(e) = deps.store.usage.record_run(&run).await {
            tracing::error!(error = %e, "recording agent run failed");
        }
        let m = crate::metrics::get();
        let attrs = [
            KeyValue::new("kind", job.kind.clone()),
            KeyValue::new("model", run.model.clone()),
            KeyValue::new("exit", run.exit.to_string()),
        ];
        m.agent_cost.add(run.cost_usd, &attrs);
        for (dir, n) in [("input", run.input_tokens), ("output", run.output_tokens)] {
            let mut a = attrs.to_vec();
            a.push(KeyValue::new("direction", dir));
            m.agent_tokens.add(n.unwrap_or(0) as u64, &a);
        }
        tracing::info!(
            exit = %run.exit,
            cost_usd = run.cost_usd,
            turns = run.turns,
            agent_ms = run.duration_ms,
            denied_tools = ?run.denied_tools,
            "agent run finished"
        );

        let msg = match outcome {
            Ok(o) if o.is_success() => {
                let done = deps
                    .store
                    .jobs
                    .complete(job.id, &self.settings.owner, deps.clock.now(), o.structured)
                    .await?;
                handler.on_status(&done, JobProgress::Succeeded, None).await;
                return Ok(JobOutcome::Succeeded(done));
            }
            Ok(o) if o.errors.is_empty() => format!("agent run ended with {}", o.exit),
            Ok(o) => format!("agent run ended with {}: {}", o.exit, o.errors.join("; ")),
            Err(e) => format!("agent: {e}"),
        };
        self.finish_failed(&*handler, &job, &msg, true).await
    }

    /// Per-user daily run cap and the all-users daily budget.
    async fn over_limit(&self, job: &Job) -> Result<Option<Error>> {
        let (config, usage) = (&self.deps.config, &self.deps.store.usage);
        let since = crate::time::day_start_in(self.deps.clock.now(), &config.tz);
        // Counted in runs, so retries count too.
        let runs = usage.runs_since(Some(job.user_id), since).await?;
        if runs >= config.daily_job_cap {
            return Ok(Some(Error::RateLimited {
                retry_after: None,
                message: format!(
                    "daily job cap reached: {runs} agent runs today (DAILY_JOB_CAP={})",
                    config.daily_job_cap
                ),
            }));
        }
        let spent = usage.cost_since(None, since).await?;
        if spent >= config.daily_budget_usd {
            return Ok(Some(Error::BudgetExceeded {
                retry_after: None,
                message: format!(
                    "daily budget spent: ${spent:.2} of ${:.2} (DAILY_BUDGET_USD)",
                    config.daily_budget_usd
                ),
            }));
        }
        Ok(None)
    }

    async fn run_agent(&self, job: &Job, req: AgentRequest) -> Result<AgentOutcome> {
        let limit = req.timeout.max(self.deps.config.agent_timeout) + RUNNER_SLACK;
        let every = self.settings.heartbeat_interval;
        // Its own select! branch, so the agent keeps running while a heartbeat waits on the DB.
        let heartbeat = async {
            let mut beat = interval_at(Instant::now() + every, every);
            loop {
                beat.tick().await;
                let (owner, now) = (&self.settings.owner, self.deps.clock.now());
                let lease = self.settings.lease;
                if let Err(e) = self
                    .deps
                    .store
                    .jobs
                    .heartbeat(job.id, owner, now, lease)
                    .await
                {
                    tracing::warn!(error = %e, "heartbeat failed");
                }
            }
        };
        tokio::select! {
            r = tokio::time::timeout(limit, self.deps.agent.run(req)) => r.unwrap_or_else(|_| {
                Ok(AgentOutcome::failure(
                    AgentExit::Timeout,
                    format!("runner did not return within {}s", limit.as_secs()),
                ))
            }),
            () = heartbeat => unreachable!(),
        }
    }

    async fn finish_failed(
        &self,
        handler: &dyn JobHandler,
        job: &Job,
        error: &str,
        retryable: bool,
    ) -> Result<JobOutcome> {
        let job = self.fail_job(job, error, retryable).await?;
        let retrying = job.status == JobStatus::Queued;
        let progress = if retrying {
            JobProgress::Retrying
        } else {
            JobProgress::Failed
        };
        handler.on_status(&job, progress, Some(error)).await;
        Ok(JobOutcome::Failed { job, retrying })
    }

    async fn fail_job(&self, job: &Job, error: &str, retryable: bool) -> Result<Job> {
        let now = self.deps.clock.now();
        let owner = &self.settings.owner;
        self.deps
            .store
            .jobs
            .fail(job.id, owner, now, error, retryable)
            .await
    }
}

fn agent_run_row(
    id: AgentRunId,
    job: &Job,
    model: String,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    outcome: &Result<AgentOutcome>,
) -> AgentRun {
    let base = AgentRun {
        id,
        user_id: job.user_id,
        job_id: job.id,
        model,
        started_at,
        finished_at,
        duration_ms: (finished_at - started_at).num_milliseconds(),
        turns: 0,
        cost_usd: 0.0,
        input_tokens: None,
        output_tokens: None,
        exit: AgentExit::SpawnFailed,
        denied_tools: vec![],
        final_text: None,
        error: None,
        attrs: Attrs::new(),
    };
    match outcome {
        Ok(o) => AgentRun {
            duration_ms: if o.duration.is_zero() {
                base.duration_ms
            } else {
                o.duration.as_millis() as i64
            },
            turns: o.turns as i32,
            cost_usd: o.cost_usd,
            input_tokens: o.input_tokens.map(|t| t as i64),
            output_tokens: o.output_tokens.map(|t| t as i64),
            exit: o.exit,
            denied_tools: o.denied_tools.clone(),
            final_text: Some(o.final_text.clone()).filter(|t| !t.is_empty()),
            error: Some(o.errors.join("; ")).filter(|e| !e.is_empty()),
            ..base
        },
        Err(e) => AgentRun {
            error: Some(e.to_string()),
            ..base
        },
    }
}

fn log_join(r: std::result::Result<(), tokio::task::JoinError>) {
    if let Err(e) = r
        && e.is_panic()
    {
        tracing::error!(error = %e, "job task panicked");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(30));
        assert_eq!(backoff(2), Duration::from_secs(60));
        assert_eq!(backoff(3), Duration::from_secs(120));
        assert_eq!(backoff(50), Duration::from_secs(3600));
    }
}
