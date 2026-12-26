//! The loopback MCP server: rmcp's stateless Streamable HTTP service on `POST /mcp`, plus
//! per-job bearer auth, the grant check, a result size cap and an audit row per call.

use std::future::Future;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum_extra::TypedHeader;
use axum_extra::headers::Authorization;
use axum_extra::headers::authorization::Bearer;
use axum_extra::typed_header::TypedHeaderRejection;
use chrono::{DateTime, Utc};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::db::Store;
use crate::time::Clock;
use crate::{Config, Error, Result};

mod audit;
mod handler;
mod tokens;
pub mod validate;

use audit::{summarize_args, truncate};
pub use tokens::{JobGrant, JobTokens};
pub use validate::Parameters;

const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Bigger results are refused with a hint to narrow the query.
const MAX_RESULT_BYTES: usize = 512 * 1024;

/// A tool result plus a one-line summary for the audit log.
pub struct ToolOut {
    pub value: Value,
    pub summary: String,
}

impl ToolOut {
    pub fn new(value: Value, summary: impl Into<String>) -> Self {
        Self {
            value,
            summary: summary.into(),
        }
    }
}

/// Tools take it as rmcp's `Extension<Call>`.
#[derive(Clone)]
pub struct Call {
    pub grant: JobGrant,
    pub now: DateTime<Utc>,
}

pub trait ToolSet: Sized + Send + Sync + 'static {
    /// The agent sees `mcp__<NAME>__<tool>`.
    const NAME: &'static str;
    const INSTRUCTIONS: &'static str;
    fn router(&self) -> &ToolRouter<Self>;
}

pub struct McpState<T> {
    pub config: Arc<Config>,
    pub store: Store,
    pub clock: Clock,
    pub tokens: Arc<JobTokens>,
    pub tools: Arc<T>,
}

impl<T> Clone for McpState<T> {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            store: self.store.clone(),
            clock: self.clock.clone(),
            tokens: self.tokens.clone(),
            tools: self.tools.clone(),
        }
    }
}

fn router<T: ToolSet>(state: McpState<T>, ct: CancellationToken) -> axum::Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_max_request_body_bytes(MAX_REQUEST_BYTES)
        .with_cancellation_token(ct);
    let handler = state.clone();
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    axum::Router::new()
        .route_service("/mcp", service)
        .layer(axum::middleware::from_fn_with_state(
            state,
            require_job_token::<T>,
        ))
}

async fn require_job_token<T>(
    State(state): State<McpState<T>>,
    bearer: Result<TypedHeader<Authorization<Bearer>>, TypedHeaderRejection>,
    mut req: Request,
    next: Next,
) -> Response {
    let grant = bearer.ok().and_then(|TypedHeader(Authorization(b))| {
        state.tokens.resolve(b.token(), state.clock.now())
    });
    let Some(grant) = grant else {
        tracing::warn!("mcp: refused request without a valid job token");
        return Error::Unauthorized.into_response();
    };
    req.extensions_mut().insert(grant);
    next.run(req).await
}

pub async fn serve<T: ToolSet>(
    state: McpState<T>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let addr = state.config.mcp_addr();
    let listener = TcpListener::bind(&addr)
        .await
        .map_err(|e| Error::Internal(format!("mcp: bind {addr}: {e}")))?;
    serve_on(listener, state, shutdown).await
}

/// The caller must bind `listener` to loopback.
pub async fn serve_on<T: ToolSet>(
    listener: TcpListener,
    state: McpState<T>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let ct = CancellationToken::new();
    let app = router(state, ct.clone());
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(%addr, "mcp server listening");
    }
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown.await;
            ct.cancel();
        })
        .await
        .map_err(|e| Error::Internal(format!("mcp: serve: {e}")))
}
