use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::SERVICE_NAME;
use sqlx::types::Json;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::families;
use zirbana_telemetry::storage::{Query, Sample, SeriesFilter, StoredSeries, TelemetryStore, UnixNanos};

use super::{MonitoringStore, StoreError};
use crate::alerts::{Alert, Rule};
use crate::thresholds::{Limit, Threshold, ThresholdState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricRule {
    pub rule: Rule<Threshold>,
    pub metric: String,
    pub reading: Reading = Reading::Value,
    pub except: BTreeMap<String, String> = BTreeMap::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Value,
    Rate,
    Increase(Duration),
}

impl MetricRule {
    fn lookback(&self) -> Duration {
        match self.rule.condition {
            Threshold::Absent { held } => held,
            Threshold::Limit(Limit { held, fresh_for, .. }) => fresh_for.saturating_add(match self.reading {
                Reading::Value => held,
                Reading::Rate => held.saturating_add(fresh_for),
                Reading::Increase(window) => held.max(window),
            }),
        }
    }

    fn covers(&self, origin: &ServiceIdentity, subject: &BTreeMap<String, String>) -> bool {
        subject.get("metric").is_some_and(|name| families(name).any(|family| family == self.metric))
            && origin.name.as_ref().is_none_or(|service| subject.get(SERVICE_NAME) == Some(service))
            && self.except.iter().all(|(label, value)| subject.get(label) != Some(value))
    }

    fn samples(&self, series: &StoredSeries, through: Timestamp) -> Vec<(Timestamp, f64)> {
        let read: fn(&Sample) -> Option<f64> = match self.reading {
            Reading::Value | Reading::Increase(_) => |sample| sample.value,
            Reading::Rate => |sample| sample.rate,
        };
        let values = series.samples.iter().filter_map(move |sample| Some((sample.at, read(sample)?)));
        match (self.reading, self.rule.condition) {
            (Reading::Increase(window), Threshold::Limit(limit)) => limit.increase(values, through.saturating_sub(window).unwrap_or(Timestamp::MIN)).into_iter().collect(),
            (Reading::Value | Reading::Rate, _) | (Reading::Increase(_), Threshold::Absent { .. }) => values.collect(),
        }
    }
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
        let known = sqlx::query_as::<_, (Json<BTreeMap<String, String>>, Option<Json<(Timestamp, Option<f64>)>>)>(
            "
            SELECT subject, iif(?4, evidence -> 'latest', NULL) FROM monitoring_condition AS condition
            WHERE definition = ?1 AND rule = ?2 AND through <= ?3 AND iif(?4, evidence ->> 'latest' IS NOT NULL, EXISTS (
                SELECT 1 FROM monitoring_occurrence AS alert WHERE (alert.definition, alert.rule, alert.subject) = (condition.definition, condition.rule, condition.subject) AND state <> 'clear'
            ))
            ",
        );
        let known = known.bind(definition).bind(&rule.name).bind(UnixNanos::from(through)).bind(is_absence).fetch_all(&self.database.reader().await?).await?;
        let mut subjects = known
            .into_iter()
            .map(|(Json(subject), latest)| (subject, latest.map(|Json((at, value))| (at, value.unwrap_or(f64::INFINITY))).into_iter().collect::<Vec<_>>()))
            .collect::<BTreeMap<_, _>>();
        let query = Query {
            origin: origin.clone(),
            since: Some(through.saturating_sub(metric.lookback()).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            limit: Some(NonZero::<u32>::MAX),
            ..Query::from(SeriesFilter { metric: Some(metric.metric.clone()), step: Some(SignedDuration::from_nanos(1)) })
        };
        for series in telemetry.read(&query, now).await?.records {
            subjects.entry(series.subject()).or_default().extend(metric.samples(&series, through));
        }
        let alerts = subjects.into_iter().filter(|(subject, _)| metric.covers(origin, subject)).map(|(subject, samples)| rule.evaluate(subject, samples, through));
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
