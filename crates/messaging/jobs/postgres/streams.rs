use core::num::NonZero;
use std::collections::BTreeMap;

use futures::stream;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::{PgExecutor, types::Json};
use tokio::sync::watch;
use tokio::time::sleep;
use uuid::Uuid;

use super::queue::Stream;
use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, retry_transient, with_connection};
use crate::errors::JobsError;
use crate::job::InitialPosition;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, derive_more::Display, derive_more::From, Deserialize, Serialize, sqlx::Type)]
#[serde(transparent)]
#[sqlx(transparent)]
pub struct Cursor(String);

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StreamRecord {
    pub cursor: Cursor,
    pub position: u64,
    pub id: Uuid,
    pub key: Option<String>,
    pub sent: Timestamp,
    pub headers: BTreeMap<String, String>,
    pub payload: Box<RawValue>,
}

impl StreamRecord {
    pub fn decode<'payload, T: Deserialize<'payload>>(&'payload self) -> Result<T, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(self.payload.as_ref()) }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamPage {
    Records(Vec<StreamRecord>),
    Gap { lost: Option<u64>, resume: Cursor },
}

impl StreamPage {
    #[must_use]
    pub fn next(&self, after: Cursor) -> Cursor {
        match self {
            Self::Records(records) => records.last().map_or(after, |record| record.cursor.clone()),
            Self::Gap { resume, .. } => resume.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Changes {
    heard: watch::Receiver<bool>,
    _listening: Postgres,
}

impl Changes {
    pub async fn changed(&mut self) {
        let is_heard = *self.heard.borrow();
        tokio::select! {
            _ = self.heard.changed() => {}
            () = sleep(RESPONSE_LIMIT), if !is_heard => {}
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<M> Stream<'_, M> {
    pub async fn cursor(self, executor: impl PgExecutor<'_>, from: InitialPosition) -> Result<Cursor, JobsError> {
        let (from_start, position) = from.parameters();
        Ok(sqlx::query_scalar(self.schema.sql("SELECT jobs.stream_cursor($1, $2, $3)")).bind(self.name).bind(from_start).bind(position).fetch_one(executor).await?)
    }

    pub async fn records(self, executor: impl PgExecutor<'_>, after: &Cursor, limit: NonZero<u16>) -> Result<StreamPage, JobsError> {
        let reading = sqlx::query_scalar(self.schema.sql("SELECT jobs.records($1, $2, $3)")).bind(self.name).bind(after).bind(NonZero::<i32>::from(limit));
        let Json(page) = reading.fetch_one(executor).await?;
        Ok(page)
    }
}

impl Postgres {
    #[must_use]
    pub fn changes(&self, queue: &str) -> Changes { Changes { heard: self.subscribe(queue), _listening: self.clone() } }

    pub fn follow(&self, stream: String, after: Cursor, limit: NonZero<u16>) -> impl futures::Stream<Item = Result<StreamPage, JobsError>> + Send + use<> {
        let postgres = self.clone();
        let changes = self.changes(&stream);
        stream::try_unfold((postgres, stream, after, limit, changes), async |(postgres, stream, after, limit, mut changes)| {
            loop {
                let reading =
                    retry_transient(async || with_connection(postgres.pool(), REQUEST_LIMIT, async |connection| postgres.schema().stream(&stream).records(connection, &after, limit).await).await);
                match reading.await? {
                    StreamPage::Records(records) if records.is_empty() => changes.changed().await,
                    page => {
                        let next = page.next(after);
                        break Ok(Some((page, (postgres, stream, next, limit, changes))));
                    }
                }
            }
        })
    }
}
