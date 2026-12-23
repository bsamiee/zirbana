use std::collections::{BTreeMap, HashMap};

use opentelemetry::Context;
use opentelemetry::global::get_text_map_propagator;
use opentelemetry::trace::TraceContextExt;
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn current_headers() -> BTreeMap<String, String> {
    let mut headers = HashMap::new();
    let context = Span::current().context();
    let context = if context.has_active_span() { context } else { Context::current() };
    get_text_map_propagator(|propagator| propagator.inject_context(&context, &mut headers));
    headers.into_iter().collect()
}

pub(crate) fn continue_trace(span: &Span, headers: &BTreeMap<String, String>) {
    let headers = headers.clone().into_iter().collect::<HashMap<_, _>>();
    let sender = get_text_map_propagator(|propagator| propagator.extract_with_context(&Context::new(), &headers));
    sender.has_active_span().then(|| span.set_parent(sender));
}
