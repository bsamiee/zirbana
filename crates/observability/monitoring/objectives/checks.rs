use core::{ops::Range, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::types::{Json, Text};
use sqlx_sqlite::SqliteExecutor;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::{ObjectiveReport, ServiceLevelObjective};
use crate::alerts::format_duration;
use crate::probes::{CheckResult, FailureKind, ProbeIdentity};
use crate::storage::{MonitoringStore, RetentionSubject, expire};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Measured,
    Returned,
    Peer,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn record_checks(&self, probe: ProbeIdentity<'_>, results: impl IntoIterator<Item: Into<CheckResult>>) -> Result<(), StoreError> {
        let results = results.into_iter().map(Into::into).collect::<Vec<CheckResult>>();
        let Some(latest) = results.iter().map(|result| result.started).max() else { return Ok(()) };
        let mut transaction = self.begin().await?;
        save_checks(&mut *transaction, probe, &results, Source::Measured).await?;
        expire(&mut *transaction, latest).await?;
        Ok(transaction.commit().await?)
    }

    pub async fn results(&self, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> { results(&self.database.reader().await?, probe, range).await }

    pub async fn evaluate<'objective>(
        &self,
        probe: ProbeIdentity<'objective>,
        objective: &'objective ServiceLevelObjective,
        through: Timestamp,
        now: Timestamp,
    ) -> Result<ObjectiveReport<'objective>, StoreError> {
        (through <= now).ok_or_else(|| StoreError::Query(format!("objective end {through} is later than its evaluation at {now}")))?;
        let age = self.retention().await?.remove(&RetentionSubject::Checks).unwrap_or_default();
        (objective.window <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", format_duration(objective.window), format_duration(age))))?;
        Ok(objective.evaluate(probe, self.results(probe, objective.range(through)).await?, through))
    }
}

pub(crate) async fn results(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
    let results = sqlx::query_as::<_, (UnixNanos, u64, u64, Option<Text<FailureKind>>, bool)>(
        "
        SELECT started, requests, failed, failure, imported FROM monitoring_check
        WHERE probe = (SELECT id FROM monitoring_probe WHERE subject = ?1) AND started >= ?2 AND started < ?3 ORDER BY started
        ",
    );
    let results = results.bind(Json(BTreeMap::from(probe))).bind(UnixNanos::from(range.start)).bind(UnixNanos::from(range.end)).fetch_all(connection).await?;
    let results =
        results.into_iter().map(|(started, requests, failed, failure, is_imported)| CheckResult { started: started.into(), requests, failed, failure: failure.map(|Text(kind)| kind), is_imported });
    Ok(results.collect())
}

pub(crate) async fn save_checks(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>, checks: &[CheckResult], source: Source) -> Result<(), StoreError> {
    let save = sqlx::query(
        "
        INSERT OR IGNORE INTO monitoring_probe (subject) VALUES (?1);
        INSERT INTO monitoring_check (probe, started, requests, failed, failure, imported)
        SELECT monitoring_probe.id, value ->> 'started', value ->> 'requests', value ->> 'failed', value ->> 'failure', ?3 FROM monitoring_probe CROSS JOIN json_each(?2) WHERE subject = ?1
        ON CONFLICT (probe, started) DO UPDATE SET requests = excluded.requests, failed = excluded.failed, failure = excluded.failure, imported = FALSE
        WHERE NOT excluded.imported AND (imported OR ?4);
        ",
    );
    save.bind(Json(BTreeMap::from(probe))).bind(Json(checks)).bind(source == Source::Peer).bind(source == Source::Measured).execute(connection).await?;
    Ok(())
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
