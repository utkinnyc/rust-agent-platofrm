CREATE TABLE users (
    id            TEXT PRIMARY KEY NOT NULL,
    display_name  TEXT,
    tz            TEXT NOT NULL DEFAULT 'UTC',
    created_at    TEXT NOT NULL,
    attrs         TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(attrs))
);

CREATE TABLE devices (
    id            TEXT PRIMARY KEY NOT NULL,
    user_id       TEXT NOT NULL REFERENCES users(id),
    name          TEXT NOT NULL,
    platform      TEXT NOT NULL CHECK (platform IN ('ios','watchos','tvos','web','cli')),
    token_hash    TEXT NOT NULL UNIQUE,          -- sha256 hex of the bearer token
    created_at    TEXT NOT NULL,
    last_seen_at  TEXT,
    revoked_at    TEXT,
    attrs         TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(attrs))
);
CREATE INDEX devices_user ON devices(user_id);

-- Sign-in identities (Apple now, Google later), each linked to a user.
CREATE TABLE identities (
    provider    TEXT NOT NULL,                       -- 'apple'
    subject     TEXT NOT NULL,                       -- the provider's stable user id (`sub`)
    user_id     TEXT NOT NULL REFERENCES users(id),
    email       TEXT,
    created_at  TEXT NOT NULL,
    PRIMARY KEY (provider, subject)
);

CREATE TABLE jobs (
    id                TEXT PRIMARY KEY NOT NULL,
    user_id           TEXT NOT NULL REFERENCES users(id),
    kind              TEXT NOT NULL,
    status            TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued','running','succeeded','failed','cancelled')),
    payload           TEXT NOT NULL CHECK (json_valid(payload)),
    subject           TEXT,
    priority          INTEGER NOT NULL DEFAULT 0,
    dedup_key         TEXT,
    attempts          INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts      INTEGER NOT NULL DEFAULT 3 CHECK (max_attempts >= 1),
    run_after         TEXT NOT NULL,
    lease_owner       TEXT,
    lease_expires_at  TEXT,
    last_error        TEXT,
    result            TEXT CHECK (result IS NULL OR json_valid(result)),
    created_at        TEXT NOT NULL,
    started_at        TEXT,
    finished_at       TEXT,
    updated_at        TEXT NOT NULL,
    attrs             TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(attrs)),
    CHECK ((status = 'running') = (lease_owner IS NOT NULL AND lease_expires_at IS NOT NULL))
);

CREATE INDEX jobs_runnable ON jobs(status, run_after, priority);
CREATE INDEX jobs_lease ON jobs(status, lease_expires_at) WHERE status = 'running';
CREATE INDEX jobs_user_created ON jobs(user_id, created_at);
CREATE INDEX jobs_subject ON jobs(subject) WHERE subject IS NOT NULL;
CREATE UNIQUE INDEX jobs_dedup_live ON jobs(dedup_key)
    WHERE dedup_key IS NOT NULL AND status IN ('queued', 'running');

CREATE TABLE agent_runs (
    id             TEXT PRIMARY KEY NOT NULL,
    user_id        TEXT NOT NULL REFERENCES users(id),
    job_id         TEXT NOT NULL REFERENCES jobs(id),
    model          TEXT NOT NULL,
    started_at     TEXT NOT NULL,
    finished_at    TEXT NOT NULL,
    duration_ms    INTEGER NOT NULL CHECK (duration_ms >= 0),
    turns          INTEGER NOT NULL DEFAULT 0 CHECK (turns >= 0),
    cost_usd       REAL NOT NULL DEFAULT 0 CHECK (cost_usd >= 0),
    input_tokens   INTEGER,
    output_tokens  INTEGER,
    exit           TEXT NOT NULL CHECK (exit IN ('success','error','timeout','max_turns','killed','spawn_failed')),
    denied_tools   TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(denied_tools)),
    final_text     TEXT,
    error          TEXT,
    attrs          TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(attrs))
);
CREATE INDEX agent_runs_started ON agent_runs(started_at);
CREATE INDEX agent_runs_user_started ON agent_runs(user_id, started_at);
CREATE INDEX agent_runs_job ON agent_runs(job_id);

-- Audit log: every MCP tool call, with its job.
CREATE TABLE tool_calls (
    id              TEXT PRIMARY KEY NOT NULL,
    user_id         TEXT NOT NULL REFERENCES users(id),
    job_id          TEXT NOT NULL REFERENCES jobs(id),
    agent_run_id    TEXT,                        -- no FK: the agent_runs row is written after the run ends
    tool            TEXT NOT NULL,
    args            TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(args)),
    ok              INTEGER NOT NULL CHECK (ok IN (0,1)),
    error           TEXT,
    result_summary  TEXT,
    duration_ms     INTEGER NOT NULL DEFAULT 0 CHECK (duration_ms >= 0),
    called_at       TEXT NOT NULL,
    attrs           TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(attrs))
);
CREATE INDEX tool_calls_job ON tool_calls(job_id, called_at);
CREATE INDEX tool_calls_user_called ON tool_calls(user_id, called_at);
