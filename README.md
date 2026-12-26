# Rust Agent Platform

Run background agent jobs from a Rust service. SQLite stores the queue, run costs and tool-call audit records. Your application defines the jobs, prompts and tools. The library provides a worker, a Claude CLI adapter and a fake agent for tests.

## Try a job locally

Use a current stable Rust toolchain (edition 2024) on macOS or Linux with a C/C++ toolchain and CMake. The following test uses an in-memory database and a scripted agent. It requires no model account, network service or API key.

```sh
cargo test --locked --test jobs success_records_the_run_and_revokes_the_scoped_token
```

The [echo handler and test harness](tests/jobs.rs) show the whole lifecycle. The worker leases a job, issues a token scoped to one user and one tool, then calls the fake agent. The test checks the stored result, the simulated cost and token revocation.

## Use the library

Use the Cargo package `rust-agent-platform` as a path or Git dependency. Enable the `testing` feature in development dependencies for the fake agent, fixed clock and in-memory blob store.

Initialize a dedicated SQLite database once at startup. The schema is embedded in the crate.

```rust
use rust_agent_platform::{db, Result};

async fn open_store(url: &str) -> Result<db::Store> {
    let pool = db::connect(url).await?;
    db::MIGRATOR.run(&pool).await?;
    Ok(db::Store::new(pool))
}

# #[tokio::main]
# async fn main() -> Result<()> {
#     open_store("sqlite::memory:").await?;
#     Ok(())
# }
```

1. Implement [JobHandler](src/jobs.rs) to turn a job payload into an agent request. Specify the tools the job can call.
2. Implement [ToolSet](src/mcp/mod.rs) for application tools. Share a single `JobTokens` instance between the worker and the loopback MCP server. Scope data access to the user in each grant.
3. Supply an [AgentRunner](src/agent/mod.rs). Use `FakeAgentRunner` for tests or configure `ClaudeCliRunner` with a trusted executable and plugin directory for live use.
4. Enqueue a `NewJob` for an existing user. Use `Worker::run_once` for a single job or `Worker::run` with a shutdown signal. Design writes to tolerate retries.

## Runtime data

[Config](src/config.rs) reads settings from the environment. Defaults use local storage, UTC and a new local signing key per configuration instance. Set `LOCAL_SIGNING_SECRET` outside the repository if signed links must survive restarts or work across instances. Keep development sign-in disabled outside local testing.

Job payloads, agent results, errors and tool argument summaries can contain sensitive data. Protect the database, blob directory and telemetry. Only pass data the agent needs. Run the CLI under a dedicated OS identity with limited access. Temporary working directories and tool permissions do not provide OS isolation.

Live agent calls can incur charges. The worker checks recorded spending before starting a job. In-flight runs can exceed the configured daily budget.

## Development checks

```sh
cargo fmt --all --check
cargo build --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
```

The default suite uses shell fixtures in place of the Claude CLI. The live R2 storage test stays ignored because it needs credentials and a real bucket.
