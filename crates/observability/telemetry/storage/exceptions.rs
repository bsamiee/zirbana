use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::TryStreamExt;
use jiff::Timestamp;
use opentelemetry::trace::SpanId;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE, HTTP_RESPONSE_STATUS_CODE};
use serde::Serialize;
use sqlx::QueryBuilder;
use sqlx::types::{Json, Text};

use super::records::trace_id;
use super::{Page, Query, ServiceIdentity, StoreError, TelemetryStore, from_nanoseconds, nanoseconds};
use crate::signals::{Batch, Encoding, Signal, attribute, record_time, text, timestamp};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ExceptionGroup {
    #[serde(flatten)]
    pub service: ServiceIdentity,
    #[serde(flatten)]
    pub origin: ExceptionOrigin,
    pub first: Timestamp,
    pub last: Timestamp,
    pub span_events: u64,
    pub log_records: u64,
    pub latest_trace: Option<String>,
    pub message: Option<String>,
    pub first_deployment: Option<String>,
}

#[derive(Debug, Default, Serialize, sqlx::FromRow)]
pub struct ExceptionOrigin {
    pub kind: Option<String>,
    pub function: Option<String>,
    pub file: Option<String>,
    pub frame: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum ErrorEvent {
    Exception(Box<ExceptionGroup>),
    FailedSpan { at: Timestamp, latest_trace: Option<String>, resource: Vec<KeyValue>, span: Box<Span> },
    ErrorLog { at: Timestamp, latest_trace: Option<String>, resource: Vec<KeyValue>, log: Box<LogRecord> },
}

#[derive(Debug, Serialize)]
pub(crate) struct ErrorRecord {
    record: u64,
    event: Option<i64>,
    trace: Option<String>,
    span: Option<String>,
    at: i64,
    #[serde(flatten)]
    origin: ExceptionOrigin,
    message: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ErrorRow {
    batch: i64,
    record: u32,
    event: Option<i64>,
    trace: Option<String>,
    at: i64,
    #[sqlx(flatten)]
    origin: ExceptionOrigin,
    message: Option<String>,
    #[sqlx(flatten)]
    service: ServiceIdentity,
    first: i64,
    first_deployment: Option<String>,
    span_events: u64,
    occurrences: u64,
    total: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl ErrorRecord {
    pub(super) fn from_log(log: &LogRecord, record: u64, received: Timestamp) -> Option<Self> {
        let origin = ExceptionOrigin::read(&log.attributes, &[]);
        (origin.kind.is_some() || log.severity_number >= SeverityNumber::Error.into()).then(|| Self {
            record,
            event: None,
            trace: trace_id(&log.trace_id).map(|trace| trace.to_string()),
            span: None,
            at: nanoseconds(record_time(log, received)),
            origin,
            message: text(&log.attributes, EXCEPTION_MESSAGE).map(str::to_owned),
        })
    }

    pub(super) fn from_span(span: &Span, record: u64, received: Timestamp) -> Vec<Self> {
        let ended = timestamp(span.end_time_unix_nano).or_else(|| timestamp(span.start_time_unix_nano)).unwrap_or(received);
        let failure = |event, at, origin, message: Option<&str>| Self {
            record,
            event: Some(event),
            trace: trace_id(&span.trace_id).map(|trace| trace.to_string()),
            span: span_id(&span.span_id).map(|span| span.to_string()),
            at: nanoseconds(at),
            origin,
            message: message.map(str::to_owned),
        };
        let exceptions = (0..).zip(&span.events).filter(|(_, event)| event.name == "exception").filter_map(|(position, event)| {
            let origin = Some(ExceptionOrigin::read(&event.attributes, &span.attributes)).filter(|origin| origin.kind.is_some())?;
            Some(failure(position, timestamp(event.time_unix_nano).unwrap_or(ended), origin, text(&event.attributes, EXCEPTION_MESSAGE)))
        });
        let exceptions = exceptions.collect::<Vec<_>>();
        if exceptions.is_empty() && is_failed(span) { vec![failure(-1, ended, ExceptionOrigin::default(), None)] } else { exceptions }
    }
}

impl ExceptionOrigin {
    fn read(attributes: &[KeyValue], context: &[KeyValue]) -> Self {
        let code = |key| text(attributes, key).or_else(|| text(context, key)).map(str::to_owned);
        let (function, file) = (code(CODE_FUNCTION_NAME), code(CODE_FILE_PATH));
        let frame = (function.is_none() && file.is_none()).then(|| first_frame(text(attributes, EXCEPTION_STACKTRACE)?)).flatten().map(str::to_owned);
        Self { kind: text(attributes, EXCEPTION_TYPE).map(str::to_owned), function, file, frame }
    }
}

fn first_frame(stacktrace: &str) -> Option<&str> {
    let mut lines = stacktrace.lines().map(str::trim);
    lines.clone().find(|line| line.starts_with("at ")).or_else(|| lines.rfind(|line| line.starts_with("File ")))
}

pub(super) fn is_failed(span: &Span) -> bool {
    span.status.as_ref().is_some_and(|status| status.code() == StatusCode::Error) || matches!(attribute(&span.attributes, HTTP_RESPONSE_STATUS_CODE), Some(Value::IntValue(500..=599)))
}

pub(super) fn span_id(bytes: &[u8]) -> Option<SpanId> { Some(SpanId::from_bytes(bytes.try_into().ok()?)).filter(|span| *span != SpanId::INVALID) }

// --- [QUERIES]

impl TelemetryStore {
    pub async fn errors(&self, query: &Query, now: Timestamp) -> Result<Page<ErrorEvent>, StoreError> {
        let selection = query.window(now)?;
        let Some(readers) = &self.readers else { return Ok(selection.page(Vec::new())) };
        let mut snapshot = readers.begin().await?;
        let mut select = QueryBuilder::new(
            "WITH selected AS (
                 SELECT record.rowid AS id, record.*, resource.namespace, resource.service, resource.environment, resource.deployment,
                        row_number() OVER (PARTITION BY record.trace, record.span, record.event, iif(record.trace IS NULL OR record.span IS NULL, record.rowid, NULL)
                                           ORDER BY record.batch DESC, record.rowid) AS occurrence
                 FROM telemetry_error AS record ",
        );
        selection.push_records(&mut select, "at");
        let rows = select
            .push(
                "), ranked AS (
                 SELECT *, row_number() OVER (whole ORDER BY at DESC, trace DESC, id DESC) AS rank, min(at) OVER whole AS first,
                        first_value(deployment) OVER (whole ORDER BY at, deployment IS NULL) AS first_deployment, count(event) OVER whole AS span_events, count(*) OVER whole AS occurrences
                 FROM selected WHERE occurrence = 1 WINDOW whole AS (PARTITION BY iif(kind IS NULL, id, NULL), namespace, service, environment, kind, function, file, frame)
             )
             SELECT *, count(*) OVER () AS total FROM ranked WHERE rank = 1 ORDER BY at DESC, id DESC LIMIT ",
            )
            .push_bind(selection.limit.get())
            .build_query_as::<ErrorRow>()
            .fetch_all(&mut *snapshot)
            .await?;
        let total = rows.first().map_or(0, |row| row.total);
        let holders = rows.iter().filter(|row| row.origin.kind.is_none()).map(|row| row.batch).collect::<Vec<_>>();
        let batches = sqlx::query_as::<_, (i64, Text<Signal>, Vec<u8>)>("SELECT sequence, signal, payload FROM telemetry_batch WHERE sequence IN (SELECT value FROM json_each(?))")
            .bind(Json(holders))
            .fetch(&mut *snapshot)
            .and_then(async |(sequence, Text(signal), payload)| Ok((sequence, Batch::decode(signal, Encoding::Protobuf, &payload).map_err(sqlx::Error::Decode)?)))
            .try_collect::<BTreeMap<_, _>>()
            .await?;
        let records = rows.into_iter().filter_map(|row| row.event(&batches).transpose()).collect::<Result<Vec<_>, _>>()?;
        Ok(Page { omitted: NonZero::new(total - records.len() as u64), ..selection.page(records) })
    }
}

impl ErrorRow {
    fn event(self, batches: &BTreeMap<i64, Batch>) -> sqlx::Result<Option<ErrorEvent>> {
        let Self { batch, record, event, trace, at, origin, message, service, first, first_deployment, span_events, occurrences, .. } = self;
        let time = |nanos| from_nanoseconds(nanos).map_err(sqlx::Error::Decode);
        let (at, position) = (time(at)?, record as usize);
        Ok(match (&origin.kind, event) {
            (Some(_), _) => Some(ErrorEvent::Exception(Box::new(ExceptionGroup {
                service,
                origin,
                first: time(first)?,
                last: at,
                span_events,
                log_records: occurrences - span_events,
                latest_trace: trace,
                message,
                first_deployment,
            }))),
            (None, Some(_)) => batches.get(&batch).and_then(|held| held.spans().nth(position)).map(|(resource, span)| ErrorEvent::FailedSpan {
                at,
                latest_trace: trace,
                resource: resource.to_vec(),
                span: Box::new(span.clone()),
            }),
            (None, None) => batches.get(&batch).and_then(|held| held.log_records().nth(position)).map(|(resource, log)| ErrorEvent::ErrorLog {
                at,
                latest_trace: trace,
                resource: resource.to_vec(),
                log: Box::new(log.clone()),
            }),
        })
    }
}

// --- [PRESENTATION]

impl fmt::Display for ErrorEvent {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exception(group) => write!(out, "{} · {} · {} span events and {} log records", group.last, group.origin.kind.as_deref().unwrap_or_default(), group.span_events, group.log_records),
            Self::FailedSpan { at, span, .. } => write!(out, "{at} · failed span {}", span.name),
            Self::ErrorLog { at, log, .. } => {
                let severity = Some(log.severity_text.as_str()).filter(|name| !name.is_empty()).unwrap_or_else(|| log.severity_number().as_str_name());
                let body = log.body.as_ref().and_then(|body| match body.value.as_ref()? {
                    Value::StringValue(body) => Some(body.as_str()),
                    _ => None,
                });
                let detail = [Some(log.event_name.as_str()), body].into_iter().flatten().find(|detail| !detail.is_empty()).unwrap_or("log");
                write!(out, "{at} · {severity} {detail}")
            }
        }
    }
}
