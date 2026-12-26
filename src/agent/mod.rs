//! Runs `claude -p` for one job. Security boundary: the lockdown flags live in `args.rs`.

mod args;
mod process;
mod stream;

#[cfg(test)]
mod cli_runner_tests;

use std::collections::BTreeMap;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::{AgentExit, Config, Error, JobId, Result, UserId};
use async_trait::async_trait;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, Command};
use tokio::task::JoinHandle;

use crate::agent::process::{Scratch, kill_process_group};
use crate::agent::stream::StreamState;

#[derive(Clone, PartialEq, Eq)]
pub struct McpEndpoint {
    pub url: String,
    /// Per-job bearer token; never log it.
    pub token: String,
}

impl std::fmt::Debug for McpEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpEndpoint")
            .field("url", &self.url)
            .field("token", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAttachment {
    pub media_type: String,
    pub base64: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentRequest {
    pub job_id: JobId,
    pub user_id: UserId,
    pub prompt: String,
    pub images: Vec<ImageAttachment>,
    /// `--append-system-prompt`.
    pub system_prompt_append: Option<String>,
    /// Qualified names (`mcp__example__get_document`, `Skill`); everything else is denied.
    pub allowed_tools: Vec<String>,
    pub mcp: McpEndpoint,
    pub max_turns: u32,
    pub timeout: Duration,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentOutcome {
    pub exit: AgentExit,
    /// Empty on failure.
    pub final_text: String,
    pub structured: Option<serde_json::Value>,
    pub cost_usd: f64,
    pub turns: u32,
    pub duration: Duration,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub denied_tools: Vec<String>,
    pub errors: Vec<String>,
}

impl AgentOutcome {
    pub fn is_success(&self) -> bool {
        self.exit == AgentExit::Success
    }

    pub fn success(text: impl Into<String>) -> Self {
        Self {
            exit: AgentExit::Success,
            final_text: text.into(),
            structured: None,
            cost_usd: 0.0,
            turns: 1,
            duration: Duration::ZERO,
            input_tokens: None,
            output_tokens: None,
            denied_tools: vec![],
            errors: vec![],
        }
    }

    pub fn failure(exit: AgentExit, error: impl Into<String>) -> Self {
        Self {
            exit,
            final_text: String::new(),
            errors: vec![error.into()],
            ..Self::success("")
        }
    }
}

/// `Err` only for infrastructure problems; a run that ends badly is an `Ok` outcome with a
/// non-success `exit`, and its cost still counts.
#[async_trait]
pub trait AgentRunner: Send + Sync {
    async fn run(&self, req: AgentRequest) -> Result<AgentOutcome>;
}

// The CLI starts with an empty env plus these, so server secrets (R2 keys etc.) never reach it.
const ENV_PASSTHROUGH: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "TMPDIR",
    "ANTHROPIC_API_KEY",
];

const STDERR_TAIL_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCliConfig {
    pub claude_bin: String,
    pub plugin_dir: Option<String>,
    /// Tests only; never the MCP token.
    pub extra_env: BTreeMap<String, String>,
    pub mcp_server: String,
    pub system_prompt: String,
}

impl ClaudeCliConfig {
    pub fn new(config: &Config, mcp_server: &str, system_prompt: &str) -> Self {
        Self {
            mcp_server: mcp_server.into(),
            system_prompt: system_prompt.into(),
            claude_bin: config.claude_bin.clone(),
            plugin_dir: config.plugin_dir.clone(),
            extra_env: BTreeMap::new(),
        }
    }
}

pub struct ClaudeCliRunner {
    config: ClaudeCliConfig,
}

impl ClaudeCliRunner {
    pub fn new(config: ClaudeCliConfig) -> Self {
        Self { config }
    }

    fn command(
        &self,
        req: &AgentRequest,
        allowed: &[String],
        scratch: &Scratch,
    ) -> Result<Command> {
        let mcp_path = scratch.write_secret(
            "mcp.json",
            &args::mcp_config_json(&req.mcp, &self.config.mcp_server),
        )?;
        let argv = args::build_args(
            req,
            allowed,
            &mcp_path.to_string_lossy(),
            self.config.plugin_dir.as_deref(),
            &self.config.system_prompt,
        );
        let mut cmd = Command::new(&self.config.claude_bin);
        cmd.args(&argv)
            .current_dir(scratch.work_dir())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // Own process group, so a timeout can kill the CLI and everything it started.
            .process_group(0);
        for k in ENV_PASSTHROUGH {
            if let Ok(v) = std::env::var(k) {
                cmd.env(k, v);
            }
        }
        // Also turns off auto-update and telemetry.
        cmd.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        cmd.envs(&self.config.extra_env);
        Ok(cmd)
    }
}

#[async_trait]
impl AgentRunner for ClaudeCliRunner {
    async fn run(&self, req: AgentRequest) -> Result<AgentOutcome> {
        let allowed = args::validate_allowed_tools(&req.allowed_tools, &self.config.mcp_server)?;
        if req.timeout.is_zero() || req.max_turns == 0 {
            return Err(Error::Agent("timeout and max_turns must be > 0".into()));
        }
        let scratch = Scratch::create()?;
        let mut cmd = self.command(&req, &allowed, &scratch)?;

        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(job = %req.job_id, bin = %self.config.claude_bin, "agent spawn failed: {e}");
                return Ok(AgentOutcome::failure(
                    AgentExit::SpawnFailed,
                    format!("could not start {:?}: {e}", self.config.claude_bin),
                ));
            }
        };
        let pgid = child.id();
        tracing::info!(job = %req.job_id, pid = ?pgid, model = %req.model, "agent started");
        let stderr = child.stderr.take().map(stderr_tail);

        let mut state = StreamState::new(&allowed);
        let message = user_message(&req).to_string() + "\n";
        let waited =
            tokio::time::timeout(req.timeout, converse(&mut child, &message, &mut state)).await;
        let elapsed = started.elapsed();
        let (timed_out, exit_ok) = match waited {
            Ok(Ok(status)) => (false, Some(status.success())),
            Ok(Err(e)) => {
                state.errors.push(format!("waiting for the CLI: {e}"));
                (false, None)
            }
            Err(_) => (true, None),
        };

        // Also reaps anything the CLI left behind.
        if let Some(pgid) = pgid {
            kill_process_group(pgid);
        }
        if timed_out {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
            tracing::warn!(job = %req.job_id, "agent timed out after {elapsed:?}; process group killed");
        }
        let stderr = match stderr {
            Some(t) => tokio::time::timeout(Duration::from_secs(2), t)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default(),
            None => String::new(),
        };

        let outcome = state.finish(timed_out, exit_ok, elapsed);
        Ok(finalize(outcome, &stderr, &req))
    }
}

