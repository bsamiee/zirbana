use std::collections::HashSet;

use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_semantic_conventions::attribute::HTTP_RESPONSE_STATUS_CODE;

use crate::resources::attribute;
use crate::signals::{Batch, attributes};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Batch {
    pub fn spans(&self) -> impl Iterator<Item = (&[KeyValue], &Span)> {
        match self {
            Self::Traces(request) => request.resource_spans.as_slice(),
            Self::Metrics(_) | Self::Logs(_) => &[],
        }
        .iter()
        .flat_map(|group| group.scope_spans.iter().flat_map(|scope| &scope.spans).map(move |span| (attributes(group.resource.as_ref()), span)))
    }
}

#[must_use]
pub fn is_failed(span: &Span) -> bool {
    span.status.as_ref().is_some_and(|status| status.code() == StatusCode::Error) || matches!(attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE), Some(Value::IntValue(500..=599)))
}

pub(crate) fn trace_id(bytes: &[u8]) -> Option<TraceId> { Some(TraceId::from_bytes(bytes.try_into().ok()?)).filter(|trace| *trace != TraceId::INVALID) }

pub(crate) fn is_first_span(seen: &mut HashSet<(TraceId, SpanId)>, span: &Span) -> bool {
    let id = span.span_id.as_slice().try_into().ok().map(SpanId::from_bytes).filter(|id| *id != SpanId::INVALID);
    trace_id(&span.trace_id).zip(id).is_none_or(|identity| seen.insert(identity))
}
