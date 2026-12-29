use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use reqwest::Client;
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
use zirbana_filesystem::{existing, replace};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_state::StateFailure;
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::receive::{Limits, fetch};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::{Query, SeriesFilter};
use zirbana_telemetry::{Batch, ServiceIdentity, TelemetryStore};

use super::{Message, Settings, central, evaluates_metrics, machines, observer, send};
use crate::controller::Enrollment;
use crate::host::{Host, Run};
use crate::machines::daemons::settings_path;
use crate::observation::collection;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::{DeploymentError, FailureClass};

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

pub(super) struct Reporter<'settings> {
    settings: &'settings Settings,
    health: Option<(&'settings Health, TelemetryStore)>,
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
            let revision = prior.as_deref().map(zirbana::decoding::read::<Self>).transpose()?.map(|leadership| leadership.revision);
            let matches = revision == expected;
            if matches {
                replace(&path, Some(0o600), serde_json::to_vec(&self)?.as_slice())?;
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
                let active = prior.as_ref().and_then(|leadership| leadership.enrollment);
                active.is_none_or(|session| session == id || Some(session) == pending).ok_or_else(|| StateFailure::conflict(&file.display(), "requires a different controller enrollment"))?;
                None
            }
        };
        let next = Leadership { revision: Uuid::new_v4(), enrollment, lease };
        let update = Message::Membership { expected: prior.map(|leadership| leadership.revision), next };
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
}

impl<'settings> Reporter<'settings> {
    pub(super) fn new(settings: &'settings Settings) -> Self { Self { settings, health: settings.health.as_ref().map(|health| (health, TelemetryStore::new(&health.database))) } }

    pub(super) fn report(&self) -> Option<&'settings Report> { self.health.as_ref().and_then(|(health, _)| health.report.as_ref()) }

    fn origin(&self) -> ServiceIdentity { ServiceIdentity::new(self.settings.namespace.as_ref(), self.settings.environment.as_ref(), MONITOR) }

    pub(super) async fn record(&self, worker: String, through: Timestamp, succeeded: bool) -> Result<(), DeploymentError> {
        let Some((health, store)) = &self.health else { return Ok(()) };
        let series = Series { time: through, start: None, name: METRIC, unit: "1", instrument: Instrument::Gauge };
        let point = series.point(number(u64::from(succeeded)), [KeyValue::new(WORKER, worker)]);
        let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource_metrics(self.origin().attributes(), metrics([point]))] });
        store.record(&batch, through, None, health.forwarding.as_deref().as_slice()).await?;
        Ok(())
    }

    pub(super) async fn ping(&self, report: &Report, client: &Client, started: Timestamp) -> Result<(), DeploymentError> {
        if !self.is_ready(report, client, started).await? {
            return Ok(());
        }
        let status = client.post(report.policy.endpoint.as_ref().clone()).send().await.map_err(unreachable)?.status();
        status.is_success().ok_or_else(|| DeploymentError::Reported(format!("the monitoring heartbeat receiver returned HTTP {status}")))
    }

    async fn is_ready(&self, report: &Report, client: &Client, started: Timestamp) -> Result<bool, DeploymentError> {
        let Some((_, store)) = &self.health else { return Ok(false) };
        let leadership = async || {
            let bytes = fs_err::tokio::read(self.settings.database.with_file_name(ENROLLMENT)).await?;
            Ok::<_, DeploymentError>(zirbana::decoding::read::<Leadership>(&bytes)?)
        };
        let horizon = report.required.values().copied().fold(leadership().await?.lease, Duration::max);
        let through = Timestamp::now();
        let query = Query {
            origin: self.origin(),
            limit: Some(NonZero::<u32>::MAX),
            since: Some(through.saturating_sub(horizon).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            ..Query::from(SeriesFilter { metric: Some(METRIC.to_owned()), ..SeriesFilter::default() })
        };
        let page = match &report.shared {
            Some(shared) => fetch(client, shared.as_ref(), &query, Limits::default()).await?,
            None => store.read(&query, through).await?,
        };
        let Leadership { enrollment, lease, .. } = leadership().await?;
        let latest = page.records.iter().filter_map(|series| Some((series.attributes.get(WORKER)?.as_str()?, series.samples.last()?))).collect::<BTreeMap<_, _>>();
        let own = worker(&self.settings.machine, None);
        let now = Timestamp::now();
        let is_healthy = |worker: &str, fresh_for: Duration| {
            latest.get(worker).is_some_and(|sample| sample.value == Some(1.0) && now.duration_since(sample.at).unsigned_abs() <= fresh_for && (worker != own || sample.at >= started))
        };
        Ok(enrollment.is_none_or(|enrollment| is_healthy(&leader(enrollment), lease)) && report.required.iter().all(|(worker, fresh_for)| is_healthy(worker, *fresh_for)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn leader(enrollment: Uuid) -> String { format!("controller:{enrollment}") }

pub(super) fn unreachable(source: reqwest::Error) -> DeploymentError { DeploymentError::foreign(FailureClass::Unavailable, source.without_url()).during("contact the monitoring heartbeat receiver") }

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

pub(crate) async fn moved(run: &Run, target: &Document, host: &Host, main: &zirbana_state::Environment, preview: bool) -> Result<(), DeploymentError> {
    if !crate::controller::has_enrollment(main).await? {
        return Ok(());
    }
    let holder = host.claimant("refresh controller heartbeat after moving state");
    let scope = zirbana_state::Scope::default().reading([crate::state::environment_address()]);
    let claim = main.claim::<Address, Snapshot>(scope, &holder).await?;
    let refresh = async {
        let mut state = Snapshot::from(claim.found());
        let Some(named) = state.declared.as_deref_mut() else { return Ok(()) };
        named.preview = preview;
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
    (absent && remote).then(|| crate::accounts::suppliers::unsupported_by(named.id.name(), "a monitoring heartbeat across machines needs a shared observation store"))
}
