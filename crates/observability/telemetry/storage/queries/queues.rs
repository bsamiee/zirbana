use core::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx::{FromRow, Row};
use sqlx_sqlite::SqliteRow;

use super::{Line, Page, Query};
use crate::Signal;
use crate::storage::database::UnixNanos;
use crate::storage::{StoreError, TelemetryStore};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueFilter {
    pub signal: Option<Signal>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct QueueStatus {
    pub destination: String,
    pub signal: Signal,
    pub pending: u64,
    pub history: u64,
    pub bytes: u64,
    pub dropped: u64,
    pub refused: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub attempted: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub available: Option<Timestamp>,
    pub failure: Option<String>,
}

impl fmt::Display for QueueStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        Line::new(out)
            .with([format!("{} {}", self.destination, self.signal)])
            .with([format!("{} pending ({} bytes, {} of them history), {} dropped, {} refused", self.pending, self.bytes, self.history, self.dropped, self.refused)])
            .field("oldest", self.oldest)
            .field("attempted", self.attempted)
            .field("available", self.available)
            .with(&self.failure)
            .end()
    }
}

impl FromRow<'_, SqliteRow> for QueueStatus {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let time = |name: &str| row.try_get::<Option<UnixNanos>, _>(name).map(|at| at.map(Timestamp::from));
        Ok(Self {
            destination: row.try_get("destination")?,
            signal: row.try_get::<Text<Signal>, _>("signal")?.0,
            pending: row.try_get("pending")?,
            history: row.try_get("history")?,
            bytes: row.try_get("bytes")?,
            dropped: row.try_get("dropped")?,
            refused: row.try_get("refused")?,
            oldest: time("oldest")?,
            attempted: time("attempted")?,
            available: time("available")?,
            failure: row.try_get("failure")?,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl QueueFilter {
    pub(super) async fn page(query: &Query<Self>, store: &TelemetryStore, now: Timestamp) -> Result<Page<QueueStatus>, StoreError> {
        query.route.is_none().ok_or_else(|| StoreError::Query("a batch that waits for its export has no route".to_owned()))?;
        let (mut snapshot, selection) = store.select(query, now, query.after.or(Some(0))).await?;
        selection.page_of_rows(&sqlx::query(include_str!("queues.sql")).bind(Json(&selection)).fetch_all(&mut *snapshot).await?)
    }
}
