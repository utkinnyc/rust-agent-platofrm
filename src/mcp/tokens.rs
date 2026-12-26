//! Per-job MCP tokens: issued before the CLI starts, revoked after, resolved per request.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};

use crate::{AgentRunId, JobId, UserId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobGrant {
    pub job_id: JobId,
    pub user_id: UserId,
    pub agent_run_id: Option<AgentRunId>,
    /// Unqualified tool names.
    pub tools: Vec<String>,
    pub expires_at: DateTime<Utc>,
    /// The job's span, so tool calls join its trace.
    pub traceparent: Option<String>,
}

/// Shared by the MCP server and the worker; tokens are stored hashed.
#[derive(Debug, Default)]
pub struct JobTokens {
    grants: Mutex<HashMap<String, JobGrant>>,
}

impl JobTokens {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(&self, grant: JobGrant) -> String {
        let token = crate::auth::generate_token();
        let mut g = self.grants.lock().unwrap();
        let now = Utc::now();
        g.retain(|_, v| v.expires_at > now);
        g.insert(crate::auth::hash_token(&token), grant);
        token
    }

    pub fn resolve(&self, token: &str, now: DateTime<Utc>) -> Option<JobGrant> {
        let g = self.grants.lock().unwrap();
        g.get(&crate::auth::hash_token(token))
            .filter(|v| now < v.expires_at)
            .cloned()
    }

    pub fn revoke(&self, token: &str) {
        let mut g = self.grants.lock().unwrap();
        g.remove(&crate::auth::hash_token(token));
    }
}
