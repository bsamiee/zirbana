use core::{ops::Range, time::Duration};
use std::{collections::BTreeMap, path::Path};

use futures::TryStreamExt;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use zirbana_telemetry::storage::{Database, UnixNanos};

use crate::alerts::{AlertIdentity, Severity};
use crate::objectives::{ObjectiveReport, ServiceLevelObjective};
use crate::probes::{Check, CheckResult, ProbeIdentity};
use crate::timing::format_duration;

// --- [MODULES] -------------------------------------------------------------------------

mod delivery;
pub mod lifecycle;
mod receiver;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    database: Database,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub delivery: String,
    pub occurrence: String,
    pub severity: Severity,
    pub alert: AlertIdentity,
    pub firing: bool,
    pub since: Timestamp,
    pub through: Timestamp,
    pub evidence: serde_json::Value,
}

impl MonitoringStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, concat!(include_str!("schema.sql"), include_str!("storage/delivery.sql"))) } }

    pub async fn retain(&self, age: Duration) -> Result<(), StoreError> { self.database.retain("checks", age).await }

    pub async fn retention(&self) -> Result<Duration, StoreError> { Ok(self.database.retention().await?.remove("checks").unwrap_or_default()) }

    pub async fn record_check(&self, Check { probe, started, elapsed, failure, certificate_expires, .. }: &Check<'_>) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        sqlx::query(
            "
            INSERT OR IGNORE INTO monitoring_probe (subject) VALUES (?1);
            INSERT OR REPLACE INTO monitoring_check (probe, started, elapsed, failure, certificate_expires) SELECT id, ?2, ?3, ?4, ?5 FROM monitoring_probe WHERE subject = ?1;
            DELETE FROM monitoring_check WHERE started < ?2 - (SELECT age FROM retention WHERE subject = 'checks') AND probe IN (SELECT id FROM monitoring_probe)
                AND NOT EXISTS (SELECT 1 FROM monitoring_occurrence JOIN monitoring_probe ON identity -> 'subject' = subject WHERE id = probe AND recovered IS NULL AND opened <= started);
            DELETE FROM monitoring_probe WHERE NOT EXISTS (SELECT 1 FROM monitoring_check WHERE probe = id);
            ",
        )
        .bind(Json(BTreeMap::from(*probe)))
        .bind(UnixNanos::from(*started))
        .bind(i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .bind(failure.as_ref().map(|failure| failure.kind.as_str()))
        .bind(certificate_expires.map(UnixNanos::from))
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn results(&self, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
        let rows = sqlx::query_as::<_, (UnixNanos, u64, Option<String>, Option<UnixNanos>)>(
            "
            SELECT started, elapsed, failure, certificate_expires FROM monitoring_check
            WHERE probe = (SELECT id FROM monitoring_probe WHERE subject = ?) AND started >= ? AND started < ? ORDER BY started
            ",
        );
        let readers = self.database.reader().await?;
        let rows = rows.bind(Json(BTreeMap::from(probe))).bind(UnixNanos::from(range.start)).bind(UnixNanos::from(range.end)).fetch(&readers);
        let results = rows.map_ok(|(started, elapsed, failure, expires)| CheckResult {
            started: started.into(),
            elapsed: Duration::from_nanos(elapsed),
            failure,
            certificate_expires: expires.map(Timestamp::from),
        });
        Ok(results.try_collect().await?)
    }

    pub async fn evaluate<'held>(&self, probe: ProbeIdentity<'held>, objective: &'held ServiceLevelObjective, through: Timestamp, now: Timestamp) -> Result<ObjectiveReport<'held>, StoreError> {
        (through <= now).ok_or_else(|| StoreError::Query(format!("objective end {through} is later than its evaluation at {now}")))?;
        let age = self.retention().await?;
        (objective.window <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", format_duration(objective.window), format_duration(age))))?;
        Ok(objective.evaluate(probe, self.results(probe, objective.range(through)).await?, through))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use delivery::{DeliveryAttempt, DeliveryFailure, DeliveryReport, DeliveryStatus, Destination, SlackRetry};
pub use receiver::{DeliveryError, Receiver};
pub use zirbana_telemetry::storage::StoreError;
