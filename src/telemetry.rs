//! Logs to stdout (JSON when `LOG_FORMAT=json`). With `OTEL_EXPORTER_OTLP_ENDPOINT` set, spans
//! and [`crate::metrics`] also go out over OTLP; with `PYROSCOPE_URL` set, CPU profiles go to Pyroscope.
//! Traces cross process and queue boundaries as W3C `traceparent` strings.

use std::collections::HashMap;

use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use pyroscope::PyroscopeAgent;
use pyroscope::backend::{BackendConfig, PprofConfig, pprof_backend};
use pyroscope::pyroscope::{PyroscopeAgentBuilder, PyroscopeAgentRunning};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Flushes traces and stops the profiler on drop; keep it alive for the whole run.
pub struct Telemetry {
    traces: Option<SdkTracerProvider>,
    metrics: Option<SdkMeterProvider>,
    profiler: Option<PyroscopeAgent<PyroscopeAgentRunning>>,
}

/// `export` turns on traces and profiles (if configured); one-shot commands pass false.
pub fn init(service: &str, default_filter: &str, export: bool) -> Result<Telemetry, BoxError> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| default_filter.into());
    let (text, json) = if env("LOG_FORMAT").as_deref() == Some("json") {
        (None, Some(fmt::layer().json()))
    } else {
        (Some(fmt::layer()), None)
    };

    let otlp = env("OTEL_EXPORTER_OTLP_ENDPOINT").is_some() && export;
    let resource = || {
        Resource::builder()
            .with_service_name(service.to_owned())
            .build()
    };
    let traces = match otlp {
        true => Some(
            SdkTracerProvider::builder()
                .with_batch_exporter(
                    opentelemetry_otlp::SpanExporter::builder()
                        .with_http()
                        .build()?,
                )
                .with_resource(resource())
                .build(),
        ),
        false => None,
    };
    let metrics = match otlp {
        true => Some(
            SdkMeterProvider::builder()
                .with_periodic_exporter(
                    opentelemetry_otlp::MetricExporter::builder()
                        .with_http()
                        .build()?,
                )
                .with_resource(resource())
                .build(),
        ),
        false => None,
    };
    if let Some(m) = &metrics {
        opentelemetry::global::set_meter_provider(m.clone());
    }
    let otel = traces
        .as_ref()
        .map(|p| tracing_opentelemetry::layer().with_tracer(p.tracer(service.to_owned())));
    tracing_subscriber::registry()
        .with(filter)
        .with(text)
        .with(json)
        .with(otel)
        .init();

    let profiler = match env("PYROSCOPE_URL").filter(|_| export) {
        Some(url) => {
            let backend = pprof_backend(PprofConfig::default(), BackendConfig::default());
            let version = env!("CARGO_PKG_VERSION");
            Some(
                PyroscopeAgentBuilder::new(url, service, 100, "pyroscope-rs", version, backend)
                    .build()?
                    .start()?,
            )
        }
        None => None,
    };
    Ok(Telemetry {
        traces,
        metrics,
        profiler,
    })
}

/// The current span as a `traceparent`; `None` when traces are off.
pub fn traceparent() -> Option<String> {
    let mut carrier = HashMap::new();
    TraceContextPropagator::new().inject_context(&Span::current().context(), &mut carrier);
    carrier.remove("traceparent")
}

/// Makes `span` a child of `traceparent`; only works before the span is first entered.
pub fn follow(span: &Span, traceparent: Option<&str>) {
    let Some(tp) = traceparent else { return };
    let carrier = HashMap::from([("traceparent".to_owned(), tp.to_owned())]);
    // Fails only when traces are off.
    let _ = span.set_parent(TraceContextPropagator::new().extract(&carrier));
}

impl Drop for Telemetry {
    fn drop(&mut self) {
        if let Some(p) = self.traces.take() {
            let _ = p.shutdown();
        }
        if let Some(m) = self.metrics.take() {
            let _ = m.shutdown();
        }
        if let Some(Ok(ready)) = self.profiler.take().map(PyroscopeAgent::stop) {
            ready.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_continues_the_trace() {
        let provider = SdkTracerProvider::builder().build();
        let otel = tracing_opentelemetry::layer().with_tracer(provider.tracer("test"));
        let _guard = tracing_subscriber::registry().with(otel).set_default();
        let parent = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

        let span = tracing::info_span!("child");
        follow(&span, Some(parent));
        let child = span.in_scope(traceparent).unwrap();

        assert_eq!(&child[..35], &parent[..35]);
        assert_ne!(child, parent);
    }
}
