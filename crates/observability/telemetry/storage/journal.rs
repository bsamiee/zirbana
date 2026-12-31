use core::{pin::pin, time::Duration};
use std::collections::BTreeMap;

use futures::{Stream, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_semantic_conventions::attribute::LOG_IOSTREAM;
use sqlx::types::Json;
use tokio::time::sleep;

use super::records::body;
use super::{Receipt, StoreError, TelemetryStore, encoding};
use crate::Protocol;
use crate::signals::{Batch, ServiceIdentity, append, resource_logs, text, with_severity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct JournalEntry {
    pub position: Option<String>,
    pub records: Vec<(ServiceIdentity, LogRecord)>,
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

    pub async fn follow_journal<E: From<StoreError>>(
        &self,
        journal: &str,
        entries: impl Stream<Item = Result<JournalEntry, E>>,
        destinations: &[&str],
        oversized: impl Fn(Timestamp, &StoreError) -> (ServiceIdentity, LogRecord),
    ) -> Result<(), E> {
        let mut entries = pin!(entries.peekable());
        while entries.as_mut().peek().await.is_some() {
            let written_together = sleep(Duration::from_millis(100));
            let read = entries.as_mut().take(1024).take_until(written_together).collect::<Vec<_>>().await;
            let (read, failures): (Vec<_>, Vec<_>) = read.into_iter().partition_result();
            let received = Timestamp::now();
            self.record_journal(journal, &read, received, destinations, |error| oversized(received, error)).await?;
            failures.into_iter().next().map_or(Ok(()), Err)?;
        }
        Ok(())
    }

    pub async fn record_journal(
        &self,
        journal: &str,
        entries: &[JournalEntry],
        received: Timestamp,
        destinations: &[&str],
        oversized: impl Fn(&StoreError) -> (ServiceIdentity, LogRecord),
    ) -> Result<(), StoreError> {
        let saved = self.position(journal).await?;
        let behind = entries.iter().rposition(|entry| entry.position.is_some() && entry.position == saved).map_or(entries, |last| entries.split_at(last + 1).1);
        let whole = whole_records(behind);
        let mut parts = vec![whole.as_slice()];
        while let Some(part) = parts.pop() {
            let receipt = Receipt { received, origin: received, checkpoint: part.iter().rev().find_map(|entry| entry.position.as_deref()).map(|position| (journal, position)), .. };
            let store = async |records: Batch| {
                let message = records.encode(Protocol::HttpProtobuf).map_err(encoding)?.into();
                self.record_encoded(&records, message, received, receipt, destinations).await.map(drop)
            };
            match (store(batch(part.iter().flat_map(|entry| &entry.records))).await, part) {
                (Err(StoreError::Oversized { .. }), [_, _, ..]) => {
                    let (earlier, later) = part.split_at(part.len() / 2);
                    parts.extend([later, earlier]);
                }
                (Err(error @ StoreError::Oversized { .. }), [_] | []) => match store(batch([&oversized(&error)])).await {
                    Err(StoreError::Oversized { .. }) => store(batch([])).await?,
                    replaced => replaced?,
                },
                (stored, _) => stored?,
            }
        }
        Ok(())
    }
}

fn whole_records(entries: &[JournalEntry]) -> Vec<JournalEntry> {
    let mut heads = BTreeMap::<_, usize>::new();
    entries.iter().fold(Vec::with_capacity(entries.len()), |mut whole: Vec<JournalEntry>, JournalEntry { position, records }| {
        let index = whole.len();
        let apart = records.iter().filter(|(origin, record)| {
            let Some(stream) = text(&record.attributes, LOG_IOSTREAM) else { return true };
            let head = heads.get(&(origin, stream)).and_then(|head| whole.get_mut(*head)?.records.iter_mut().rfind(|(owner, _)| owner == origin));
            let is_apart = head.is_none_or(|(_, head)| !append(head, record)) && body(record).is_none_or(|line| !line.trim().is_empty());
            if is_apart {
                heads.insert((origin, stream), index);
            }
            is_apart
        });
        let records = apart.cloned().map(|(origin, record)| (origin, with_severity(record))).collect();
        whole.push(JournalEntry { position: position.clone(), records });
        whole
    })
}

fn batch<'entry>(records: impl IntoIterator<Item = &'entry (ServiceIdentity, LogRecord)>) -> Batch {
    let mut origins = BTreeMap::<_, Vec<_>>::new();
    records.into_iter().for_each(|(origin, record)| origins.entry(origin).or_default().push(record.clone()));
    origins.into_iter().map(|(origin, logs)| resource_logs(origin.attributes(), logs)).collect()
}
