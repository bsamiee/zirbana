use core::time::Duration;
use std::collections::BTreeMap;

use futures::stream::{self, StreamExt};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::SERVICE_NAME;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json;
use sqlx_sqlite::SqliteExecutor;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::families;
use zirbana_telemetry::storage::{Query, Sample, SeriesFilter, StoreError, StoredSeries, TelemetryStore, UnixNanos};

use super::{Limit, Threshold, ThresholdState};
use crate::alerts::{Alert, Coverage, Evaluation, Occurrence, Rule};
use crate::storage::{MonitoringStore, contents};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricRule {
    pub rule: Rule<Threshold>,
    pub metric: String,
    pub origin: ServiceIdentity,
    pub reading: Reading = Reading::Value,
    pub except: BTreeMap<String, String> = BTreeMap::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Value,
    Rate,
    Increase,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Series {
    pub(crate) rule: String,
    pub(crate) subject: BTreeMap<String, String>,
    latest: Option<(Timestamp, Option<f64>)>,
}

impl Series {
    pub(crate) fn new(rule: &str, subject: &BTreeMap<String, String>, evidence: &Value) -> Self {
        #[derive(Deserialize)]
        struct Evidence {
            threshold: Threshold,
            latest: Option<(Timestamp, Option<f64>)>,
        }

        let latest = Evidence::deserialize(evidence).ok().filter(|evidence| matches!(evidence.threshold, Threshold::Absent { .. })).and_then(|evidence| evidence.latest);
        Self { rule: rule.to_owned(), subject: subject.clone(), latest }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn evaluate_metrics(
        &self,
        definition: &str,
        metrics: &[MetricRule],
        telemetry: &TelemetryStore,
        through: Timestamp,
    ) -> Result<(Evaluation<ThresholdState>, Vec<StoreError>), StoreError> {
        let reader = self.database.reader().await?;
        let open = sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE definition = ?1 AND open AND through <= ?2");
        let open = contents::<Occurrence>(open.bind(definition).bind(UnixNanos::from(through)).fetch_all(&reader).await?);
        let open = open.into_iter().map(|Occurrence { alert, evidence, .. }| Series::new(&alert.rule, &alert.subject, &evidence));
        let known = known_series(&reader, definition).await?.into_iter().chain(open).collect::<Vec<_>>();
        let judged = stream::iter(metrics).then(async |metric| metric.evaluate(&known, telemetry, through).await);
        let (alerts, failures): (Vec<_>, Vec<_>) = judged.collect::<Vec<_>>().await.into_iter().partition_result();
        let coverage = Coverage::Except(failures.iter().map(|_| BTreeMap::new()).collect());
        Ok((Evaluation { rules: metrics.iter().map(|metric| metric.rule.name.clone()).collect(), alerts: alerts.concat(), coverage }, failures))
    }
}

impl MetricRule {
    async fn evaluate(&self, known: &[Series], telemetry: &TelemetryStore, through: Timestamp) -> Result<Vec<Alert<ThresholdState>>, StoreError> {
        let Self { rule, metric: name, origin, reading, except } = self;
        let (lookback, condition) = match (rule.condition, reading) {
            (Threshold::Absent { held }, _) => (held, rule.condition),
            (Threshold::Limit(Limit { held, fresh_for, .. }), Reading::Value) => (held.saturating_add(fresh_for), rule.condition),
            (Threshold::Limit(Limit { held, fresh_for, .. }), Reading::Rate) => (held.saturating_add(fresh_for.saturating_mul(2)), rule.condition),
            (Threshold::Limit(limit), Reading::Increase) => (limit.held.saturating_add(limit.fresh_for), Threshold::Limit(Limit { held: Duration::ZERO, ..limit })),
        };
        let known = known.iter().filter(|series| series.rule == rule.name);
        let known = known.map(|series| (series.subject.clone(), series.latest.map(|(at, value)| (at, value.unwrap_or(f64::INFINITY))).into_iter().collect::<Vec<_>>()));
        let query = Query {
            origin: origin.clone(),
            since: Some(through.saturating_sub(lookback).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            ..Query::from(SeriesFilter { metric: Some(name.clone()), step: Some(SignedDuration::from_nanos(1)) })
        };
        let stored = telemetry.read(&query, through).await?.records;
        let measured = stored.iter().map(|series| (series.subject(), self.samples(series, through)));
        let subjects = known.chain(measured).into_grouping_map().reduce(|samples, _, more| [samples, more].concat()).into_iter().collect::<BTreeMap<_, _>>();
        let is_covered = |subject: &BTreeMap<String, String>| {
            subject.get("metric").is_some_and(|stored| families(stored).any(|family| family == name))
                && origin.name.as_ref().is_none_or(|service| subject.get(SERVICE_NAME) == Some(service))
                && except.iter().all(|(label, value)| subject.get(label) != Some(value))
        };
        let judging = Rule { condition, ..rule.clone() };
        let alerts = subjects.into_iter().filter(|(subject, _)| is_covered(subject)).map(|(subject, samples)| {
            let alert = judging.evaluate(subject, samples, through);
            Alert { evidence: ThresholdState { threshold: rule.condition, ..alert.evidence }, ..alert }
        });
        Ok(alerts.filter(|alert| !matches!(condition, Threshold::Absent { .. }) || alert.evidence.latest.is_some()).collect())
    }

    fn samples(&self, series: &StoredSeries, through: Timestamp) -> Vec<(Timestamp, f64)> {
        let measured = |measure: fn(&Sample) -> Option<f64>| series.samples.iter().filter_map(move |sample| Some((sample.at, measure(sample)?)));
        match (self.reading, self.rule.condition) {
            (Reading::Rate, _) => measured(|sample| sample.rate).collect(),
            (Reading::Increase, Threshold::Limit(limit)) => limit.increase(measured(|sample| sample.value), through).into_iter().collect(),
            (Reading::Value, _) | (Reading::Increase, Threshold::Absent { .. }) => measured(|sample| sample.value).collect(),
        }
    }
}

impl Limit {
    fn increase(self, counts: impl Iterator<Item = (Timestamp, f64)> + Clone, through: Timestamp) -> Option<(Timestamp, f64)> {
        let from = through.saturating_sub(self.held).unwrap_or(Timestamp::MIN);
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

pub(crate) async fn known_series(connection: impl SqliteExecutor<'_>, definition: &str) -> Result<Vec<Series>, StoreError> {
    let known = sqlx::query_scalar::<_, Json<Vec<Series>>>("SELECT series FROM monitoring_evaluation WHERE definition = ?");
    Ok(known.bind(definition).fetch_optional(connection).await?.map_or_default(|Json(series)| series))
}

pub(crate) async fn remember(connection: impl SqliteExecutor<'_>, definition: &str, series: impl Iterator<Item = Series>) -> Result<(), StoreError> {
    let seen = series.filter_map(|series| Some((series.latest?.0, series))).into_grouping_map_by(|(_, series)| (series.rule.clone(), series.subject.clone()));
    let latest = seen.max_by_key(|_, (at, _)| *at).into_iter().collect::<BTreeMap<_, _>>().into_values().map(|(_, series)| series).collect::<Vec<_>>();
    let remember = sqlx::query("INSERT INTO monitoring_evaluation (definition, series) VALUES (?1, ?2) ON CONFLICT (definition) DO UPDATE SET series = excluded.series");
    remember.bind(definition).bind(Json(latest)).execute(connection).await?;
    Ok(())
}
