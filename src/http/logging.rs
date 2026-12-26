//! Request ids and one span per request. The span names the route template, never the raw
//! path, so ids stay out of logs. Handler logs nest under it; `require_device` fills the ids.
//! A client's `traceparent` header makes the request part of the client's trace. Each
//! request's latency also goes to the `http.server.request.duration` metric.

use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use opentelemetry::KeyValue;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;
use tracing::Span;
use tracing::field::Empty;

/// Sets/echoes `x-request-id` and logs each request with its status and latency.
pub fn traced<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    let trace = TraceLayer::new_for_http()
        .make_span_with(|req: &Request| {
            let route = req
                .extensions()
                .get::<MatchedPath>()
                .map_or("<unmatched>", MatchedPath::as_str);
            let request_id = req
                .headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            let span = tracing::info_span!(
                "request",
                request_id,
                method = %req.method(),
                route,
                user_id = Empty,
                device_id = Empty,
            );
            let parent = req
                .headers()
                .get("traceparent")
                .and_then(|v| v.to_str().ok());
            crate::telemetry::follow(&span, parent);
            span
        })
        .on_response(|res: &Response, latency: Duration, _: &Span| {
            let (status, latency_ms) = (res.status().as_u16(), latency.as_millis() as u64);
            match status {
                500.. => tracing::error!(status, latency_ms, "response"),
                400.. => tracing::warn!(status, latency_ms, "response"),
                _ => tracing::info!(status, latency_ms, "response"),
            }
        })
        // 5xx already logged by `on_response`, and the cause by `Error::into_response`.
        .on_failure(());
    router
        .layer(axum::middleware::from_fn(record))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(trace)
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
}

async fn record(req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or("<unmatched>", MatchedPath::as_str)
        .to_owned();
    let method = req.method().to_string();
    let started = Instant::now();
    let res = next.run(req).await;
    let attrs = [
        KeyValue::new("http.route", route),
        KeyValue::new("http.request.method", method),
        KeyValue::new(
            "http.response.status_code",
            i64::from(res.status().as_u16()),
        ),
    ];
    let secs = started.elapsed().as_secs_f64();
    crate::metrics::get().http_duration.record(secs, &attrs);
    res
}
