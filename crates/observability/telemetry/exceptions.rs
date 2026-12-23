use core::fmt;
use std::collections::BTreeMap;

use futures::TryStreamExt;
use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_semantic_conventions::attribute::{CODE_FILE_PATH, CODE_FUNCTION_NAME, EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE};
use serde::Serialize;
use sqlx::QueryBuilder;
use sqlx::types::{Json, Text};

use crate::logs::record_time;
use crate::resources::{ServiceIdentity, string_attribute};
use crate::signals::{Batch, Encoding, Signal, timestamp};
use crate::storage::{Page, Query, QueryKind, StoreError, TelemetryStore, from_nanoseconds, nanoseconds};
use crate::traces::{is_failed, span_id, trace_id};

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
    FailedSpan { at: Timestamp, resource: Vec<KeyValue>, span: Box<Span> },
    ErrorLog { at: Timestamp, resource: Vec<KeyValue>, log: Box<LogRecord> },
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
    pub(crate) fn from_log(log: &LogRecord, record: u64, received: Timestamp) -> Option<Self> {
        let origin = ExceptionOrigin::read(&log.attributes, &[]);
        (origin.kind.is_some() || log.severity_number >= SeverityNumber::Error.into()).then(|| Self {
            record,
            event: None,
            trace: trace_id(&log.trace_id).map(|trace| trace.to_string()),
            span: None,
            at: nanoseconds(record_time(log, received)),
            origin,
            message: read(&log.attributes, EXCEPTION_MESSAGE),
        })
    }

    pub(crate) fn from_span(span: &Span, record: u64, received: Timestamp) -> Vec<Self> {
        let ended = timestamp(span.end_time_unix_nano).or_else(|| timestamp(span.start_time_unix_nano)).unwrap_or(received);
        let failure = |event, at, origin, message| Self {
            record,
            event: Some(event),
            trace: trace_id(&span.trace_id).map(|trace| trace.to_string()),
            span: span_id(&span.span_id).map(|span| span.to_string()),
            at: nanoseconds(at),
            origin,
            message,
        };
        let exceptions = (0..).zip(&span.events).filter(|(_, event)| event.name == "exception").filter_map(|(position, event)| {
            let origin = Some(ExceptionOrigin::read(&event.attributes, &span.attributes)).filter(|origin| origin.kind.is_some())?;
            Some(failure(position, timestamp(event.time_unix_nano).unwrap_or(ended), origin, read(&event.attributes, EXCEPTION_MESSAGE)))
        });
        let exceptions = exceptions.collect::<Vec<_>>();
        if exceptions.is_empty() && is_failed(span) { vec![failure(-1, ended, ExceptionOrigin::default(), None)] } else { exceptions }
    }
}

impl ExceptionOrigin {
    fn read(attributes: &[KeyValue], context: &[KeyValue]) -> Self {
        let code = |key| read(attributes, key).or_else(|| read(context, key));
        let (function, file) = (code(CODE_FUNCTION_NAME), code(CODE_FILE_PATH));
        let frame = (function.is_none() && file.is_none()).then(|| first_frame(string_attribute(attributes, EXCEPTION_STACKTRACE)?)).flatten().map(str::to_owned);
        Self { kind: read(attributes, EXCEPTION_TYPE), function, file, frame }
    }
}

fn read(attributes: &[KeyValue], key: &str) -> Option<String> { string_attribute(attributes, key).filter(|value| !value.is_empty()).map(str::to_owned) }

fn first_frame(stacktrace: &str) -> Option<&str> {
    let mut lines = stacktrace.lines().map(str::trim);
    lines.clone().find(|line| line.starts_with("at ")).or_else(|| lines.rfind(|line| line.starts_with("File ")))
}

// --- [QUERIES]

