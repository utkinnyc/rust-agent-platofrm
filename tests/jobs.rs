//! The job queue and worker, with a one-kind handler and a fake agent.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rust_agent_platform::agent::{AgentOutcome, AgentRequest, McpEndpoint};
use rust_agent_platform::db::{Store, connect};
use rust_agent_platform::jobs::{
    DEFAULT_LEASE, JobHandler, JobOutcome, Worker, WorkerDeps, WorkerSettings,
};
use rust_agent_platform::mcp::JobTokens;
use rust_agent_platform::testing::{FakeAgentRunner, clock};
use rust_agent_platform::time::Clock;
use rust_agent_platform::*;
use serde_json::json;

struct Echo;

#[async_trait]
impl JobHandler for Echo {
    fn kind(&self) -> &'static str {
        "echo"
    }

    fn tools(&self) -> &'static [&'static str] {
        &["save"]
    }

    async fn build_request(&self, job: &Job) -> Result<AgentRequest> {
        Ok(AgentRequest {
            job_id: job.id,
            user_id: job.user_id,
            prompt: job.payload.to_string(),
            images: vec![],
            system_prompt_append: None,
            allowed_tools: vec![],
            mcp: McpEndpoint {
                url: String::new(),
                token: String::new(),
            },
            max_turns: 1,
            timeout: Duration::from_secs(60),
            model: "m".into(),
        })
    }
}

struct H {
    store: Store,
    clock: Clock,
    agent: FakeAgentRunner,
    tokens: Arc<JobTokens>,
    user: UserId,
}

/// The agent succeeds for free unless a test swaps it.
async fn harness_on(url: &str) -> H {
    let pool = connect(url).await.unwrap();
    db::MIGRATOR.run(&pool).await.unwrap();
    let (store, clock) = (Store::new(pool), clock());
    let user = User {
        id: UserId::new(),
        display_name: None,
        tz: "America/New_York".into(),
        created_at: clock.now(),
        attrs: Attrs::new(),
    };
    store.users.insert(&user).await.unwrap();
    let tokens = Arc::new(JobTokens::new());
    let agent = FakeAgentRunner::new().with_fallback(paid(0.0));
    H {
        store,
        clock,
        agent,
        tokens,
        user: user.id,
    }
}

async fn harness() -> H {
    harness_on("sqlite::memory:").await
}

fn settings(owner: &str, max_concurrent: u32) -> WorkerSettings {
    WorkerSettings {
        owner: owner.into(),
        max_concurrent,
        poll_interval: Duration::from_millis(5),
        lease: DEFAULT_LEASE,
        heartbeat_interval: Duration::from_millis(10),
        shutdown_grace: Duration::from_secs(5),
    }
}

impl H {
    fn worker_with(&self, config: Config, settings: WorkerSettings) -> Worker {
        let deps = WorkerDeps {
            config: Arc::new(config),
            store: self.store.clone(),
            agent: Arc::new(self.agent.clone()),
            clock: self.clock.clone(),
            tokens: self.tokens.clone(),
        };
        Worker::new(deps, settings, [Arc::new(Echo) as Arc<dyn JobHandler>])
    }

    fn worker(&self) -> Worker {
        self.worker_with(Config::defaults(), settings("w1", 1))
    }

    async fn enqueue_for(&self, user: UserId, n: i32) -> Job {
        let job = NewJob::new(user, "echo", json!({ "n": n }), self.clock.now());
        let now = self.clock.now();
        self.store
            .jobs
            .enqueue(job, now)
            .await
            .unwrap()
            .into_inner()
    }

    async fn enqueue(&self, n: i32) -> Job {
        self.enqueue_for(self.user, n).await
    }

    async fn job(&self, id: JobId) -> Job {
        self.store.jobs.get(id).await.unwrap().unwrap()
    }

    async fn other_user(&self) -> UserId {
        let mut u = self.store.users.get(self.user).await.unwrap().unwrap();
        u.id = UserId::new();
        self.store.users.insert(&u).await.unwrap();
        u.id
    }
}

fn paid(cost_usd: f64) -> AgentOutcome {
    AgentOutcome {
        cost_usd,
        structured: Some(json!({ "ok": true })),
        ..AgentOutcome::success("done")
    }
}

