//! App metrics, exported over OTLP by [`crate::telemetry::init`]. Labels must stay low
//! cardinality: never a user, job or request id.

use std::sync::OnceLock;

use opentelemetry::metrics::{Counter, Histogram};

pub struct Metrics {
    pub http_duration: Histogram<f64>,
    pub job_duration: Histogram<f64>,
    pub job_queue_wait: Histogram<f64>,
    pub agent_cost: Counter<f64>,
    pub agent_tokens: Counter<u64>,
    pub mcp_tool_duration: Histogram<f64>,
}

/// Instruments bind to the meter provider on first use, so `telemetry::init` must run first.
pub fn get() -> &'static Metrics {
    static M: OnceLock<Metrics> = OnceLock::new();
    M.get_or_init(|| {
        let m = opentelemetry::global::meter("rust-agent-platform");
        let secs = |name: &'static str| m.f64_histogram(name).with_unit("s").build();
        Metrics {
            http_duration: secs("http.server.request.duration"),
            job_duration: secs("job.duration"),
            job_queue_wait: secs("job.queue_wait"),
            agent_cost: m.f64_counter("agent.cost_usd").build(),
            agent_tokens: m.u64_counter("agent.tokens").build(),
            mcp_tool_duration: secs("mcp.tool.duration"),
        }
    })
}
