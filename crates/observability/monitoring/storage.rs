use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use sqlx::Transaction;
use sqlx::types::Json;
use sqlx_sqlite::Sqlite;
use zirbana_telemetry::storage::Database;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    pub(crate) database: Database,
    pub(crate) peer_delay: Duration,
}

impl MonitoringStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage.sql")), peer_delay: Duration::ZERO } }

    #[must_use]
    pub fn with_peer_position(self, position: u32, timeout: Duration) -> Self { Self { peer_delay: timeout.saturating_mul(position), ..self } }

    pub async fn retention(&self) -> Result<BTreeMap<String, Duration>, StoreError> { self.database.retention().await }

    pub(crate) async fn begin(&self) -> Result<Transaction<'static, Sqlite>, StoreError> { Ok(self.database.writer().await?.begin_with("BEGIN IMMEDIATE").await?) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn contents<T>(rows: Vec<Json<T>>) -> Vec<T> { rows.into_iter().map(|Json(content)| content).collect() }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_telemetry::storage::StoreError;
