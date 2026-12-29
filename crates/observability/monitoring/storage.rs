use core::{ops::Range, time::Duration};
use std::{collections::BTreeMap, path::Path};

use jiff::Timestamp;
use sqlx::types::{Json, Text};
use sqlx::{FromRow, Row};
use sqlx_sqlite::SqliteRow;
use zirbana_telemetry::storage::{Database, UnixNanos};

use crate::objectives::{ObjectiveReport, ServiceLevelObjective};
use crate::probes::{Check, CheckResult, FailureKind, ProbeIdentity};
use crate::timing::format_duration;

// --- [MODULES] -------------------------------------------------------------------------

mod delivery;
mod metrics;
mod occurrences;
mod receiver;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    database: Database,
}

impl MonitoringStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage/schema.sql")) } }

    pub async fn retain_checks(&self, age: Duration) -> Result<(), StoreError> { self.database.retain("checks", age).await }

    pub async fn retain_alerts(&self, age: Duration) -> Result<(), StoreError> { self.database.retain("alerts", age).await }

    pub async fn record_check(&self, Check { probe, started, elapsed, failure, certificate_expires, .. }: &Check<'_>) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        let record = sqlx::query(
            "
            INSERT OR IGNORE INTO monitoring_probe (subject) VALUES (?1);
            INSERT OR REPLACE INTO monitoring_check (probe, started, elapsed, failure, certificate_expires) SELECT id, ?2, ?3, ?4, ?5 FROM monitoring_probe WHERE subject = ?1;
            ",
        );
        record
            .bind(Json(BTreeMap::from(*probe)))
            .bind(UnixNanos::from(*started))
            .bind(i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
            .bind(failure.as_ref().map(|failure| Text(failure.kind)))
            .bind(certificate_expires.map(UnixNanos::from))
            .execute(&mut *transaction)
            .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn results(&self, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
        let results = sqlx::query_as(
            "
            SELECT started, elapsed, failure, certificate_expires FROM monitoring_check
            WHERE probe = (SELECT id FROM monitoring_probe WHERE subject = ?1) AND started >= ?2 AND started < ?3 ORDER BY started
            ",
        );
        let results = results.bind(Json(BTreeMap::from(probe))).bind(UnixNanos::from(range.start)).bind(UnixNanos::from(range.end));
        Ok(results.fetch_all(&self.database.reader().await?).await?)
    }

    pub async fn evaluate<'objective>(
        &self,
        probe: ProbeIdentity<'objective>,
        objective: &'objective ServiceLevelObjective,
        through: Timestamp,
        now: Timestamp,
    ) -> Result<ObjectiveReport<'objective>, StoreError> {
        (through <= now).ok_or_else(|| StoreError::Query(format!("objective end {through} is later than its evaluation at {now}")))?;
        let age = self.database.retention().await?.remove("checks").unwrap_or_default();
        (objective.window <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", format_duration(objective.window), format_duration(age))))?;
        Ok(objective.evaluate(probe, self.results(probe, objective.range(through)).await?, through))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl FromRow<'_, SqliteRow> for CheckResult {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        Ok(Self {
            started: row.try_get::<UnixNanos, _>("started")?.into(),
            elapsed: Duration::from_nanos(row.try_get("elapsed")?),
            failure: row.try_get::<Option<Text<FailureKind>>, _>("failure")?.map(|Text(kind)| kind),
            certificate_expires: optional_time(row, "certificate_expires")?,
        })
    }
}

fn optional_time(row: &SqliteRow, column: &str) -> sqlx::Result<Option<Timestamp>> { Ok(row.try_get::<Option<UnixNanos>, _>(column)?.map(Timestamp::from)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use delivery::{DeliveryFailure, DeliveryReport, DeliveryState, DeliveryStatus, Destination, Resend};
pub use metrics::{MetricRule, Reading};
pub use occurrences::{History, Occurrence, Silence};
pub use receiver::{DeliveryError, Notification, Receiver};
pub use zirbana_telemetry::storage::StoreError;