impl TelemetryStore {
    pub async fn errors(&self, query: &Query, now: Timestamp) -> Result<Page<ErrorEvent>, StoreError> {
        let selection = query.window(QueryKind::Errors, now)?;
        let Some(readers) = self.readers() else { return Ok(selection.page(Vec::new())) };
        let mut snapshot = readers.begin().await?;
        let mut select = QueryBuilder::new(
            "WITH selected AS (
                 SELECT record.rowid AS id, record.*, resource.namespace, resource.service, resource.environment, resource.deployment FROM telemetry_error AS record ",
        );
        selection.push_records(&mut select, "at");
        let rows = select
            .push(
                "), ranked AS (
                 SELECT *, row_number() OVER (whole ORDER BY at DESC, trace DESC, id DESC) AS rank, min(at) OVER whole AS first,
                        first_value(deployment) OVER (whole ORDER BY at, deployment IS NULL) AS first_deployment, count(event) OVER whole AS span_events, count(*) OVER whole AS occurrences
                 FROM selected WINDOW whole AS (PARTITION BY iif(kind IS NULL, id, NULL), namespace, service, environment, kind, function, file, frame)
             )
             SELECT *, count(*) OVER () AS total FROM ranked WHERE rank = 1 ORDER BY at DESC, id DESC LIMIT ",
            )
            .push_bind(selection.limit.get())
            .build_query_as::<ErrorRow>()
            .fetch_all(&mut *snapshot)
            .await?;
        let total = rows.first().map_or(0, |row| row.total);
        let (exceptions, others): (Vec<_>, Vec<_>) = rows.into_iter().enumerate().partition(|(_, row)| row.origin.kind.is_some());
        let holders = others.iter().map(|(_, row)| row.batch).collect::<Vec<_>>();
        let mut events = exceptions.into_iter().map(|(position, row)| Ok((position, row.exception()?))).collect::<Result<BTreeMap<_, _>, sqlx::Error>>()?;
        let mut batches = sqlx::query_as::<_, (i64, Text<Signal>, Vec<u8>)>("SELECT sequence, signal, payload FROM telemetry_batch WHERE sequence IN (SELECT value FROM json_each(?))")
            .bind(Json(holders))
            .fetch(&mut *snapshot);
        while let Some((sequence, Text(signal), payload)) = batches.try_next().await? {
            let batch = Batch::decode(signal, Encoding::Protobuf, &payload).map_err(|source| sqlx::Error::Decode(Box::new(source)))?;
            let held = others.iter().filter(|(_, row)| row.batch == sequence);
            events.extend(held.filter_map(|(position, row)| Some((*position, row.record_of(&batch)?))));
        }
        let records = events.into_values().collect::<Vec<_>>();
        Ok(Page { omitted: usize::try_from(total).unwrap_or(usize::MAX) - records.len(), ..selection.page(records) })
    }
}

impl ErrorRow {
    fn exception(self) -> Result<ErrorEvent, sqlx::Error> {
        let Self { trace, at, origin, message, service, first, first_deployment, span_events, occurrences, .. } = self;
        let time = |nanos| from_nanoseconds(nanos).map_err(sqlx::Error::Decode);
        let (first, last, log_records) = (time(first)?, time(at)?, occurrences - span_events);
        Ok(ErrorEvent::Exception(Box::new(ExceptionGroup { service, origin, first, last, span_events, log_records, latest_trace: trace, message, first_deployment })))
    }

    fn record_of(&self, batch: &Batch) -> Option<ErrorEvent> {
        let at = from_nanoseconds(self.at).ok()?;
        let position = self.record as usize;
        match self.event {
            Some(_) => batch.spans().nth(position).map(|(resource, span)| ErrorEvent::FailedSpan { at, resource: resource.to_vec(), span: Box::new(span.clone()) }),
            None => batch.logs().nth(position).map(|(resource, log)| ErrorEvent::ErrorLog { at, resource: resource.to_vec(), log: Box::new(log.clone()) }),
        }
    }
}

// --- [PRESENTATION]

impl fmt::Display for ErrorEvent {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exception(group) => write!(out, "{} · {} · {} span events and {} log records", group.last, group.origin.kind.as_deref().unwrap_or_default(), group.span_events, group.log_records),
            Self::FailedSpan { at, span, .. } => write!(out, "{at} · failed span {}", span.name),
            Self::ErrorLog { at, log, .. } => {
                let severity = Some(log.severity_text.as_str()).filter(|text| !text.is_empty()).unwrap_or_else(|| log.severity_number().as_str_name());
                let detail = Some(log.event_name.as_str())
                    .filter(|text| !text.is_empty())
                    .or_else(|| match log.body.as_ref()?.value.as_ref()? {
                        Value::StringValue(text) if !text.is_empty() => Some(text.as_str()),
                        _ => None,
                    })
                    .unwrap_or("log");
                write!(out, "{at} · {severity} {detail}")
            }
        }
    }
}
