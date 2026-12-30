use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::SERVICE_NAME;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json;
use sqlx_sqlite::SqliteExecutor;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::families;
use zirbana_telemetry::storage::{Query, SeriesFilter, StoreError, TelemetryStore, UnixNanos};

use super::{Limit, MetricRule, Reading, Threshold, ThresholdState};
use crate::alerts::Alert;
use crate::storage::MonitoringStore;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(crate) struct Series {
    rule: String,
    subject: BTreeMap<String, String>,
    latest: (Timestamp, Option<f64>),
}

impl Series {
    pub(crate) const fn identity(&self) -> (&String, &BTreeMap<String, String>) { (&self.rule, &self.subject) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn evaluate_metric(
        &self,
        definition: &str,
        metric: &MetricRule,
        telemetry: &TelemetryStore,
        origin: &ServiceIdentity,
        through: Timestamp,
        now: Timestamp,
    ) -> Result<Vec<Alert<ThresholdState>>, StoreError> {
        let rule = &metric.rule;
        let is_absence = matches!(rule.condition, Threshold::Absent { .. });
        let known = sqlx::query_as::<_, (Json<BTreeMap<String, String>>, Option<Json<Option<(Timestamp, Option<f64>)>>>)>(
            "
            SELECT subject, latest FROM monitoring_series WHERE definition = ?1 AND rule = ?2 AND through <= ?3 AND ?4
            UNION ALL
            SELECT subject, iif(?4, record -> '$.evidence.latest', NULL) FROM monitoring_occurrence WHERE definition = ?1 AND rule = ?2 AND through <= ?3 AND open
            ",
        );
        let known = known.bind(definition).bind(&rule.name).bind(UnixNanos::from(through)).bind(is_absence).fetch_all(&self.database.reader().await?).await?;
        let known = known.into_iter().map(|(Json(subject), latest)| {
            let latest = latest.and_then(|Json(latest)| latest);
            (subject, latest.map(|(at, value)| (at, value.unwrap_or(f64::INFINITY))).into_iter().collect::<Vec<_>>())
        });
        let query = Query {
            origin: origin.clone(),
            since: Some(through.saturating_sub(metric.lookback()).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            limit: Some(NonZero::<u32>::MAX),
            ..Query::from(SeriesFilter { metric: Some(metric.metric.clone()), step: Some(SignedDuration::from_nanos(1)) })
        };
        let stored = telemetry.read(&query, now).await?.records;
        let measured = stored.iter().map(|series| {
            let samples = series.samples.iter().filter_map(|sample| {
                let value = match metric.reading {
                    Reading::Value | Reading::Increase => sample.value,
                    Reading::Rate => sample.rate,
                };
                Some((sample.at, value?))
            });
            (series.subject(), metric.read(samples, through))
        });
        let mut subjects = BTreeMap::<_, Vec<_>>::new();
        for (subject, samples) in known.chain(measured) {
            subjects.entry(subject).or_default().extend(samples);
        }
        let alerts = subjects.into_iter().filter(|(subject, _)| metric.covers(origin, subject)).map(|(subject, samples)| rule.judge(metric.reading, subject, samples, through));
        Ok(alerts.filter(|alert| !is_absence || alert.evidence.latest.is_some()).collect())
    }
}

impl Limit {
    fn increase(self, counts: impl Iterator<Item = (Timestamp, f64)> + Clone, from: Timestamp) -> Option<(Timestamp, f64)> {
        let has_baseline = counts.clone().next().is_some_and(|(first, _)| first <= from);
        let steps = counts.tuple_windows::<(_, _)>().filter(|(_, (at, _))| *at >= from).map(|((before, last), (at, count))| {
            let increase = if count < last { count } else { count - last };
            let is_continuous = at.duration_since(before).unsigned_abs() <= self.fresh_for;
            (at, if before >= from { increase } else { 0.0 }, if is_continuous { increase } else { f64::INFINITY })
        });
        let (at, least, most) = steps.reduce(|(_, least, most), (at, known, possible)| (at, least + known, most + possible))?;
        let is_decided = self.is_breached_by(least) == self.is_breached_by(if has_baseline { most } else { f64::INFINITY });
        is_decided.then_some((at, least))
    }
}

impl MetricRule {
    fn lookback(&self) -> Duration {
        match self.rule.condition {
            Threshold::Absent { held } => held,
            Threshold::Limit(Limit { held, fresh_for, .. }) => held.saturating_add(fresh_for).saturating_add(if self.reading == Reading::Rate { fresh_for } else { Duration::ZERO }),
        }
    }

    fn read(&self, series: impl Iterator<Item = (Timestamp, f64)> + Clone, through: Timestamp) -> Vec<(Timestamp, f64)> {
        match (self.reading, self.rule.condition) {
            (Reading::Increase, Threshold::Limit(limit)) => limit.increase(series, through.saturating_sub(limit.held).unwrap_or(Timestamp::MIN)).into_iter().collect(),
            (Reading::Value | Reading::Rate, _) | (Reading::Increase, Threshold::Absent { .. }) => series.collect(),
        }
    }

    fn covers(&self, origin: &ServiceIdentity, subject: &BTreeMap<String, String>) -> bool {
        subject.get("metric").is_some_and(|name| families(name).any(|family| family == self.metric))
            && origin.name.as_ref().is_none_or(|service| subject.get(SERVICE_NAME) == Some(service))
            && self.except.iter().all(|(label, value)| subject.get(label) != Some(value))
    }
}

pub(crate) fn observed_series(alerts: &[Alert<Value>]) -> Vec<Series> {
    #[derive(Deserialize)]
    struct Evidence {
        threshold: Threshold,
        latest: Option<(Timestamp, Option<f64>)>,
    }

    let absences = alerts.iter().filter_map(|alert| {
        let Evidence { threshold, latest } = Evidence::deserialize(&alert.evidence).ok()?;
        let latest = latest.filter(|_| matches!(threshold, Threshold::Absent { .. }))?;
        Some(Series { rule: alert.rule.clone(), subject: alert.subject.clone(), latest })
    });
    absences.collect()
}

pub(crate) async fn remember(connection: impl SqliteExecutor<'_>, definition: &str, series: &[Series], through: Timestamp) -> Result<(), StoreError> {
    let remember = sqlx::query(
        "
        INSERT INTO monitoring_series (definition, rule, subject, through, latest)
        SELECT ?1, value ->> 'rule', value -> 'subject', ?2, value -> 'latest' FROM json_each(?3) WHERE TRUE
        ON CONFLICT (definition, rule, subject) DO UPDATE SET through = excluded.through, latest = excluded.latest WHERE excluded.through >= through
        ",
    );
    remember.bind(definition).bind(UnixNanos::from(through)).bind(Json(series)).execute(connection).await?;
    Ok(())
}
