use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::TryStreamExt;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::QueryBuilder;

use super::database::UnixNanos;
use super::{Page, Query, StoreError, TelemetryStore, push_metric};
use crate::metrics::Instrument;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct StoredSeries {
    pub name: String,
    pub unit: String,
    pub instrument: Instrument,
    #[sqlx(json)]
    pub resource: BTreeMap<String, Value>,
    #[sqlx(json)]
    pub attributes: BTreeMap<String, Value>,
    #[sqlx(json)]
    pub samples: Vec<Sample>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    #[serde(deserialize_with = "jiff::fmt::serde::timestamp::nanosecond::required::deserialize")]
    pub at: Timestamp,
    pub value: Option<f64>,
    pub rate: Option<f64>,
}

impl fmt::Display for StoredSeries {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.name)?;
        self.attributes.iter().try_for_each(|(key, value)| write!(out, " {key}={value}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn series(&self, query: &Query, now: Timestamp) -> Result<Page<StoredSeries>, StoreError> {
        const SAMPLES: i128 = 10_000;
        #[derive(sqlx::FromRow)]
        struct Counted {
            #[sqlx(flatten)]
            series: StoredSeries,
            total: u64,
        }
        let selection = query.window(now)?;
        let unread = [("trace", query.trace.is_some()), ("severity", query.severity.is_some()), ("text", query.contains.is_some())].into_iter().find_map(|(name, stated)| stated.then_some(name));
        unread.map_or(Ok(()), |name| Err(StoreError::Query(format!("a metric series has no {name}"))))?;
        let length = selection.range.end().duration_since(*selection.range.start()).as_nanos() + 1;
        let step = query.step.map_or(length, |step| step.as_nanos());
        (step > 0 && length / step <= SAMPLES).ok_or_else(|| StoreError::Query(format!("a step divides the period into 1 to {SAMPLES} samples")))?;
        let Some(readers) = self.database.readers() else { return Ok(selection.page(Vec::new())) };
        let mut select = QueryBuilder::new("WITH sampled AS (SELECT point.series, point.at, point.value, (point.at - ");
        select.push_bind(UnixNanos::from(*selection.range.start())).push(") / ").push_bind(i64::try_from(step).unwrap_or(i64::MAX)).push(
            " AS slot, point.at - lag(point.at) OVER held AS elapsed,
              CASE series.instrument WHEN 'delta' THEN point.value WHEN 'counter' THEN point.value - iif(point.value < lag(point.value) OVER held, 0, lag(point.value) OVER held) END AS increase
              FROM telemetry_series AS series JOIN telemetry_point AS point ON point.series = series.id
              JOIN telemetry_batch AS batch ON batch.sequence = point.batch JOIN telemetry_resource AS resource ON resource.id = series.resource WHERE ",
        );
        selection.push_scope(&mut select, ["point.at"; 2]);
        if let Some(metric) = &query.metric {
            select.push(" AND ");
            push_metric(&mut select, metric);
        }
        select.push(
            " WINDOW held AS (PARTITION BY point.series ORDER BY point.at, point.batch, point.position)
            ), slots AS (
                SELECT series, max(at) AS at, value, sum(increase) FILTER (WHERE elapsed > 0) * 1e9 / sum(elapsed) FILTER (WHERE elapsed > 0 AND increase IS NOT NULL) AS rate
                FROM sampled GROUP BY series, slot
            )
            SELECT series.name, series.unit, series.instrument, resource.attributes AS resource, series.attributes,
                   json_group_array(json_object('at', slots.at, 'value', slots.value, 'rate', slots.rate) ORDER BY slots.at) AS samples, count(*) OVER () AS total
            FROM slots JOIN telemetry_series AS series ON series.id = slots.series JOIN telemetry_resource AS resource ON resource.id = series.resource
            GROUP BY series.id ORDER BY series.name, resource.attributes, series.attributes LIMIT ",
        );
        let rows = select.push_bind(selection.limit.get()).build_query_as::<Counted>().fetch(readers).try_collect::<Vec<_>>().await?;
        let omitted = rows.first().and_then(|row| NonZero::new(row.total - rows.len() as u64));
        Ok(Page { omitted, ..selection.page(rows.into_iter().map(|row| row.series).collect()) })
    }
}
