use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Histogram, HistogramDataPoint, Metric, metric::Data};
use opentelemetry_proto::tonic::resource::v1::Resource;
use tokio::task::spawn_blocking;
use zirbana_telemetry::metrics::{Instrument, Point, Series, metrics, number, points};
use zirbana_telemetry::prometheus::{FamilyError, Scrape, parse};
use zirbana_telemetry::signals::{text, unix_nanos};

use super::{Host, Proxy, RouteError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Traffic {
    pub failures: Vec<Arc<TrafficError>>,
    at: Timestamp,
    started: Option<Timestamp>,
    durations: BTreeMap<String, BTreeMap<String, Vec<HistogramDataPoint>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum TrafficError {
    #[error("Traefik does not report when it started")]
    Start,
    #[error(transparent)]
    Family(#[from] FamilyError),
}

impl Traffic {
    #[must_use]
    pub fn read(exposition: &[u8], at: Timestamp) -> Self {
        let Scrape { batch, refused } = parse(exposition, at, &Resource::default());
        let named = |name| batch.metrics().map(|(_, metric)| metric).filter(move |metric| metric.name == name);
        let started = named("process_start_time_seconds").flat_map(points).flat_map(Point::readings).find_map(|reading| {
            let since = SignedDuration::try_from_secs_f64(reading.value?).ok()?;
            Timestamp::UNIX_EPOCH.checked_add(since).ok()
        });
        let measured = named("traefik_router_request_duration_seconds").filter_map(|metric| {
            let Some(Data::Histogram(histogram)) = &metric.data else { return None };
            Some(&histogram.data_points)
        });
        let mut durations = BTreeMap::<_, BTreeMap<_, Vec<_>>>::new();
        let served = measured.flatten().filter_map(|point| {
            let [route, service] = ["router", "service"].map(|label| Some(text(&point.attributes, label)?.strip_suffix("@file")?.to_owned()));
            let attributes = point.attributes.iter().filter(|attribute| !["router", "service"].contains(&attribute.key.as_str())).cloned().collect();
            Some((route?, service?, HistogramDataPoint { attributes, ..point.clone() }))
        });
        served.for_each(|(route, service, point)| durations.entry(route).or_default().entry(service).or_default().push(point));
        let failures = refused.into_iter().map(TrafficError::Family).chain(started.is_none().then_some(TrafficError::Start)).map(Arc::new).collect();
        Self { failures, at, started, durations }
    }

    pub fn services(&self, route: &str) -> impl Iterator<Item = &str> { self.durations.get(route).into_iter().flat_map(BTreeMap::keys).map(String::as_str) }

    #[must_use]
    pub fn metrics(&self, route: &str, service: &str, since: Option<Timestamp>) -> Vec<Metric> {
        let start = self.started.max(since).filter(|start| *start <= self.at);
        let measured = self.durations.get(route).and_then(|services| services.get(service));
        let unasked = || self.failures.is_empty().then(|| vec![HistogramDataPoint { time_unix_nano: unix_nanos(self.at), ..HistogramDataPoint::default() }]);
        measured.cloned().or_else(unasked).map_or_default(|points| requests(self.at, start, points))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    pub async fn traffic(&self) -> Result<Traffic, H::Error> {
        let exposition = self.host.get(&format!("http://{}/metrics", self.administration.address())).await?;
        let at = Timestamp::now();
        Ok(spawn_blocking(move || Traffic::read(&exposition, at)).await.map_err(RouteError::from)?)
    }
}

fn requests(time: Timestamp, start: Option<Timestamp>, points: Vec<HistogramDataPoint>) -> Vec<Metric> {
    let count = |name, value| Series { time, start, name, unit: "{request}", instrument: Instrument::Counter }.point(number(value), []);
    let answered = points.iter().map(|point| point.count).sum();
    let failed = points.iter().filter(|point| text(&point.attributes, "code").is_some_and(|code| code.starts_with('5'))).map(|point| point.count).sum();
    let counts = metrics([count("route.requests", answered), count("route.errors", failed)]);
    let since = start.map_or_default(unix_nanos);
    let data_points = points.into_iter().map(|point| HistogramDataPoint { start_time_unix_nano: point.start_time_unix_nano.max(since), ..point }).collect();
    let data = Some(Data::Histogram(Histogram { aggregation_temporality: AggregationTemporality::Cumulative.into(), data_points }));
    let durations = Metric { name: "route.request.duration".to_owned(), unit: "s".to_owned(), data, ..Metric::default() };
    counts.into_iter().chain([durations]).collect()
}
