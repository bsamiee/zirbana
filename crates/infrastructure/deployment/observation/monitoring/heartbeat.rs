use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::Environment;
use zirbana::daemon::HostDuty;
use zirbana::monitoring::{Heartbeat, Indicator};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_filesystem::{existing, replace};
use zirbana_provisioning::record::Waiting;
use zirbana_state::StateFailure;
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::{Query, SeriesFilter};
use zirbana_telemetry::{Batch, ServiceIdentity};

use super::roles::{Roles, installed_judges, machines};
use super::{Message, Monitor, ROUTES, send};
use crate::errors::both;
use crate::host::{Host, Run};
use crate::machines::daemons::settings_path;
use crate::observation::{FRESH_PERIODS, collection};
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::state::Snapshot;
use crate::state::controllers::{Duty, Failure, Session, UnmetDemand, has_enrollment, observe_enrollment};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const METRIC: &str = "monitoring.success";
const WORKER: &str = "monitoring.worker";
const LEADERSHIP: &str = "leadership.json";
const MACHINES: &str = "machines.json";
pub(super) const EVALUATION: &str = "evaluation";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(super) struct Report {
    pub(super) policy: Heartbeat,
    required: BTreeMap<String, Required>,
}

#[derive(Deserialize, Serialize)]
struct Required {
    within: Duration,
    only_on: Option<Name>,
}

