use core::fmt;
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::{tonic::common::v1::KeyValue, tonic::common::v1::any_value::Value};
use opentelemetry_proto::{tonic::trace::v1::Span, tonic::trace::v1::status::StatusCode};
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE, HTTP_RESPONSE_STATUS_CODE};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Page, Query, QueryKind, Request, joined, named, quoted, severity_name};
use crate::ServiceIdentity;
use crate::signals::attributes::{attribute, text};
use crate::signals::stack_traces::StackTrace;
use crate::signals::{Severity, timestamp};
use crate::storage::database::UnixNanos;
use crate::storage::{StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ErrorFilter {
    pub trace: Option<Uuid>,
    pub severity: Option<Severity>,
    pub contains: Option<String>,
    pub baseline: Option<String>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct ErrorGroup {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub service: ServiceIdentity,
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub exception: Exception,
    pub name: Option<String>,
    pub severity: Option<i32>,
    #[sqlx(try_from = "UnixNanos")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub first: Timestamp,
    #[sqlx(try_from = "UnixNanos")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub last: Timestamp,
    pub span_events: u64,
    pub log_records: u64,
    pub baseline: Option<u64>,
    pub latest_trace: Option<String>,
    #[sqlx(rename = "batch")]
    pub latest_batch: i64,
    pub first_deployment: Option<String>,
    #[sqlx(json)]
    pub resource: BTreeMap<String, serde_json::Value>,
}

impl fmt::Display for ErrorGroup {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = self.exception.kind.as_deref().or_else(|| severity_name(self.severity?)).unwrap_or("failed");
        let occurrences = self.exception.kind.as_ref().map_or_default(|_| format!("{} span events and {} log records", self.span_events, self.log_records));
        let first = Some(self.first).filter(|first| *first < self.last);
        let parts = [
            self.last.to_string(),
            kind.to_owned(),
            self.name.clone().unwrap_or_default(),
            quoted(self.exception.message.as_deref()),
            self.exception.place(),
            occurrences,
            self.baseline.map_or_default(|earlier| if earlier == 0 { "new".to_owned() } else { format!("{earlier} in the baseline") }),
            self.service.to_string(),
            named("first", first),
            named("deployment", self.first_deployment.as_ref().filter(|_| first.is_some())),
            named("trace", self.latest_trace.as_ref()),
        ];
        out.write_str(&joined(" · ", parts))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "TelemetryException"))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Exception {
    pub kind: Option<String>,
    pub function: Option<String>,
    pub file: Option<String>,
    pub frame: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize)]
pub(in crate::storage) struct ErrorRow {
    at: UnixNanos,
    name: Option<String>,
    exception: Exception,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl ErrorRow {
    pub(in crate::storage) fn from_log(log: &LogRecord, body: Option<&str>, at: Timestamp) -> Option<Self> {
        let thrown = Exception::read(&log.attributes, &[], body);
        (thrown.is_some() || log.severity_number >= SeverityNumber::Error.into()).then(|| {
            let exception = thrown.unwrap_or_default();
            Self { at: at.into(), name: nonempty(&log.event_name), exception: Exception { message: exception.message.or_else(|| body.and_then(nonempty)), ..exception } }
        })
    }

    pub(in crate::storage) fn from_span(span: &Span, ended: Timestamp) -> Vec<Self> {
        let failure = |at: Timestamp, exception| Self { at: at.into(), name: nonempty(&span.name), exception };
        let exceptions = span.events.iter().filter(|event| event.name == "exception");
        let mut failures =
            exceptions.filter_map(|event| Some(failure(timestamp(event.time_unix_nano).unwrap_or(ended), Exception::read(&event.attributes, &span.attributes, None)?))).collect::<Vec<_>>();
        if failures.is_empty() && is_failed(span) {
            let message = span.status.as_ref().and_then(|status| nonempty(&status.message));
            failures.push(failure(ended, Exception { message, ..Exception::default() }));
        }
        failures
    }
}

impl Exception {
    pub(super) fn read(attributes: &[KeyValue], context: &[KeyValue], body: Option<&str>) -> Option<Self> {
        let read = |key| text(attributes, key).map(str::to_owned);
        let code = |key| read(key).or_else(|| text(context, key).map(str::to_owned));
        let stacktrace = text(attributes, EXCEPTION_STACKTRACE);
        let printed = stacktrace.or(body).and_then(StackTrace::read).unwrap_or_default();
        let (kind, message) = (read(EXCEPTION_TYPE).or_else(|| printed.kind.map(str::to_owned)), read(EXCEPTION_MESSAGE).or(printed.message));
        let is_thrown = kind.is_some() || message.is_some() || stacktrace.is_some();
        is_thrown.then(|| Self { kind, function: code(CODE_FUNCTION_NAME), file: code(CODE_FILE_PATH), frame: printed.frame.map(str::to_owned), message })
    }

    pub(super) fn place(&self) -> String { joined(" ", [&self.function, &self.file, &self.frame].into_iter().flatten().cloned()) }
}

pub(in crate::storage) fn exception_text(attributes: &[KeyValue]) -> impl Iterator<Item = &str> {
    [EXCEPTION_TYPE, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE].into_iter().filter_map(|key| text(attributes, key))
}

pub(super) fn nonempty(name: &str) -> Option<String> { (!name.is_empty()).then(|| name.to_owned()) }

pub(in crate::storage) fn is_failed(span: &Span) -> bool {
    span.status.as_ref().is_some_and(|status| status.code() == StatusCode::Error) || matches!(attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE), Some(Value::IntValue(500..=599)))
}

// --- [QUERIES]

impl Request for Query<ErrorFilter> {
    type Response = Page<ErrorGroup>;

    const KIND: QueryKind = QueryKind::Errors;

    async fn answer(&self, store: &TelemetryStore, now: Timestamp) -> Result<Page<ErrorGroup>, StoreError> {
        let ErrorFilter { trace, severity, baseline, .. } = &self.filter;
        let mut scope = store.scope(self, now, *trace, baseline.as_deref()).await?;
        let groups = sqlx::query(include_str!("errors.sql")).bind(scope.selection.parameters(&self.filter)?).bind(severity.map(|least| least as i32));
        let rows = groups.fetch_all(&mut *scope.snapshot).await?;
        scope.page_of_rows(&rows)
    }
}