/// Dropping stdin after the one message tells the CLI nothing more is coming.
async fn converse(
    child: &mut Child,
    message: &str,
    state: &mut StreamState,
) -> std::io::Result<ExitStatus> {
    if let Some(mut stdin) = child.stdin.take()
        && let Err(e) = stdin.write_all(message.as_bytes()).await
    {
        state
            .errors
            .push(format!("writing the message to stdin: {e}"));
    }
    if let Some(stdout) = child.stdout.take() {
        let mut lines = BufReader::new(stdout).lines();
        while state.result.is_none() {
            match lines.next_line().await {
                Ok(Some(line)) => state.push_line(&line),
                Ok(None) => break,
                Err(e) => {
                    state.errors.push(format!("reading stdout: {e}"));
                    break;
                }
            }
        }
    }
    child.wait().await
}

/// Keeps the last few KB; stderr must be drained or the CLI blocks on a full pipe.
fn stderr_tail(mut err: ChildStderr) -> JoinHandle<String> {
    tokio::spawn(async move {
        let mut tail: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = err.read(&mut buf).await {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > STDERR_TAIL_BYTES {
                tail.drain(..tail.len() - STDERR_TAIL_BYTES);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    })
}

fn finalize(mut outcome: AgentOutcome, stderr: &str, req: &AgentRequest) -> AgentOutcome {
    let stderr = redact(stderr.trim(), &req.mcp.token);
    if !outcome.is_success() && !stderr.is_empty() {
        outcome.errors.push(format!("stderr: {stderr}"));
    }
    for e in &mut outcome.errors {
        *e = redact(e, &req.mcp.token);
    }
    if !outcome.denied_tools.is_empty() {
        tracing::warn!(job = %req.job_id, denied = ?outcome.denied_tools, "agent tried tools outside its allowlist");
    }
    tracing::info!(
        job = %req.job_id,
        exit = ?outcome.exit,
        cost_usd = outcome.cost_usd,
        turns = outcome.turns,
        "agent finished"
    );
    outcome
}

fn user_message(req: &AgentRequest) -> serde_json::Value {
    let mut content: Vec<serde_json::Value> = req
        .images
        .iter()
        .map(|img| {
            json!({
                "type": "image",
                "source": { "type": "base64", "media_type": img.media_type, "data": img.base64 },
            })
        })
        .collect();
    content.push(json!({ "type": "text", "text": req.prompt }));
    json!({
        "type": "user",
        "message": { "role": "user", "content": content },
        "parent_tool_use_id": null,
    })
}

fn redact(s: &str, token: &str) -> String {
    if token.is_empty() {
        s.to_string()
    } else {
        s.replace(token, "<redacted>")
    }
}