impl Report {
    pub(super) fn new(named: &Environment, roles: &Roles<'_>, id: &Id<{ Kind::Machine }>, has_routes: bool) -> Option<Self> {
        let policy = named.monitoring.as_ref()?.heartbeat.as_ref().filter(|_| roles.judges.contains(&id))?.clone();
        let period = collection::period(named);
        let required = |within: Duration, performers: &[&Id<{ Kind::Machine }>]| {
            let is_replaced_at_once = performers.len() > 1 && performers.iter().all(|machine| roles.is_store(machine));
            let within = if is_replaced_at_once { within } else { within.max(period.saturating_mul(FRESH_PERIODS + 1)) };
            Required { within, only_on: performers.iter().exactly_one().ok().map(|only| only.name().clone()) }
        };
        let evaluation = (EVALUATION.to_owned(), Required { within: period.saturating_mul(2), only_on: None });
        let routes = has_routes.then(|| (ROUTES.to_owned(), required(period.saturating_mul(2), &roles.probers)));
        let objectives = named.objectives.iter().map(|objective| {
            let (cadence, answer) = match objective.of {
                Indicator::Probe { every, timeout, .. } => (every.into(), timeout.unwrap_or(every).into()),
                Indicator::Requests { .. } => (period, period),
            };
            let within = cadence.saturating_add(answer).saturating_add(cadence);
            (worker(&objective.name), required(within, &roles.performers(objective)))
        });
        Some(Self { policy, required: iter::once(evaluation).chain(routes).chain(objectives).collect() })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(super) enum Leadership {
    Held(Session),
    Vacant { former: Option<Uuid> },
}

impl Leadership {
    const fn session(self) -> Option<Session> {
        match self {
            Self::Held(session) => Some(session),
            Self::Vacant { .. } => None,
        }
    }

    pub(super) const fn told(self, session: Option<Session>) -> Self {
        match (session, self) {
            (Some(session), _) => Self::Held(session),
            (None, Self::Held(Session { id, .. })) => Self::Vacant { former: Some(id) },
            (None, vacant @ Self::Vacant { .. }) => vacant,
        }
    }

    fn reported(self, session: Session) -> Self {
        match self {
            Self::Vacant { former: Some(former) } if former == session.id => self,
            Self::Held(_) | Self::Vacant { .. } => Self::Held(session),
        }
    }

    fn decode(recorded: Option<Vec<u8>>) -> Result<Self, DeploymentError> { Ok(recorded.map(|recorded| zirbana::decoding::read(&recorded)).transpose()?.unwrap_or(Self::Vacant { former: None })) }

    async fn read(beside: &Path) -> Result<Self, DeploymentError> { Self::decode(existing(fs_err::tokio::read(beside.with_file_name(LEADERSHIP)).await)?) }

    pub(super) async fn revise(beside: &Path, next: impl FnOnce(Self) -> Self + Send + 'static) -> Result<(), DeploymentError> {
        let path = beside.with_file_name(LEADERSHIP);
        let revising = tokio::task::spawn_blocking(move || {
            let _lock = LockFile::new(path.with_added_extension("lock")).lock(Access::Exclusive)?;
            let recorded = existing(fs_err::read(&path))?;
            let is_recorded = recorded.is_some();
            let held = Self::decode(recorded)?;
            let next = next(held);
            if is_recorded && next == held { Ok(()) } else { Ok(replace(&path, Some(0o600), serde_json::to_vec(&next)?.as_slice()).map(drop)?) }
        });
        revising.await.map_err(std::io::Error::from)?
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Machines {
    through: Timestamp,
    pub(super) waiting: BTreeMap<Name, Waiting>,
    pub(super) reached: BTreeSet<Name>,
    off: BTreeMap<Name, Timestamp>,
}

impl Machines {
    async fn recorded(database: &Path) -> Result<Self, DeploymentError> {
        let recorded = existing(fs_err::tokio::read(database.with_file_name(MACHINES)).await)?;
        Ok(recorded.and_then(|contents| zirbana::decoding::read(&contents).ok()).unwrap_or_default())
    }

    pub(super) async fn read(database: &Path, since: Timestamp) -> Result<Self, DeploymentError> {
        let recorded = Self::recorded(database).await?;
        Ok(if recorded.through >= since { recorded } else { Self { waiting: BTreeMap::new(), reached: BTreeSet::new(), ..recorded } })
    }

    pub(super) fn last_off(&self, machine: &str) -> Option<Timestamp> { self.off.get(machine).copied() }

    pub(super) fn is_off(&self, machine: &str, latest: Option<Timestamp>) -> bool { self.last_off(machine).is_some_and(|at| at == self.through && latest <= Some(at)) }

    async fn write(self, database: &Path) -> Result<(), DeploymentError> {
        let (path, contents) = (database.with_file_name(MACHINES), serde_json::to_vec(&self)?);
        Ok(tokio::task::spawn_blocking(move || replace(&path, Some(0o600), contents.as_slice())).await.map_err(std::io::Error::from)??)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ControllerHealth {
    pub session: Session,
    pub through: Timestamp,
    pub failures: BTreeMap<Duty, Failure>,
    pub unmet: BTreeMap<Address, UnmetDemand>,
    pub waiting: BTreeMap<Name, Waiting>,
}

impl ControllerHealth {
    pub(super) async fn record(self, monitor: &Monitor<'_>, reached: BTreeSet<Name>, off: BTreeSet<Name>) -> Result<(), DeploymentError> {
        let (Self { session, through, failures, waiting, .. }, database) = (self, &monitor.settings.database);
        Leadership::revise(database, move |held| held.reported(session)).await?;
        monitor.report(leader(session.id), through, failures.is_empty()).await?;
        let is_collected = |machine: &Name| monitor.alerting.measurements.iter().any(|sources| sources.hosts.contains::<str>(machine.as_ref()));
        let returned = Machines::recorded(database).await?.off.into_iter().filter(|(machine, _)| is_collected(machine));
        let off = returned.chain(off.into_iter().map(|machine| (machine, through))).collect();
        Machines { through, waiting, reached, off }.write(database).await
    }
}

impl Monitor<'_> {
    pub(super) fn reporting(&self) -> ServiceIdentity { ServiceIdentity::new(self.settings.backend.as_ref(), self.settings.environment.as_ref(), HostDuty::Monitor.into_str()) }

    pub(super) async fn report(&self, worker: String, through: Timestamp, succeeded: bool) -> Result<(), DeploymentError> {
        let series = Series { time: through, start: None, name: METRIC, unit: "1", instrument: Instrument::Gauge };
        let point = series.point(number(u64::from(succeeded)), [KeyValue::new(WORKER, worker)]);
        let batch = Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource_metrics(self.reporting().attributes(), metrics([point]))] });
        self.publish(&batch, through).await
    }

    pub(super) async fn publish(&self, batch: &Batch, at: Timestamp) -> Result<(), DeploymentError> {
        let peers = self.settings.peers();
        Ok(self.observations.record(batch, at, None, &peers.keys().map(String::as_str).collect::<Vec<_>>()).await.map(drop)?)
    }

    pub(super) async fn ping(&self, report: &Report, client: &Client, started: Timestamp) -> Result<(), DeploymentError> {
        if !self.is_ready(report, started).await? {
            return Ok(());
        }
        let status = client.post(report.policy.endpoint.as_ref().clone()).send().await.map_err(unreachable)?.status();
        status.is_success().ok_or_else(|| DeploymentError::reported(Some(status).into(), format!("the monitoring heartbeat receiver returned HTTP {status}")))
    }

    async fn is_ready(&self, report: &Report, started: Timestamp) -> Result<bool, DeploymentError> {
        let session = async || Ok::<_, DeploymentError>(Leadership::read(&self.settings.database).await?.session());
        let horizon = report.required.values().map(|required| required.within).fold(session().await?.map_or_default(|session| session.lease), Duration::max);
        let through = Timestamp::now();
        let query = Query {
            origin: self.reporting(),
            limit: Some(NonZero::<u32>::MAX),
            since: Some(through.saturating_sub(horizon).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            ..Query::from(SeriesFilter { metric: Some(METRIC.to_owned()), ..SeriesFilter::default() })
        };
        let (page, excused) = tokio::join!(self.observations.read(&query, through), self.excused(through));
        let (page, excused) = both(page.map_err(DeploymentError::from), excused)?;
        let session = session().await?;
        let latest = page.records.iter().filter_map(|series| Some((series.attributes.get(WORKER)?.as_str()?, series.samples.last()?))).sorted_by_key(|(_, sample)| sample.at);
        let latest = latest.collect::<BTreeMap<_, _>>();
        let now = Timestamp::now();
        let is_healthy = |worker: &str, fresh_for: Duration| {
            latest.get(worker).is_some_and(|sample| sample.value == Some(1.0) && now.duration_since(sample.at).unsigned_abs() <= fresh_for && (worker != EVALUATION || sample.at >= started))
        };
        let is_led = session.is_none_or(|session| is_healthy(&leader(session.id), session.lease));
        let is_met = |(worker, Required { within, only_on }): (&String, &Required)| only_on.as_ref().is_some_and(|machine| excused.contains::<str>(machine.as_ref())) || is_healthy(worker, *within);
        Ok(is_led && report.required.iter().all(is_met))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn leader(enrollment: Uuid) -> String { format!("controller:{enrollment}") }

pub(super) fn unreachable(source: reqwest::Error) -> DeploymentError { DeploymentError::foreign(FailureClass::Unavailable, source.without_url()).during("contact the monitoring heartbeat receiver") }

pub(crate) async fn tell_leadership(operator: &Operator<'_>, state: &Snapshot, session: Option<Session>, current: impl AsyncFn() -> Result<(), StateFailure>) -> Vec<DeploymentError> {
    let Some(named) = state.declared.as_deref().filter(|named| !state.is_stopped() && named.monitoring.as_ref().is_some_and(|monitor| monitor.heartbeat.is_some())) else { return Vec::new() };
    let settings = settings_path(&operator.project, HostDuty::Monitor.into_str());
    let told = each(installed_judges(named, state).into_iter().filter(|id| !state.is_down(id.name())), operator.parallel, async |id| {
        let telling = async {
            let machine = super::connection(operator, named, state, id).await?;
            current().await?;
            send::<()>(&machine, &settings, &Message::Leadership(session)).await
        };
        telling.await.map_err(|error: DeploymentError| error.during(format!("tell the monitor on {id} who leads")))
    });
    told.await.into_iter().filter_map(Result::err).collect()
}

pub(crate) async fn moved(run: &Run, target: &Document, host: &Host, main: &zirbana_state::Partition, preview: bool) -> Result<(), DeploymentError> {
    if !has_enrollment(main).await? {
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
        observe_enrollment(main, &holder, async |session, reader| {
            let current = async || {
                claim.require_current().await?;
                reader.require_current().await
            };
            run.bounded(async || DeploymentError::all(tell_leadership(&operator, &state, session, current).await)).await
        })
        .await
    };
    DeploymentError::cleaned(refresh.await, claim.release().await.map_err(DeploymentError::from))
}

pub(super) fn worker(objective: &Name) -> String { format!("objective:{objective}") }

pub(crate) fn heartbeat_prerequisite(named: &Environment) -> Option<DeploymentError> {
    named.monitoring.as_ref()?.heartbeat.as_ref()?;
    let is_apart = collection::stores(named).next().is_none() && machines(named).nth(1).is_some();
    is_apart.then(|| crate::errors::unsupported_by(named.id.name(), "a monitoring heartbeat across machines needs a shared observation store"))
}
