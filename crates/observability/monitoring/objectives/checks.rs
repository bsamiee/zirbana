use core::{ops::Range, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx_sqlite::SqliteExecutor;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::{ObjectiveReport, ServiceLevelObjective};
use crate::alerts::format_duration;
use crate::probes::{CheckResult, FailureKind, ProbeIdentity};
use crate::storage::MonitoringStore;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(crate) struct StoredCheck(UnixNanos, u64, u64, Option<FailureKind>);

impl From<CheckResult> for StoredCheck {
    fn from(CheckResult { started, requests, failed, failure }: CheckResult) -> Self { Self(started.into(), requests, failed, failure) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Measured,
    Returned,
    Peer,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn retain_checks(&self, age: Duration) -> Result<(), StoreError> { self.database.retain("checks", age).await }

    pub async fn record_checks(&self, probe: ProbeIdentity<'_>, results: &[CheckResult]) -> Result<(), StoreError> {
        let Some(latest) = results.iter().map(|result| result.started).max() else { return Ok(()) };
        let mut transaction = self.begin().await?;
        save_checks(&mut *transaction, probe, &results.iter().copied().map(StoredCheck::from).collect::<Vec<_>>(), Source::Measured).await?;
        let expire = sqlx::query(
            "
            DELETE FROM monitoring_check
            WHERE probe IN (SELECT id FROM monitoring_probe) AND started < ?1 - (SELECT age FROM retention WHERE subject = 'checks') AND NOT EXISTS (
                SELECT 1 FROM monitoring_occurrence AS alert JOIN monitoring_probe AS target ON target.id = probe
                WHERE open AND opened <= started AND NOT EXISTS (SELECT key, value FROM json_each(alert.subject) EXCEPT SELECT key, value FROM json_each(target.subject))
            );
            DELETE FROM monitoring_probe WHERE NOT EXISTS (SELECT 1 FROM monitoring_check WHERE probe = id);
            ",
        );
        expire.bind(UnixNanos::from(latest)).execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }

    pub async fn results(&self, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
        Ok(results(&self.database.reader().await?, probe, range).await?.into_iter().map(|(_, result)| result).collect())
    }

    pub async fn evaluate<'objective>(
        &self,
        probe: ProbeIdentity<'objective>,
        objective: &'objective ServiceLevelObjective,
        through: Timestamp,
        now: Timestamp,
    ) -> Result<ObjectiveReport<'objective>, StoreError> {
        (through <= now).ok_or_else(|| StoreError::Query(format!("objective end {through} is later than its evaluation at {now}")))?;
        let age = self.retention().await?.remove("checks").unwrap_or_default();
        (objective.window <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", format_duration(objective.window), format_duration(age))))?;
        let results = results(&self.database.reader().await?, probe, objective.range(through)).await?;
        let interval = |result: &CheckResult| objective.interval.start(result.started);
        let own = results.iter().filter(|(is_imported, _)| !is_imported).map(|(_, result)| interval(result)).collect::<BTreeSet<_>>();
        let judged = results.into_iter().filter(|(is_imported, result)| !is_imported || !own.contains(&interval(result)));
        Ok(objective.evaluate(probe, judged.map(|(_, result)| result), through))
    }
}

async fn results(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<(bool, CheckResult)>, StoreError> {
    let results = sqlx::query_as::<_, (bool, UnixNanos, u64, u64, Option<Text<FailureKind>>)>(
        "
        SELECT imported, started, requests, failed, failure FROM monitoring_check
        WHERE probe = (SELECT id FROM monitoring_probe WHERE subject = ?1) AND started >= ?2 AND started < ?3 ORDER BY started
        ",
    );
    let results = results.bind(Json(BTreeMap::from(probe))).bind(UnixNanos::from(range.start)).bind(UnixNanos::from(range.end)).fetch_all(connection).await?;
    let results = results.into_iter().map(|(is_imported, started, requests, failed, failure)| {
        let failure = failure.map(|Text(kind)| kind);
        (is_imported, CheckResult { started: started.into(), requests, failed, failure })
    });
    Ok(results.collect())
}

pub(crate) async fn save_checks(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>, checks: &[StoredCheck], source: Source) -> Result<(), StoreError> {
    let save = sqlx::query(
        "
        INSERT OR IGNORE INTO monitoring_probe (subject) VALUES (?1);
        INSERT INTO monitoring_check (probe, started, requests, failed, failure, imported)
        SELECT monitoring_probe.id, value ->> 0, value ->> 1, value ->> 2, value ->> 3, ?3 FROM monitoring_probe CROSS JOIN json_each(?2) WHERE subject = ?1
        ON CONFLICT (probe, started) DO UPDATE SET requests = excluded.requests, failed = excluded.failed, failure = excluded.failure, imported = FALSE
        WHERE NOT excluded.imported AND (imported OR ?4);
        ",
    );
    save.bind(Json(BTreeMap::from(probe))).bind(Json(checks)).bind(source == Source::Peer).bind(source == Source::Measured).execute(connection).await?;
    Ok(())
}

pub(crate) async fn checks(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<StoredCheck>, StoreError> {
    Ok(results(connection, probe, range).await?.into_iter().filter(|(is_imported, _)| !is_imported).map(|(_, result)| result.into()).collect())
}

pub(crate) async fn checked_days(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>) -> Result<Vec<Range<Timestamp>>, StoreError> {
    const DAY: Duration = Duration::from_hours(24);
    let days = sqlx::query_scalar::<_, UnixNanos>(
        "
        WITH RECURSIVE
            target AS (SELECT id FROM monitoring_probe WHERE subject = ?1),
            own (first) AS (
                SELECT min(started) FROM monitoring_check INDEXED BY monitoring_check_own WHERE probe = (SELECT id FROM target) AND NOT imported
                UNION ALL
                SELECT (
                    SELECT min(started) FROM monitoring_check INDEXED BY monitoring_check_own
                    WHERE probe = (SELECT id FROM target) AND NOT imported AND started >= first - first % ?2 + ?2
                ) FROM own WHERE first IS NOT NULL
            )
        SELECT first - first % ?2 FROM own WHERE first IS NOT NULL
        ",
    );
    let days = days.bind(Json(BTreeMap::from(probe))).bind(i64::try_from(DAY.as_nanos()).unwrap_or(i64::MAX)).fetch_all(connection).await?;
    Ok(days.into_iter().map(Timestamp::from).map(|start| start..start.saturating_add(DAY).unwrap_or(Timestamp::MAX)).collect())
}
