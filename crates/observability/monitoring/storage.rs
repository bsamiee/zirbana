use core::ops::Range;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use futures::TryStreamExt;
use jiff::Timestamp;
use sqlx::types::Json;
use zirbana_telemetry::storage::{Database, UnixNanos};
pub use zirbana_telemetry::storage::{Queued, StoreError};

pub use self::notifications::{Affected, Definition, Deliveries, Notification, Webhook, WebhookError};
use crate::objectives::{ObjectiveReport, ServiceLevelObjective, shown};
use crate::probes::{Check, CheckResult, ProbeIdentity};

// --- [MODULES] -------------------------------------------------------------------------

mod notifications;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    database: Database,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage.sql")) } }

    pub async fn retain(&self, age: Duration) -> Result<(), StoreError> { self.database.retain("checks", age).await }

    pub async fn retention(&self) -> Result<Duration, StoreError> { Ok(self.database.retention().await?.remove("checks").unwrap_or_default()) }

    pub async fn record_check(&self, Check { probe, started, elapsed, answer, .. }: &Check<'_>) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        sqlx::query(
            "
            INSERT OR IGNORE INTO monitoring_probe (subject) VALUES (?1);
            INSERT OR REPLACE INTO monitoring_check (probe, started, elapsed, failure, certificate_expires) SELECT id, ?2, ?3, ?4, ?5 FROM monitoring_probe WHERE subject = ?1;
            DELETE FROM monitoring_check WHERE started < ?2 - (SELECT age FROM retention WHERE subject = 'checks') AND probe IN (SELECT id FROM monitoring_probe)
                AND NOT EXISTS (SELECT 1 FROM monitoring_alert JOIN monitoring_probe ON identity -> 'subject' = subject WHERE id = probe AND firing AND since <= started);
            DELETE FROM monitoring_probe WHERE NOT EXISTS (SELECT 1 FROM monitoring_check WHERE probe = id);
            ",
        )
        .bind(Json(BTreeMap::from(*probe)))
        .bind(UnixNanos::from(*started))
        .bind(i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .bind(answer.failure.as_ref().map(|failure| failure.kind.as_str()))
        .bind(answer.certificate_expires.map(UnixNanos::from))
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

    pub async fn evaluate<'probe>(&self, probe: ProbeIdentity<'probe>, objective: &ServiceLevelObjective, through: Timestamp, now: Timestamp) -> Result<ObjectiveReport<'probe>, StoreError> {
        (through <= now).ok_or_else(|| StoreError::Query(format!("objective end {through} is later than its evaluation at {now}")))?;
        let age = self.retention().await?;
        (objective.window() <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", shown(objective.window()), shown(age))))?;
        Ok(objective.evaluate(probe, self.results(probe, objective.range(through)).await?, through))
    }
}
