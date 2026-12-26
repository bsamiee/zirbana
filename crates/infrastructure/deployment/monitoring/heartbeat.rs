use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use serde::{Deserialize, Serialize};
use zirbana::Environment;
use zirbana::daemon::MONITOR;
use zirbana::monitoring::Heartbeat;
use zirbana::names::{Endpoint, Name};
use zirbana::reference::{Id, Kind};
use zirbana::route::{Addressed, Visibility};
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::{Query, QueryKind, QueryResult};
use zirbana_telemetry::{Batch, ServiceIdentity, TelemetryStore};

use super::{Settings, central, evaluates_metrics, machines, observer};
use crate::DeploymentError;
use crate::observation::collection;
use crate::operator::Operator;

// --- [VALUES] --------------------------------------------------------------------------

const METRIC: &str = "monitoring.success";
const WORKER: &str = "monitoring.worker";
pub(super) const CONTROLLER: &str = "controller";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(super) struct Health {
    database: PathBuf,
    forwarding: Option<String>,
    pub(super) report: Option<Report>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Report {
    pub(super) policy: Heartbeat,
    required: BTreeMap<String, Duration>,
    shared: Option<Endpoint>,
}

impl Health {
    pub(super) async fn configure(
        operator: &Operator<'_>,
        named: &Environment,
        id: &Id<{ Kind::Machine }>,
        gateway: Option<&Id<{ Kind::Machine }>>,
        routes: &[Addressed],
        period: Duration,
    ) -> Result<Option<Self>, DeploymentError> {
        let Some(policy) = named.monitoring.as_ref().and_then(|monitor| monitor.heartbeat.as_ref()) else { return Ok(None) };
        let shared = named.collection.as_ref().and_then(|collection| collection.store.as_ref()).filter(|store| store.on != *id);
        let report = OptionFuture::from((central(named) == Some(id)).then(async || {
            let controller = OptionFuture::from(operator.document.state.is_some().then(async || {
                let main = operator.store().await?.environment(named.id.name());
                Ok::<_, DeploymentError>(crate::controller::installed(&main).await?.then_some((CONTROLLER.to_owned(), main.lease)))
            }))
            .await
            .transpose()?
            .flatten();
            let required = workers(named, gateway, routes, period).map(|(key, _, fresh)| (key, fresh)).chain(controller).collect();
            Ok::<_, DeploymentError>(Report { policy: policy.clone(), required, shared: shared.map(|store| store.endpoint.clone()) })
        }))
        .await
        .transpose()?;
        let forwarding = shared.map(|_| operator.project.name.clone());
        Ok(Some(Self { database: collection::path(&operator.project), forwarding, report }))
    }

    pub(super) fn store(&self) -> TelemetryStore { TelemetryStore::new(&self.database) }

    pub(super) async fn record(&self, store: &TelemetryStore, settings: &Settings, key: String, through: Timestamp, succeeded: bool) -> Result<(), DeploymentError> {
        let identity = ServiceIdentity::new(settings.namespace.as_ref(), settings.environment.as_ref(), MONITOR);
        let series = Series { time: through, start: None, name: METRIC, unit: "1", instrument: Instrument::Gauge };
        let point = series.point(number(u64::from(succeeded)), [KeyValue::new(WORKER, key)]);
        let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource_metrics(identity.attributes(), metrics([point]))] });
        let destination = self.forwarding.as_deref();
        store.record(&batch, through, None, destination.as_slice()).await?;
        Ok(())
    }

    pub(super) async fn ready(store: &TelemetryStore, report: &Report, settings: &Settings, client: &reqwest::Client, started: Timestamp) -> Result<bool, DeploymentError> {
        let through = Timestamp::now();
        let horizon = report.required.values().copied().max().unwrap_or_default();
        let query = Query {
            namespace: Some(settings.namespace.to_string()),
            environment: Some(settings.environment.to_string()),
            service: Some(MONITOR.to_owned()),
            metric: Some(METRIC.to_owned()),
            limit: Some(NonZero::<u32>::MAX),
            since: Some(through.saturating_sub(horizon).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            ..Query::default()
        };
        let records = match &report.shared {
            Some(shared) => match QueryKind::Series.fetch(client, shared.as_ref(), &query, Limits::default()).await? {
                QueryResult::Series(page) => page.records,
                _ => return Ok(false),
            },
            None => store.series(&query, through).await?.records,
        };
        let latest = records.iter().filter_map(|series| Some((series.attributes.get(WORKER)?.as_str()?, series.samples.last()?))).collect::<BTreeMap<_, _>>();
        let local = worker(&settings.machine, None);
        Ok(report.required.iter().all(|(key, fresh)| {
            latest.get(key.as_str()).is_some_and(|sample| sample.value == Some(1.0) && through.duration_since(sample.at).unsigned_abs() <= *fresh && (*key != local || sample.at >= started))
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn worker(machine: &Name, objective: Option<&Name>) -> String { objective.map_or_else(|| format!("machine:{machine}"), |name| format!("machine:{machine}/objective:{name}")) }

pub(super) fn public(route: &Addressed) -> bool { route.route.visibility == Visibility::Public && route.route.target.declared().is_some() }

fn workers<'named>(
    named: &'named Environment,
    gateway: Option<&Id<{ Kind::Machine }>>,
    routes: &[Addressed],
    period: Duration,
) -> impl Iterator<Item = (String, &'named Id<{ Kind::Machine }>, Duration)> {
    let observer = observer(named, gateway);
    let probe = observer.filter(|_| routes.iter().any(public));
    let monitors = central(named).into_iter().chain(probe).chain(machines(named).filter(|id| evaluates_metrics(named, id))).collect::<BTreeSet<_>>();
    let monitors = monitors.into_iter().map(move |id| (worker(id.name(), None), id, period.saturating_mul(2)));
    let objectives = named.objectives.iter().filter_map(move |objective| {
        let id = objective.on.as_ref().or(observer)?;
        let cadence = Duration::from(objective.every);
        let fresh = cadence.saturating_add(Duration::from(objective.timeout.unwrap_or(objective.every))).saturating_add(cadence);
        Some((worker(id.name(), Some(&objective.name)), id, fresh))
    });
    monitors.chain(objectives)
}

pub(crate) fn heartbeat_prerequisite(named: &Environment, gateway: Option<&Id<{ Kind::Machine }>>, routes: &[Addressed]) -> Option<DeploymentError> {
    let heartbeat = named.monitoring.as_ref()?.heartbeat.as_ref()?;
    let absent = named.collection.as_ref().and_then(|collection| collection.store.as_ref()).is_none();
    let central = central(named);
    let remote = workers(named, gateway, routes, heartbeat.every.into()).any(|(_, id, _)| Some(id) != central);
    (absent && remote).then(|| crate::suppliers::unsupported_by(named.id.name(), "a monitoring heartbeat across machines needs a shared observation store"))
}