fn succeeded(o: Option<JobOutcome>) -> bool {
    matches!(o, Some(JobOutcome::Succeeded(_)))
}

fn refused(o: Option<JobOutcome>) -> bool {
    matches!(o, Some(JobOutcome::Refused { .. }))
}

#[tokio::test]
async fn lease_order_and_expiry_on_last_attempt() {
    let h = harness().await;
    let now = h.clock.now();
    let mut low = NewJob::new(h.user, "echo", json!({}), now);
    low.max_attempts = 1;
    let low = h.store.jobs.enqueue(low, now).await.unwrap().into_inner();
    let mut hi = NewJob::new(h.user, "echo", json!({}), now);
    hi.priority = 5;
    let hi = h.store.jobs.enqueue(hi, now).await.unwrap().into_inner();
    let mut later = NewJob::new(h.user, "echo", json!({}), now);
    (later.priority, later.run_after) = (100, now + chrono::Duration::hours(1));
    h.store.jobs.enqueue(later, now).await.unwrap();

    let ttl = Duration::from_secs(10);
    let lease = || h.store.jobs.lease("w", h.clock.now(), ttl);
    assert_eq!(lease().await.unwrap().unwrap().id, hi.id);
    h.store.jobs.complete(hi.id, "w", now, None).await.unwrap();
    assert_eq!(lease().await.unwrap().unwrap().id, low.id);
    h.clock.advance(Duration::from_secs(11));
    assert!(lease().await.unwrap().is_none());
    let j = h.job(low.id).await;
    assert_eq!(
        (j.status, j.last_error.as_deref()),
        (JobStatus::Failed, Some("lease expired"))
    );
}

/// A file database: real WAL and an 8-connection pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_leases_and_enqueues_never_share_a_job() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness_on(&format!("sqlite://{}", dir.path().join("t.db").display())).await;
    let now = h.clock.now();
    let dup = |_| {
        let (jobs, mut n) = (
            h.store.jobs.clone(),
            NewJob::new(h.user, "echo", json!({}), now),
        );
        n.dedup_key = Some("same".into());
        tokio::spawn(async move { jobs.enqueue(n, now).await.unwrap().get().id })
    };
    let ids: HashSet<JobId> = join_all((0..16).map(dup)).await.into_iter().collect();
    assert_eq!(ids.len(), 1, "one job per dedup key");

    for n in 0..59 {
        h.enqueue(n).await;
    }
    let lease = |w| {
        let jobs = h.store.jobs.clone();
        tokio::spawn(async move {
            let mut got = Vec::new();
            while let Some(j) = jobs
                .lease(&format!("w{w}"), now, Duration::from_secs(600))
                .await
                .unwrap()
            {
                got.push(j.id);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            got
        })
    };
    let per_worker = join_all((0..8).map(lease)).await;
    assert!(
        per_worker.iter().filter(|g| !g.is_empty()).count() > 1,
        "ran concurrently"
    );
    let all: Vec<JobId> = per_worker.into_iter().flatten().collect();
    assert_eq!(
        (all.len(), all.iter().collect::<HashSet<_>>().len()),
        (60, 60)
    );
}

async fn join_all<T: Send + 'static>(
    tasks: impl Iterator<Item = tokio::task::JoinHandle<T>>,
) -> Vec<T> {
    let mut out = Vec::new();
    for t in tasks.collect::<Vec<_>>() {
        out.push(t.await.unwrap());
    }
    out
}

