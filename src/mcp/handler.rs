//! [`McpState`] as the rmcp `ServerHandler`.

use std::time::Instant;

use tracing::Instrument;

use rmcp::handler::server::tool::{IntoCallToolResult, ToolCallContext};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
    MetaObject, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Value, json};

use super::{Call, MAX_RESULT_BYTES, McpState, ToolOut, ToolSet, summarize_args, truncate};
use crate::mcp::JobGrant;
use crate::{Error, ToolCall, ToolCallId};

const SUMMARY_KEY: &str = "audit_summary";

impl IntoCallToolResult for ToolOut {
    fn into_call_tool_result(self) -> Result<CallToolResponse, McpError> {
        let mut r = CallToolResult::structured(self.value);
        // Carries the summary to `call_tool`, which strips it before replying.
        r.meta = Some(MetaObject(
            [(SUMMARY_KEY.to_string(), self.summary.into())]
                .into_iter()
                .collect(),
        ));
        Ok(r.into())
    }
}

impl IntoCallToolResult for Error {
    fn into_call_tool_result(self) -> Result<CallToolResponse, McpError> {
        Ok(error_result(&self).into())
    }
}

fn error_result(e: &Error) -> CallToolResult {
    CallToolResult::structured_error(json!({
        "error": { "code": e.code(), "message": truncate(&e.to_string(), 500) }
    }))
}

fn grant_of(ctx: &RequestContext<RoleServer>) -> Result<JobGrant, McpError> {
    ctx.extensions
        .get::<http::request::Parts>()
        .and_then(|p| p.extensions.get::<JobGrant>())
        .cloned()
        .ok_or_else(|| {
            McpError::invalid_request("unauthorized: no valid job token on this request", None)
        })
}

impl<T: ToolSet> ServerHandler for McpState<T> {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(T::NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(T::INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let grant = grant_of(&context)?;
        let router = self.tools.router();
        let tools = grant.tools.iter().filter_map(|t| router.get(t).cloned());
        Ok(ListToolsResult::with_all_items(tools.collect()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.router().get(name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let grant = grant_of(&context)?;
        let span = tracing::info_span!("mcp_tool", tool = %request.name, job_id = %grant.job_id);
        crate::telemetry::follow(&span, grant.traceparent.as_deref());
        self.call(grant, request, context).instrument(span).await
    }
}

impl<T: ToolSet> McpState<T> {
    async fn call(
        &self,
        grant: JobGrant,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let started = Instant::now();
        let now = self.clock.now();
        let name = truncate(&request.name, 64);
        let args = summarize_args(&Value::Object(
            request.arguments.clone().unwrap_or_default(),
        ));
        let known = self.tools.router().has_route(&request.name);

        let mut result = if !known {
            error_result(&Error::Invalid(format!("unknown tool {name:?}")))
        } else if !grant.tools.contains(&name) {
            error_result(&Error::Forbidden(format!(
                "tool {name} is not allowed for this job"
            )))
        } else {
            context.extensions.insert(Call {
                grant: grant.clone(),
                now,
            });
            let call = ToolCallContext::new(&*self.tools, request, context);
            match self.tools.router().call(call).await {
                Ok(CallToolResponse::Complete(r)) => r,
                Ok(other) => return Ok(other),
                // Only the argument extractors fail this way; the model can fix those.
                Err(e) => error_result(&Error::Invalid(e.message.into())),
            }
        };
        let summary = result
            .meta
            .take()
            .and_then(|m| m.0.get(SUMMARY_KEY)?.as_str().map(str::to_owned));
        let bytes = serde_json::to_vec(&result.structured_content).map_or(0, |b| b.len());
        if bytes > MAX_RESULT_BYTES {
            result = error_result(&Error::Invalid(format!(
                "result is {bytes} bytes (max {MAX_RESULT_BYTES}); narrow the date range or lower the limit"
            )));
        }
        let ok = result.is_error != Some(true);
        let error = (!ok).then(|| {
            let v = result.structured_content.as_ref();
            v.and_then(|v| v["error"]["message"].as_str())
                .unwrap_or_default()
                .to_owned()
        });

        let call = ToolCall {
            id: ToolCallId::new(),
            user_id: grant.user_id,
            job_id: grant.job_id,
            agent_run_id: grant.agent_run_id,
            tool: name,
            args,
            ok,
            error: error.clone(),
            result_summary: summary.filter(|_| ok).map(|s| truncate(&s, 200)),
            duration_ms: started.elapsed().as_millis() as i64,
            called_at: now,
            attrs: Default::default(),
        };
        if let Err(e) = self.store.audit.record(&call).await {
            tracing::error!(error = %e, tool = %call.tool, job = %call.job_id, "mcp: audit write failed");
        }
        tracing::info!(
            tool = %call.tool, job = %call.job_id, ok = call.ok, ms = call.duration_ms,
            "mcp tool call"
        );
        // Unknown names come from the model, so they'd add a series each.
        let tool = if known {
            call.tool.clone()
        } else {
            "<unknown>".into()
        };
        let attrs = [
            opentelemetry::KeyValue::new("tool", tool),
            opentelemetry::KeyValue::new("ok", call.ok),
        ];
        let secs = started.elapsed().as_secs_f64();
        crate::metrics::get().mcp_tool_duration.record(secs, &attrs);
        match error {
            Some(e) if !known => Err(McpError::invalid_params(e, None)),
            _ => Ok(result.into()),
        }
    }
}
