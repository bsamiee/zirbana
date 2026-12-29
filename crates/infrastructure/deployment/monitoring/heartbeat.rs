use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::Environment;
use zirbana::daemon::MONITOR;
use zirbana::monitoring::Heartbeat;
use zirbana::names::{Endpoint, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::{existing, replacement};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_state::StateFailure;
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::{Query, QueryKind, QueryResult};
use zirbana_telemetry::{Batch, ServiceIdentity, TelemetryStore};

use super::{Message, Settings, central, evaluates_metrics, machines, observer, send};
use crate::DeploymentError;
use crate::controller::Enrollment;
use crate::host::{Host, Run};
use crate::inspection::Partition;
use crate::observation::collection;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::worker::settings_path;

// --- [VALUES] --------------------------------------------------------------------------

const METRIC: &str = "monitoring.success";
const WORKER: &str = "monitoring.worker";
const ENROLLMENT: &str = "controllers.json";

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

#[derive(Deserialize, Serialize)]
pub(crate) struct Leadership {
    revision: Uuid,
    enrollment: Option<Uuid>,
    lease: Duration,
}

impl Leadership {
    pub(super) async fn replace(self, path: &Path, expected: Option<Uuid>) -> Result<bool, DeploymentError> {
        let path = path.with_file_name(ENROLLMENT);
        tokio::task::spawn_blocking(move || {
            let _lock = Lock::acquire(&path.with_added_extension("lock"), Access::Exclusive)?;
            let prior = existing(fs_err::read(&path))?;
            let revision = prior.as_deref().map(zirbana::decoding::read::<Self>).transpose()?.map(|held| held.revision);
            let matches = revision == expected;
            if matches {
                replacement::create(&path, 0o600, serde_json::to_vec(&self)?.as_slice())?;
            }
            Ok(matches)
        })
        .await
        .map_err(std::io::Error::from)?
    }
}

pub(crate) enum Membership {
    Set(Option<Uuid>),
    Withdraw { id: Uuid, pending: Option<Uuid> },
}

impl Membership {
    pub(super) async fn write(self, machine: &Machine, path: &Path, lease: Duration, current: impl Future<Output = Result<(), StateFailure>>) -> Result<(), DeploymentError> {
        let file = path.with_file_name(ENROLLMENT);
        let prior = machine.read(&file, Privilege::Root).await?;
        let prior = prior.as_deref().map(zirbana::decoding::read::<Leadership>).transpose()?;
        current.await?;
        let enrollment = match self {
            Self::Set(active) => active,
            Self::Withdraw { id, pending } => {
                let active = prior.as_ref().and_then(|held| held.enrollment);
                active.is_none_or(|session| session == id || Some(session) == pending).ok_or_else(|| StateFailure::conflict(&file.display(), "requires a different controller enrollment"))?;
                None
            }
        };
        let next = Leadership { revision: Uuid::new_v4(), enrollment, lease };
        let update = Message::Membership { expected: prior.map(|held| held.revision), next };
        let replaced = send::<bool>(machine, path, &update).await?;
        replaced.ok_or_else(|| StateFailure::conflict(&file.display(), "controller enrollment changed during the heartbeat update").into())
    }
}

impl Health {
    pub(super) fn configure(operator: &Operator<'_>, named: &Environment, id: &Id<{ Kind::Machine }>, gateway: Option<&Id<{ Kind::Machine }>>, routes: &[Addressed], period: Duration) -> Option<Self> {
        let policy = named.monitoring.as_ref()?.heartbeat.as_ref()?;
        let shared = named.collection.as_ref().and_then(|collection| collection.store.as_ref()).filter(|store| store.on != *id);
        let report = (central(named) == Some(id)).then(|| Report {
            policy: policy.clone(),
            required: workers(named, gateway, routes, period).map(|(key, _, fresh)| (key, fresh)).collect(),
            shared: shared.map(|store| store.endpoint.clone()),
        });
        let forwarding = shared.map(|_| operator.project.name.clone());
        Some(Self { database: collection::path(&operator.project), forwarding, report })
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
        let membership = async || {
            let bytes = fs_err::tokio::read(settings.database.with_file_name(ENROLLMENT)).await?;
            Ok::<_, DeploymentError>(zirbana::decoding::read::<Leadership>(&bytes)?)
        };
        let horizon = report.required.values().copied().max().unwrap_or_default().max(membership().await?.lease);
        let through = Timestamp::now();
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
        let Leadership { enrollment, lease, .. } = membership().await?;
        let latest = records.iter().filter_map(|series| Some((series.attributes.get(WORKER)?.as_str()?, series.samples.last()?))).collect::<BTreeMap<_, _>>();
        let local = worker(&settings.machine, None);
        let now = Timestamp::now();
        let healthy = |key: &str, fresh: Duration| {
            latest.get(key).is_some_and(|sample| sample.value == Some(1.0) && now.duration_since(sample.at).unsigned_abs() <= fresh && (key != local || sample.at >= started))
        };
        Ok(enrollment.is_none_or(|id| healthy(&leader(id), lease)) && report.required.iter().all(|(key, fresh)| healthy(key, *fresh)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn leader(enrollment: Uuid) -> String { format!("controller:{enrollment}") }

pub(crate) async fn require_controller(
    operator: &Operator<'_>,
    state: &Snapshot,
    membership: Membership,
    lease: Duration,
    environment: impl Future<Output = Result<(), StateFailure>>,
    roster: &zirbana_state::Claim<String, Enrollment>,
) -> Result<(), DeploymentError> {
    let Some(named) = state.declared.as_deref().filter(|_| !state.is_stopped()) else { return Ok(()) };
    let Some(id) = central(named).filter(|_| named.monitoring.as_ref().is_some_and(|monitor| monitor.heartbeat.is_some())) else { return Ok(()) };
    let monitor = crate::changes::machine_address(id.name(), Some(Segment::Daemon(zirbana::literal!(Name, MONITOR))));
    let Some(_) = state.record(&monitor).filter(|record| !record.is_vacant()) else { return Ok(()) };
    let machine = super::connection(operator, named, state, id).await?;
    let current = async {
        environment.await?;
        roster.require_current().await
    };
    membership.write(&machine, &settings_path(&operator.project, MONITOR), lease, current).await
}

pub(crate) async fn moved(run: &Run, target: &Document, host: &Host, main: &zirbana_state::Environment, partition: &Partition) -> Result<(), DeploymentError> {
    if matches!(partition, Partition::PreviewIndex) || !crate::controller::has_enrollment(main).await? {
        return Ok(());
    }
    let holder = host.claimant("refresh controller heartbeat after moving state");
    let scope = zirbana_state::Scope::default().reading([crate::state::environment()]);
    let claim = main.claim::<Address, Snapshot>(scope, &holder).await?;
    let refresh = async {
        let mut state = Snapshot::from(claim.found());
        let Some(named) = state.declared.as_deref_mut() else { return Ok(()) };
        named.preview = matches!(partition, Partition::Preview(_));
        let operator = Operator::connecting(run, target, state.declared.as_deref(), host);
        crate::controller::observe_enrollment(main, &holder, async |enrollment, reader| {
            run.bounded(async || require_controller(&operator, &state, Membership::Set(enrollment), main.lease, claim.require_current(), reader).await).await
        })
        .await
    };
    DeploymentError::cleaned(refresh.await, claim.release().await.map_err(DeploymentError::from))
}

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