#[tokio::test]
async fn success_records_the_run_and_revokes_the_scoped_token() {
    let mut h = harness().await;
    let seen = Arc::new(std::sync::Mutex::new(None));
    let (t2, s2, c2) = (h.tokens.clone(), seen.clone(), h.clock.clone());
    h.agent = FakeAgentRunner::new().with_handler(move |req| {
        *s2.lock().unwrap() = t2.resolve(&req.mcp.token, c2.now());
        async { Ok(paid(0.25)) }
    });
    assert_eq!(h.worker().run_once().await.unwrap(), None, "empty queue");
    let job = h.enqueue(1).await;

    let Some(JobOutcome::Succeeded(done)) = h.worker().run_once().await.unwrap() else {
        panic!("not succeeded")
    };
    assert_eq!(done.result, Some(json!({ "ok": true })));
    let grant = seen
        .lock()
        .unwrap()
        .clone()
        .expect("token live during the run");
    assert_eq!(
        (grant.job_id, grant.user_id, grant.tools),
        (job.id, h.user, vec!["save".to_string()])
    );
    let req = &h.agent.requests()[0];
    assert_eq!(req.prompt, r#"{"n":1}"#);
    assert!(
        h.tokens.resolve(&req.mcp.token, h.clock.now()).is_none(),
        "revoked"
    );
    let runs = h.store.usage.list_for_job(job.id).await.unwrap();
    assert_eq!((runs.len(), runs[0].cost_usd), (1, 0.25));
}

#[tokio::test]
async fn failures_retry_with_backoff_then_give_up() {
    let failed = || AgentOutcome::failure(AgentExit::Error, "boom");
    let mut h = harness().await;
    h.agent = FakeAgentRunner::scripted([failed(), failed()]);
    h.agent.push_err(Error::Agent("spawn failed".into()));
    let job = h.enqueue(1).await;
    let w = h.worker();
    for backoff in [30, 60] {
        let t0 = h.clock.now();
        let out = w.run_once().await.unwrap();
        assert!(
            matches!(out, Some(JobOutcome::Failed { retrying: true, .. })),
            "{out:?}"
        );
        let j = h.job(job.id).await;
        assert_eq!(
            (j.status, j.run_after),
            (JobStatus::Queued, t0 + chrono::Duration::seconds(backoff))
        );
        assert!(j.last_error.unwrap().contains("boom"));
        h.clock.advance(Duration::from_secs(backoff as u64 - 1));
        assert_eq!(w.run_once().await.unwrap(), None, "not before the backoff");
        h.clock.advance(Duration::from_secs(1));
    }
    let out = w.run_once().await.unwrap();
    assert!(
        matches!(
            out,
            Some(JobOutcome::Failed {
                retrying: false,
                ..
            })
        ),
        "{out:?}"
    );
    assert_eq!(h.job(job.id).await.status, JobStatus::Failed);
    // Every attempt is in the usage ledger, infra errors included.
    let runs = h.store.usage.list_for_job(job.id).await.unwrap();
    assert_eq!(
        runs.iter().map(|r| r.exit).collect::<Vec<_>>(),
        [AgentExit::Error, AgentExit::Error, AgentExit::SpawnFailed]
    );
}

#[tokio::test]
async fn heartbeat_keeps_the_lease_while_running() {
    let mut h = harness().await;
    let stolen = Arc::new(AtomicUsize::new(0));
    let (c2, s2, st2) = (h.clock.clone(), h.store.clone(), stolen.clone());
    h.agent = FakeAgentRunner::new().with_handler(move |_req| {
        let (c, s, st) = (c2.clone(), s2.clone(), st2.clone());
        async move {
            // Longer than the 120 s lease in fake time, with real pauses for the heartbeat.
            for _ in 0..4 {
                c.advance(Duration::from_secs(50));
                tokio::time::sleep(Duration::from_millis(40)).await;
                if s.jobs
                    .lease("thief", c.now(), DEFAULT_LEASE)
                    .await?
                    .is_some()
                {
                    st.fetch_add(1, Ordering::SeqCst);
                }
            }
            Ok(paid(0.0))
        }
    });
    h.enqueue(1).await;
    assert!(succeeded(h.worker().run_once().await.unwrap()));
    assert_eq!(stolen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn runs_at_most_max_concurrent() {
    let (inflight, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (i2, p2) = (inflight.clone(), peak.clone());
    let mut h = harness().await;
    h.agent = FakeAgentRunner::new().with_handler(move |_req| {
        let (i, p) = (i2.clone(), p2.clone());
        async move {
            p.fetch_max(i.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            i.fetch_sub(1, Ordering::SeqCst);
            Ok(paid(0.0))
        }
    });
    for n in 1..=6 {
        h.enqueue(n).await;
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(
        h.worker_with(Config::defaults(), settings("w1", 2))
            .run(async {
                let _ = rx.await;
            }),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while h
            .store
            .usage
            .runs_since(None, h.clock.now() - chrono::Duration::days(1))
            .await
            .unwrap()
            < 6
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("all jobs run");
    tx.send(()).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn daily_job_cap_is_per_user() {
    let h = harness().await;
    let w = h.worker_with(
        Config {
            daily_job_cap: 2,
            ..Config::defaults()
        },
        settings("w1", 1),
    );
    for n in 1..=3 {
        h.enqueue(n).await;
    }
    assert!(succeeded(w.run_once().await.unwrap()));
    assert!(succeeded(w.run_once().await.unwrap()));
    let Some(JobOutcome::Refused { job, reason }) = w.run_once().await.unwrap() else {
        panic!("not refused")
    };
    assert!(reason.contains("daily job cap"), "{reason}");
    assert_eq!(
        (job.status, job.last_error),
        (JobStatus::Failed, Some(reason))
    );
    assert_eq!(h.agent.requests().len(), 2, "agent not spawned");

    h.enqueue_for(h.other_user().await, 4).await;
    assert!(succeeded(w.run_once().await.unwrap()));
}

/// The budget is for the whole box and resets at local midnight (America/New_York).
#[tokio::test]
async fn daily_budget_refuses_until_the_next_local_day() {
    let mut h = harness().await;
    h.agent = FakeAgentRunner::new().with_fallback(paid(0.6));
    let w = h.worker_with(
        Config {
            tz: "America/New_York".into(),
            daily_budget_usd: 1.0,
            ..Config::defaults()
        },
        settings("w1", 1),
    );
    h.enqueue_for(h.other_user().await, 0).await;
    for n in 1..=4 {
        h.enqueue(n).await;
    }
    assert!(succeeded(w.run_once().await.unwrap()));
    // The run that crosses the line may finish.
    assert!(succeeded(w.run_once().await.unwrap()));
    assert!(
        refused(w.run_once().await.unwrap()),
        "spend of every user counts"
    );
    // The clock starts at 07:00 in New York: +12 h is the same day, +18 h the next.
    h.clock.advance(Duration::from_secs(12 * 3600));
    assert!(refused(w.run_once().await.unwrap()));
    h.clock.advance(Duration::from_secs(6 * 3600));
    assert!(succeeded(w.run_once().await.unwrap()));
    assert_eq!(h.agent.requests().len(), 3);
}

#[tokio::test]
async fn shutdown_drains_running_jobs_until_the_grace_period() {
    let started = Arc::new(tokio::sync::Notify::new());
    let s2 = started.clone();
    let mut h = harness().await;
    h.agent = FakeAgentRunner::new().with_handler(move |req| {
        let s = s2.clone();
        async move {
            s.notify_one();
            let slow = req.prompt.contains("\"n\":2");
            tokio::time::sleep(Duration::from_millis(if slow { 60_000 } else { 100 })).await;
            Ok(paid(0.0))
        }
    });
    let shutdown = |grace: Duration| {
        let mut s = settings("w1", 1);
        s.shutdown_grace = grace;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(h.worker_with(Config::defaults(), s).run(async {
            let _ = rx.await;
        }));
        (tx, run)
    };

    // Within the grace period: the running job finishes, no new one starts.
    let (fast, slow) = (h.enqueue(1).await, h.enqueue(2).await);
    let (tx, run) = shutdown(Duration::from_secs(5));
    started.notified().await;
    tx.send(()).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(h.job(fast.id).await.status, JobStatus::Succeeded);
    assert_eq!(h.job(slow.id).await.status, JobStatus::Queued);

    // Past it: the job is abandoned until its lease expires, then another worker reruns it.
    let (tx, run) = shutdown(Duration::from_millis(50));
    started.notified().await;
    tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("returns after the grace period")
        .unwrap()
        .unwrap();
    assert_eq!(h.job(slow.id).await.status, JobStatus::Running);
    h.clock.advance(DEFAULT_LEASE);
    h.agent.push(paid(0.0));
    assert!(succeeded(
        h.worker_with(Config::defaults(), settings("w2", 1))
            .run_once()
            .await
            .unwrap()
    ));
}
