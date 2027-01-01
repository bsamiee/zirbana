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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn record_checks(&self, probe: ProbeIdentity<'_>, results: impl IntoIterator<Item: Into<CheckResult>>) -> Result<(), StoreError> {
        let results = results.into_iter().map(Into::into).collect::<Vec<CheckResult>>();
        let Some(latest) = results.iter().map(|result| result.started).max() else { return Ok(()) };
        let mut transaction = self.database.begin().await?;
        save_checks(&mut *transaction, probe, probe.location, &results).await?;
        expire(&mut *transaction, latest).await?;
        Ok(transaction.commit().await?)
    }

    pub async fn results(&self, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> { results(&self.database.reader().await?, probe, range).await }

    pub async fn latest_check(&self, probe: ProbeIdentity<'_>) -> Result<Option<Timestamp>, StoreError> {
        let latest = sqlx::query_scalar::<_, Option<UnixNanos>>("select max(started) from monitoring_check where probe = (select id from monitoring_probe where subject = ?)");
        Ok(latest.bind(Json(BTreeMap::from(probe))).fetch_one(&self.database.reader().await?).await?.map(Timestamp::from))
    }

    pub async fn evaluate<'objective>(&self, probe: ProbeIdentity<'objective>, objective: &'objective ServiceLevelObjective, through: Timestamp) -> Result<ObjectiveReport<'objective>, StoreError> {
        (through <= Timestamp::now()).ok_or_else(|| StoreError::Query(format!("the objective is to end at {through}, which lies ahead")))?;
        let age = self.retention().await?.remove(&RetentionSubject::Checks).unwrap_or_default();
        (objective.window <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", format_duration(objective.window), format_duration(age))))?;
        Ok(objective.evaluate(probe, self.results(probe, objective.range(through)).await?, through))
    }
}

pub(crate) async fn results(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
    let results = sqlx::query_as::<_, (UnixNanos, u64, u64, Option<Text<FailureKind>>, bool)>(
        "
        select started, requests, failed, failure, imported from monitoring_check
        where probe = (select id from monitoring_probe where subject = ?1) and started >= ?2 and started < ?3 order by started
        ",
    );
    let results = results.bind(Json(BTreeMap::from(probe))).bind(UnixNanos::from(range.start)).bind(UnixNanos::from(range.end)).fetch_all(connection).await?;
    let results =
        results.into_iter().map(|(started, requests, failed, failure, is_imported)| CheckResult { started: started.into(), requests, failed, failure: failure.map(|Text(kind)| kind), is_imported });
    Ok(results.collect())
}

pub(crate) async fn save_checks(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>, measured_at: &str, checks: &[CheckResult]) -> Result<(), StoreError> {
    let save = sqlx::query(
        "
        insert or ignore into monitoring_probe (subject) values (?1);
        insert into monitoring_check (probe, started, requests, failed, failure, imported)
        select monitoring_probe.id, value ->> 'started', value ->> 'requests', value ->> 'failed', value ->> 'failure', ?3 from monitoring_probe cross join json_each(?2) where subject = ?1
        on conflict (probe, started) do update set requests = excluded.requests, failed = excluded.failed, failure = excluded.failure, imported = excluded.imported
        where (not excluded.imported, excluded.requests, excluded.failed) > (not imported, requests, failed);
        ",
    );
    save.bind(Json(BTreeMap::from(probe))).bind(Json(checks)).bind(measured_at != probe.location).execute(connection).await?;
    Ok(())
}

pub(crate) async fn checked_days(connection: impl SqliteExecutor<'_>, probe: ProbeIdentity<'_>) -> Result<Vec<Range<Timestamp>>, StoreError> {
    const DAY: Duration = Duration::from_hours(24);
    let days = sqlx::query_scalar::<_, UnixNanos>(
        "
        with recursive own (probe, day) as (
            select id, -?2 from monitoring_probe where subject = ?1
            union all
            select own.probe, (
                select min(started) / ?2 * ?2 from monitoring_check indexed by monitoring_check_own where monitoring_check.probe = own.probe and not imported and started >= day + ?2
            ) from own where day is not null
        )
        select day from own where day >= 0
        ",
    );
    let days = days.bind(Json(BTreeMap::from(probe))).bind(i64::try_from(DAY.as_nanos()).unwrap_or(i64::MAX)).fetch_all(connection).await?;
    Ok(days.into_iter().map(Timestamp::from).map(|start| start..start.saturating_add(DAY).unwrap_or(Timestamp::MAX)).collect())
}
