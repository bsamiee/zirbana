use core::fmt;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::{tonic::common::v1::KeyValue, tonic::common::v1::any_value::Value};
use opentelemetry_proto::{tonic::trace::v1::Span, tonic::trace::v1::status::StatusCode};
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE, HTTP_RESPONSE_STATUS_CODE};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use uuid::Uuid;

use super::{Page, Query, field, line, phrase, severity_name};
use crate::ServiceIdentity;
use crate::signals::attributes::{attribute, text};
use crate::signals::{Severity, timestamp};
use crate::storage::database::UnixNanos;
use crate::storage::{StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ErrorFilter {
    pub trace: Option<Uuid> = None,
    pub severity: Option<Severity> = None,
    pub contains: Option<String> = None,
    pub baseline: Option<String> = None,
}

impl ErrorFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<ErrorGroup>, StoreError> {
        let (mut snapshot, selection) = store.select(query, now, query.after).await?;
        let groups = sqlx::query(include_str!("errors.sql")).bind(Json(&selection)).bind(query.filter.severity.map(|least| least as i32)).bind(query.filter.contains.as_deref().map(phrase));
        selection.page_of_rows(&groups.fetch_all(&mut *snapshot).await?)
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct ErrorGroup {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub service: ServiceIdentity,
    #[serde(flatten)]
    #[sqlx(json)]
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
        let first = Some(self.first).filter(|first| *first < self.last);
        out.write_str(&line([
            Some(self.last.to_string()),
            Some(kind.to_owned()),
            self.name.clone(),
            self.exception.message.as_deref().map(|message| serde_json::Value::from(message).to_string()),
            Some(self.exception.place()),
            self.exception.kind.as_ref().map(|_| format!("{} span events and {} log records", self.span_events, self.log_records)),
            self.baseline.map(|earlier| if earlier == 0 { "new".to_owned() } else { format!("{earlier} in the baseline") }),
            Some(self.service.to_string()),
            field("first", first),
            field("deployment", self.first_deployment.as_ref().filter(|_| first.is_some())),
            field("trace", self.latest_trace.as_ref()),
        ]))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "TelemetryException"))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exception {
    pub kind: Option<String>,
    pub function: Option<String>,
    pub file: Option<String>,
    pub frame: Option<String>,
    pub message: Option<String>,
}

impl Exception {
    pub(super) fn read(attributes: &[KeyValue], context: &[KeyValue], body: Option<&str>) -> Option<Self> {
        let read = |key| text(attributes, key).map(str::to_owned);
        let code = |key| read(key).or_else(|| text(context, key).map(str::to_owned));
        let stacktrace = text(attributes, EXCEPTION_STACKTRACE);
        let printed = stacktrace.or(body).and_then(Self::printed).unwrap_or_default();
        let (kind, message) = (read(EXCEPTION_TYPE).or(printed.kind), read(EXCEPTION_MESSAGE).or(printed.message));
        let is_thrown = kind.is_some() || message.is_some() || stacktrace.is_some();
        is_thrown.then(|| Self { kind, function: code(CODE_FUNCTION_NAME), file: code(CODE_FILE_PATH), frame: printed.frame, message })
    }

    pub fn place(&self) -> String { [&self.function, &self.file, &self.frame].into_iter().flatten().join(" ") }
}

#[derive(Debug, Serialize)]
pub(in crate::storage) struct ErrorRow {
    at: UnixNanos,
    name: Option<String>,
    exception: Exception,
    identity: Option<Uuid>,
}

impl ErrorRow {
    pub(in crate::storage) fn from_log(resource: &[KeyValue], log: &LogRecord, body: Option<&str>, at: Timestamp) -> Option<Self> {
        let thrown = Exception::read(&log.attributes, &[], body);
        (thrown.is_some() || log.severity_number >= SeverityNumber::Error.into()).then(|| {
            let exception = thrown.unwrap_or_default();
            Self::new(resource, at, nonempty(&log.event_name), Exception { message: exception.message.or_else(|| body.and_then(nonempty)), ..exception })
        })
    }

    pub(in crate::storage) fn from_span(resource: &[KeyValue], span: &Span, ended: Timestamp) -> Vec<Self> {
        let exceptions = span.events.iter().filter(|event| event.name == "exception");
        let thrown = exceptions.filter_map(|event| Some((timestamp(event.time_unix_nano).unwrap_or(ended), Exception::read(&event.attributes, &span.attributes, None)?))).collect_vec();
        let message = || span.status.as_ref().and_then(|status| nonempty(&status.message));
        let unexplained = (thrown.is_empty() && is_failed(span)).then(|| (ended, Exception { message: message(), ..Exception::default() }));
        thrown.into_iter().chain(unexplained).sorted_by_key(|(at, _)| *at).map(|(at, exception)| Self::new(resource, at, nonempty(&span.name), exception)).collect()
    }

    fn new(resource: &[KeyValue], at: Timestamp, name: Option<String>, exception: Exception) -> Self {
        let program = ServiceIdentity { deployment: None, ..ServiceIdentity::read(resource).program() };
        let place = exception.kind.as_ref().and_then(|kind| serde_json::to_vec(&(program, kind, exception.place())).ok());
        Self { at: at.into(), name, exception, identity: place.map(|place| Uuid::new_v5(&Uuid::nil(), &place)) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(in crate::storage) fn exception_text(attributes: &[KeyValue]) -> impl Iterator<Item = &str> {
    [EXCEPTION_TYPE, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE].into_iter().filter_map(|key| text(attributes, key))
}

pub(in crate::storage) fn is_failed(span: &Span) -> bool {
    span.status.as_ref().is_some_and(|status| status.code() == StatusCode::Error) || matches!(attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE), Some(Value::IntValue(500..=599)))
}

pub(super) fn nonempty(name: &str) -> Option<String> { (!name.is_empty()).then(|| name.to_owned()) }
