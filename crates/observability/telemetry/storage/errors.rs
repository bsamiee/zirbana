use core::fmt;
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
use super::{Page, Query, RECORD, ServiceIdentity, StoreError, TelemetryStore};
use crate::signals::{Batch, attribute, text, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ErrorGroup {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub service: ServiceIdentity,
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub exception: Exception,
    #[sqlx(try_from = "UnixNanos")]
    pub first: Timestamp,
    #[sqlx(try_from = "UnixNanos")]
    pub last: Timestamp,
    pub span_events: u64,
    pub log_records: u64,
    pub latest_trace: Option<String>,
    pub first_deployment: Option<String>,
    #[sqlx(json)]
    pub resource: BTreeMap<String, serde_json::Value>,
    #[serde(flatten)]
    #[sqlx(skip)]
    pub evidence: Evidence,
}

#[derive(Debug, Default, Serialize, sqlx::FromRow)]
pub struct Exception {
    pub kind: Option<String>,
    pub function: Option<String>,
    pub file: Option<String>,
    pub frame: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum Evidence {
    #[default]
    Exception,
    FailedSpan {
        span: Box<Span>,
    },
    ErrorLog {
        log: Box<LogRecord>,
    },
}

#[derive(Debug, Serialize)]
pub(super) struct ErrorRow {
    event: Option<i64>,
    at: UnixNanos,
    #[serde(flatten)]
    exception: Exception,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl ErrorRow {
    pub(super) fn from_log(log: &LogRecord, at: Timestamp) -> Option<Self> {
        let exception = Exception::read(&log.attributes, &[]);
        (exception.kind.is_some() || log.severity_number >= SeverityNumber::Error.into()).then(|| Self { event: None, at: at.into(), exception })
    }

    pub(super) fn from_span(span: &Span, ended: Timestamp) -> Vec<Self> {
        let exceptions = (0..).zip(&span.events).filter(|(_, event)| event.name == "exception").filter_map(|(index, event)| {
            let exception = Some(Exception::read(&event.attributes, &span.attributes)).filter(|exception| exception.kind.is_some())?;
            Some(Self { event: Some(index), at: timestamp(event.time_unix_nano).unwrap_or(ended).into(), exception })
        });
        let exceptions = exceptions.collect::<Vec<_>>();
        if exceptions.is_empty() && is_failed(span) { vec![Self { event: Some(-1), at: ended.into(), exception: Exception::default() }] } else { exceptions }
    }
}

impl Exception {
    fn read(attributes: &[KeyValue], context: &[KeyValue]) -> Self {
        let read = |key| text(attributes, key).map(str::to_owned);
        let code = |key| read(key).or_else(|| text(context, key).map(str::to_owned));
        let (function, file) = (code(CODE_FUNCTION_NAME), code(CODE_FILE_PATH));
        let frame = (function.is_none() && file.is_none()).then(|| first_frame(text(attributes, EXCEPTION_STACKTRACE)?)).flatten().map(str::to_owned);
        Self { kind: read(EXCEPTION_TYPE), function, file, frame, message: read(EXCEPTION_MESSAGE) }
    }
}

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
        #[derive(sqlx::FromRow)]
        struct Latest {
            #[sqlx(flatten)]
            group: ErrorGroup,
            batch: i64,
            position: u32,
        }
        let page = self.page::<Latest>(
            query,
            now,
            "SELECT error.*, record.batch, position, trace, telemetry_resource.attributes AS resource, namespace, service, environment
             FROM telemetry_error AS error JOIN telemetry_latest AS record ON record.id = error.record",
            "at BETWEEN ?1 ->> 'since' AND ?1 ->> 'until'",
            &[&RECORD],
            "ranked AS (
                 SELECT *, row_number() OVER (whole ORDER BY at DESC, trace DESC, id DESC) AS rank, count(event) OVER whole AS span_events, count(*) OVER whole AS occurrences
                 FROM selected WINDOW whole AS (PARTITION BY ifnull(identity, id))
             )
             SELECT *, at AS last, trace AS latest_trace, occurrences - span_events AS log_records, count(*) OVER () AS total,
                    ifnull((SELECT min(at) FROM telemetry_error WHERE identity = ranked.identity), at) AS first,
                    (SELECT deployment FROM telemetry_error AS error JOIN telemetry_record AS record ON record.id = error.record JOIN telemetry_resource AS resource ON resource.id = record.resource
                     WHERE identity = ranked.identity ORDER BY at, deployment IS NULL LIMIT 1) AS first_deployment
             FROM ranked WHERE rank = 1 ORDER BY at DESC, id DESC",
        );
        let Page { since, until, before, omitted, records } = page.await?;
        let batches = self.payloads(records.iter().filter(|latest| latest.group.exception.kind.is_none()).map(|latest| latest.batch)).await?;
        let records = records.into_iter().map(|Latest { group, batch, position }| {
            let evidence = batches.get(&batch).and_then(|held| match held {
                Batch::Logs(_) => held.log_records().nth(position as usize).map(|(_, log)| Evidence::ErrorLog { log: Box::new(log.clone()) }),
                Batch::Metrics(_) | Batch::Traces(_) => held.spans().nth(position as usize).map(|(_, span)| Evidence::FailedSpan { span: Box::new(span.clone()) }),
            });
            ErrorGroup { evidence: evidence.filter(|_| group.exception.kind.is_none()).unwrap_or_default(), ..group }
        });
        Ok(Page { since, until, before, omitted, records: records.collect() })
    }
}

// --- [PRESENTATION]

impl fmt::Display for ErrorGroup {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} · ", self.last)?;
        match &self.evidence {
            Evidence::Exception => write!(out, "{} · {} span events and {} log records", self.exception.kind.as_deref().unwrap_or_default(), self.span_events, self.log_records),
            Evidence::FailedSpan { span } => write!(out, "failed span {}", span.name),
            Evidence::ErrorLog { log } => {
                let severity = Some(log.severity_text.as_str()).filter(|name| !name.is_empty()).unwrap_or_else(|| log.severity_number().as_str_name());
                let body = log.body.as_ref().and_then(|body| match body.value.as_ref()? {
                    Value::StringValue(body) => Some(body.as_str()),
                    _ => None,
                });
                let detail = [Some(log.event_name.as_str()), body].into_iter().flatten().find(|detail| !detail.is_empty()).unwrap_or("log");
                write!(out, "{severity} {detail}")
            }
        }
    }
}
