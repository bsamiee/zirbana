use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE, HTTP_RESPONSE_STATUS_CODE};
use serde::Serialize;

use super::database::UnixNanos;
use super::{Page, Query, ServiceIdentity, StoreError, TelemetryStore};
use crate::signals::{attribute, text, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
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
    pub first: Timestamp,
    #[sqlx(try_from = "UnixNanos")]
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

#[derive(Debug, Default, Serialize, sqlx::FromRow)]
pub struct Exception {
    pub kind: Option<String>,
    pub function: Option<String>,
    pub file: Option<String>,
    pub frame: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct ErrorRow {
    event: Option<i64>,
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
            Self { event: None, at: at.into(), name: stated(&log.event_name), exception: Exception { message: exception.message.or_else(|| body.and_then(stated)), ..exception } }
        })
    }

    pub(super) fn from_span(span: &Span, ended: Timestamp) -> Vec<Self> {
        let row = |event, at: Timestamp, exception| Self { event: Some(event), at: at.into(), name: stated(&span.name), exception };
        let thrown = (0..).zip(&span.events).filter(|(_, event)| event.name == "exception");
        let thrown = thrown.filter_map(|(index, event)| Some(row(index, timestamp(event.time_unix_nano).unwrap_or(ended), Exception::read(&event.attributes, &span.attributes)?)));
        let thrown = thrown.collect::<Vec<_>>();
        if thrown.is_empty() && is_failed(span) {
            let message = span.status.as_ref().and_then(|status| stated(&status.message));
            vec![row(-1, ended, Exception { message, ..Exception::default() })]
        } else {
            thrown
        }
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

fn stated(name: &str) -> Option<String> { (!name.is_empty()).then(|| name.to_owned()) }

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
                 SELECT error.id, error.event, error.at, error.name, error.message, error.exception, thrown.kind, thrown.function, thrown.file, thrown.frame,
                        ifnull(thrown.first, error.at) AS first, thrown.deployment AS first_deployment, record.batch, severity, trace, attributes AS resource, namespace, service, environment
                 FROM telemetry_error AS error JOIN record ON record.id = error.record LEFT JOIN telemetry_exception AS thrown ON thrown.id = error.exception
                 WHERE at BETWEEN ?1 ->> 'since' AND ?1 ->> 'until'
             ), ranked AS (
                 SELECT *, row_number() OVER (whole ORDER BY at DESC, trace DESC, id DESC) AS rank, count(event) OVER whole AS span_events, count(*) OVER whole AS occurrences
                 FROM selected WINDOW whole AS (PARTITION BY ifnull(exception, -id))
             )
             SELECT *, at AS last, nullif(lower(hex(trace)), '') AS latest_trace, occurrences - span_events AS log_records, count(*) OVER () AS total
             FROM ranked WHERE rank = 1 ORDER BY at DESC, id DESC",
        )
        .await
    }
}
