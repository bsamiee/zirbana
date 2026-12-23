use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::latency::{LatencyDistribution, Route, RouteStatistics};
use crate::storage::Page;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ReleaseComparison {
    pub current: Page<RouteStatistics>,
    pub baseline: Page<RouteStatistics>,
    pub changes: Vec<RouteChange>,
}

#[derive(Debug, Serialize)]
pub struct RouteChange {
    pub route: Route,
    pub current_series: usize,
    pub baseline_series: usize,
    pub current_requests: usize,
    pub baseline_requests: usize,
    pub error_rate_delta: Option<f64>,
    pub p50_delta_ns: Option<i128>,
    pub p95_delta_ns: Option<i128>,
    pub p99_delta_ns: Option<i128>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Page<RouteStatistics> {
    #[must_use]
    pub fn compare(self, baseline: Self) -> ReleaseComparison {
        let routes = |rows: &[RouteStatistics]| {
            let mut routes = BTreeMap::<_, (usize, LatencyDistribution)>::new();
            rows.iter().for_each(|row| {
                let (series, distribution) = routes.entry(row.route.clone()).or_default();
                *series += 1;
                distribution.include(&row.distribution);
            });
            routes
        };
        let current = routes(&self.records);
        let previous = routes(&baseline.records);
        let changes = current
            .keys()
            .chain(previous.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|route| {
                let present = current.get(route);
                let before = previous.get(route);
                let [p50, p95, p99] =
                    present.and_then(|(_, data)| data.percentiles()).zip(before.and_then(|(_, data)| data.percentiles())).map_or([None; 3], |([median, p95, p99], [old_median, old_p95, old_p99])| {
                        [(median, old_median), (p95, old_p95), (p99, old_p99)].map(|(new, old)| Some(i128::from(new) - i128::from(old)))
                    });
                let rate = |group: Option<&(usize, LatencyDistribution)>| group.and_then(|(_, data)| data.error_rate());
                RouteChange {
                    route: route.clone(),
                    current_series: present.map_or(0, |group| group.0),
                    baseline_series: before.map_or(0, |group| group.0),
                    current_requests: present.map_or(0, |group| group.1.requests),
                    baseline_requests: before.map_or(0, |group| group.1.requests),
                    error_rate_delta: rate(present).zip(rate(before)).map(|(latest, prior)| latest - prior),
                    p50_delta_ns: p50,
                    p95_delta_ns: p95,
                    p99_delta_ns: p99,
                }
            })
            .collect();
        ReleaseComparison { current: self, baseline, changes }
    }
}
