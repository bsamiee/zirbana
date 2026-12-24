use core::ops::RangeInclusive;
use core::time::Duration;
use std::path::Path;

use futures::TryStreamExt;
use jiff::Timestamp;
pub use zirbana_telemetry::storage::StoreError;
use zirbana_telemetry::storage::{Database, UnixNanos};

pub use self::notifications::{Deliveries, Notification, Webhook, WebhookError};
use crate::objectives::{ObjectiveReport, ServiceLevelObjective, shown};
use crate::probes::{Answer, Check, CheckResult, ProbeIdentity};

// --- [MODULES] -------------------------------------------------------------------------

mod notifications;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    database: Database,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let database = Database::open(path, include_str!("storage.sql")).await?;
        sqlx::query("INSERT OR IGNORE INTO monitoring_retention (id) VALUES (1)").execute(database.writer()?).await?;
        Ok(Self { database })
    }

    pub async fn open_read_only(path: &Path) -> Result<Self, StoreError> { Ok(Self { database: Database::open_read_only(path, include_str!("storage.sql")).await? }) }

    pub async fn retention(&self) -> Result<Option<Duration>, StoreError> {
        let Some(readers) = self.database.readers() else { return Ok(None) };
        Ok(Some(Duration::from_nanos(sqlx::query_scalar("SELECT age FROM monitoring_retention").fetch_one(readers).await?)))
    }

    pub async fn retain(&self, age: Duration) -> Result<(), StoreError> {
        sqlx::query("UPDATE monitoring_retention SET age = ?").bind(i64::try_from(age.as_nanos()).unwrap_or(i64::MAX)).execute(self.database.writer()?).await?;
        Ok(())
    }
}

impl MonitoringStore {
    pub async fn record_check(&self, check: &Check<'_>) -> Result<(), StoreError> {
        let Check { probe: ProbeIdentity { namespace, environment, name, location }, started, elapsed, answer: Answer { certificate_expires, failure, .. }, .. } = check;
        let mut transaction = self.database.writer()?.begin().await?;
        sqlx::query(
            "
            INSERT OR IGNORE INTO monitoring_probe (namespace, environment, name, location) VALUES (?1, ?2, ?3, ?4);
            INSERT OR REPLACE INTO monitoring_check (probe, started, elapsed, failure, certificate_expires)
            SELECT id, ?5, ?6, ?7, ?8 FROM monitoring_probe WHERE (namespace, environment, name, location) = (?1, ?2, ?3, ?4);
            DELETE FROM monitoring_check WHERE probe IN (SELECT id FROM monitoring_probe) AND started < ?5 - (SELECT age FROM monitoring_retention);
            ",
        )
        .bind(*namespace)
        .bind(*environment)
        .bind(*name)
        .bind(*location)
        .bind(UnixNanos::from(*started))
        .bind(i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .bind(failure.as_ref().map(|failure| failure.kind.as_str()))
        .bind(certificate_expires.map(UnixNanos::from))
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn results(&self, probe: ProbeIdentity<'_>, range: RangeInclusive<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
        let Some(readers) = self.database.readers() else { return Ok(Vec::new()) };
        let ProbeIdentity { namespace, environment, name, location } = probe;
        let rows = sqlx::query_as::<_, (UnixNanos, u64, Option<String>, Option<UnixNanos>)>(
            "
            SELECT started, elapsed, failure, certificate_expires
            FROM monitoring_check AS held JOIN monitoring_probe AS probe ON probe.id = held.probe
            WHERE (namespace, environment, name, location) = (?, ?, ?, ?) AND started BETWEEN ? AND ? ORDER BY started
            ",
        );
        let rows = rows.bind(namespace).bind(environment).bind(name).bind(location).bind(UnixNanos::from(*range.start())).bind(UnixNanos::from(*range.end())).fetch(readers);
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
        let age = self.retention().await?.unwrap_or(Duration::MAX);
        (objective.window() <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", shown(objective.window()), shown(age))))?;
        Ok(objective.evaluate(probe, self.results(probe, objective.range(through)).await?, through))
    }
}
