use core::{pin::pin, time::Duration};
use std::collections::BTreeMap;

use futures::{Stream, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::common::v1::any_value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_semantic_conventions::attribute::LOG_IOSTREAM;
use sqlx::types::Json;
use uuid::Uuid;

use super::records::body;
use super::stack_traces::goes_on;
use super::{StoreError, TelemetryStore};
use crate::signals::{Batch, OutputStream, ServiceIdentity, Severity, log_record, resource_logs, text};
use crate::{Payload, Provenance};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct JournalEntry {
    pub position: Option<String>,
    pub record: Option<(ServiceIdentity, LogRecord)>,
}

impl JournalEntry {
    fn reduced(self, received: Timestamp, error: &StoreError) -> Self {
        let record = self.record.and_then(|(origin, record)| {
            let LogRecord { time_unix_nano, observed_time_unix_nano, trace_id, span_id, event_name, .. } = &record;
            let (trace_id, span_id) = (trace_id.clone(), span_id.clone());
            let notice = LogRecord {
                time_unix_nano: *time_unix_nano,
                observed_time_unix_nano: *observed_time_unix_nano,
                trace_id,
                span_id,
                ..log_record(received, SeverityNumber::Error, event_name, error.to_string(), [])
            };
            (notice != record).then_some((origin, notice))
        });
        Self { record, ..self }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn position(&self, journal: &str) -> Result<Option<String>, StoreError> {
        Ok(sqlx::query_scalar("SELECT position FROM telemetry_checkpoint WHERE source = ?").bind(journal).fetch_optional(&self.database.reader().await?).await?)
    }

    pub async fn forget_journals(&self, journals: &[String]) -> Result<(), StoreError> {
        let forget = sqlx::query("DELETE FROM telemetry_checkpoint WHERE source IN (SELECT value FROM json_each(?))");
        forget.bind(Json(journals)).execute(self.database.writer().await?).await?;
        Ok(())
    }

    pub async fn follow_journal<E: From<StoreError>>(&self, journal: &str, entries: impl Stream<Item = Result<JournalEntry, E>>, destinations: &[&str]) -> Result<(), E> {
        let mut written_together = pin!(tokio_stream::StreamExt::chunks_timeout(entries, 1024, Duration::from_millis(100)));
        while let Some(read) = written_together.next().await {
            let (read, failures): (Vec<_>, Vec<_>) = read.into_iter().partition_result();
            self.record_journal(journal, &read, Timestamp::now(), destinations).await?;
            failures.into_iter().next().map_or(Ok(()), Err)?;
        }
        Ok(())
    }

    pub async fn record_journal(&self, journal: &str, entries: &[JournalEntry], received: Timestamp, destinations: &[&str]) -> Result<(), StoreError> {
        let saved = self.position(journal).await?;
        let behind = entries.iter().rposition(|entry| entry.position.is_some() && entry.position == saved).map_or(entries, |last| entries.split_at(last + 1).1);
        let mut parts = vec![whole_records(behind)];
        while let Some(mut part) = parts.pop() {
            let checkpoint = part.iter().rev().find_map(|entry| entry.position.as_deref()).map(|position| (journal, position));
            let batch = batch(part.iter().filter_map(|entry| entry.record.as_ref()));
            let provenance = Some(Provenance { id: Uuid::now_v7(), recorded: received, received: Some(received) });
            let stored = self.write(&batch, Payload { provenance, ..Payload::from(&batch) }, received, checkpoint, destinations).await;
            match stored {
                Err(StoreError::Oversized { .. }) if part.len() > 1 => {
                    let later = part.split_off(part.len() / 2);
                    parts.extend([later, part]);
                }
                Err(error @ StoreError::Oversized { .. }) => parts.push(part.into_iter().map(|entry| entry.reduced(received, &error)).collect()),
                Err(error) => return Err(error),
                Ok(_) => (),
            }
        }
        Ok(())
    }
}

fn whole_records(entries: &[JournalEntry]) -> Vec<JournalEntry> {
    let mut heads = BTreeMap::<_, usize>::new();
    entries.iter().fold(Vec::with_capacity(entries.len()), |mut whole: Vec<JournalEntry>, JournalEntry { position, record }| {
        let apart = record.as_ref().filter(|(origin, record)| {
            let Some(stream) = text(&record.attributes, LOG_IOSTREAM) else { return true };
            let head = heads.get(&(origin, stream)).and_then(|head| whole.get_mut(*head)?.record.as_mut());
            let is_apart = head.is_none_or(|(_, head)| !append(head, record)) && body(record).is_none_or(|line| !line.trim().is_empty());
            if is_apart {
                heads.insert((origin, stream), whole.len());
            }
            is_apart
        });
        let record = apart.cloned().map(|(origin, record)| (origin, with_severity(record)));
        whole.push(JournalEntry { position: position.clone(), record });
        whole
    })
}

fn batch<'entry>(records: impl IntoIterator<Item = &'entry (ServiceIdentity, LogRecord)>) -> Batch {
    let mut origins = BTreeMap::<_, Vec<_>>::new();
    records.into_iter().for_each(|(origin, record)| origins.entry(origin).or_default().push(record.clone()));
    origins.into_iter().map(|(origin, logs)| resource_logs(origin.attributes(), logs)).collect()
}

fn with_severity(record: LogRecord) -> LogRecord {
    let stream = text(&record.attributes, LOG_IOSTREAM).and_then(|name| name.parse::<OutputStream>().ok());
    match (record.severity_number(), stream) {
        (SeverityNumber::Unspecified, Some(stream)) => LogRecord { severity_number: Severity::from(stream) as i32, ..record },
        _ => record,
    }
}

fn append(record: &mut LogRecord, next: &LogRecord) -> bool {
    let body = record.body.as_mut().and_then(|body| body.value.as_mut());
    let (Some(any_value::Value::StringValue(text)), Some(any_value::Value::StringValue(line))) = (body, next.body.as_ref().and_then(|body| body.value.as_ref())) else { return false };
    let is_joined = goes_on(record.severity_number, text, line);
    if is_joined && !line.trim().is_empty() {
        text.push('\n');
        text.push_str(line);
    }
    is_joined
}
