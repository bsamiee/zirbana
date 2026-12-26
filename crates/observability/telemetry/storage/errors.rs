use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::{tonic::common::v1::KeyValue, tonic::common::v1::any_value::Value};
use opentelemetry_proto::{tonic::trace::v1::Span, tonic::trace::v1::status::StatusCode};
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE, HTTP_RESPONSE_STATUS_CODE};
use serde::{Deserialize, Serialize};

use super::{Page, Query, ServiceIdentity, StoreError, TelemetryStore, database::UnixNanos};
use crate::signals::{attribute, text, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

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
    pub latest_trace: Option<String>,
    #[sqlx(rename = "batch")]
    pub latest_batch: i64,
    pub first_deployment: Option<String>,
    #[sqlx(json)]
    pub resource: BTreeMap<String, serde_json::Value>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Default, Serialize, Deserialize, sqlx::FromRow)]
pub struct Exception {
    pub kind: Option<String>,
    pub function: Option<String>,
    pub file: Option<String>,
    pub frame: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct ErrorRow {
    at: UnixNanos,
    name: Option<String>,
    exception: Exception,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl ErrorRow {
    pub(super) fn from_log(log: &LogRecord, body: Option<&str>, at: Timestamp) -> Option<Self> {
        let thrown = Exception::read(&log.attributes, &[]);
        (thrown.is_some() || log.severity_number >= SeverityNumber::Error.into()).then(|| {
            let exception = thrown.unwrap_or_default();
            Self { at: at.into(), name: nonempty(&log.event_name), exception: Exception { message: exception.message.or_else(|| body.and_then(nonempty)), ..exception } }
        })
    }

    pub(super) fn from_span(span: &Span, ended: Timestamp) -> Vec<Self> {
        let failure = |at: Timestamp, exception| Self { at: at.into(), name: nonempty(&span.name), exception };
        let exceptions = span.events.iter().filter(|event| event.name == "exception");
        let mut failures = exceptions.filter_map(|event| Some(failure(timestamp(event.time_unix_nano).unwrap_or(ended), Exception::read(&event.attributes, &span.attributes)?))).collect::<Vec<_>>();
        if failures.is_empty() && is_failed(span) {
            let message = span.status.as_ref().and_then(|status| nonempty(&status.message));
            failures.push(failure(ended, Exception { message, ..Exception::default() }));
        }
        failures
    }
}

impl Exception {
    fn read(attributes: &[KeyValue], context: &[KeyValue]) -> Option<Self> {
        let read = |key| text(attributes, key).map(str::to_owned);
        let code = |key| read(key).or_else(|| text(context, key).map(str::to_owned));
        let (kind, function, file, message) = (read(EXCEPTION_TYPE), code(CODE_FUNCTION_NAME), code(CODE_FILE_PATH), read(EXCEPTION_MESSAGE));
        let stacktrace = text(attributes, EXCEPTION_STACKTRACE).filter(|_| function.is_none() && file.is_none());
        let frame = stacktrace.and_then(first_frame).map(str::to_owned);
        (kind.is_some() || message.is_some()).then_some(Self { kind, function, file, frame, message })
    }
}

fn nonempty(name: &str) -> Option<String> { (!name.is_empty()).then(|| name.to_owned()) }

fn first_frame(stacktrace: &str) -> Option<&str> {
    let mut lines = stacktrace.lines().map(str::trim);
    lines.clone().find(|line| line.starts_with("at ")).or_else(|| lines.rfind(|line| line.starts_with("File ")))
}

pub(super) fn is_failed(span: &Span) -> bool {
    span.status.as_ref().is_some_and(|status| status.code() == StatusCode::Error) || matches!(attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE), Some(Value::IntValue(500..=599)))
}

// --- [QUERIES]

impl TelemetryStore {
    pub async fn errors(&self, query: &Query, now: Timestamp) -> Result<Page<ErrorGroup>, StoreError> {
        self.page(
            query,
            now,
            &["trace", "severity", "contains"],
            "selected AS (
                 SELECT error.id, error.at, error.name, error.message, error.exception, thrown.kind, thrown.function, thrown.file, thrown.frame,
                        ifnull(thrown.first, error.at) AS first, thrown.deployment AS first_deployment, record.batch, severity, trace, attributes AS resource, namespace, service, environment
                 FROM telemetry_error AS error JOIN record ON record.id = error.record LEFT JOIN telemetry_exception AS thrown ON thrown.id = error.exception
                 WHERE at BETWEEN ?1 ->> 'since' AND ?1 ->> 'until'
             ), ranked AS (
                 SELECT *, row_number() OVER (whole ORDER BY at DESC, trace DESC, id DESC) AS rank,
                        count(*) FILTER (WHERE severity IS NULL) OVER whole AS span_events, count(severity) OVER whole AS log_records
                 FROM selected WINDOW whole AS (PARTITION BY ifnull(exception, -id))
             )
             SELECT *, at AS last, nullif(lower(hex(trace)), '') AS latest_trace, count(*) OVER () AS total
             FROM ranked WHERE rank = 1 ORDER BY at DESC, id DESC",
        )
        .await
    }
}
