use core::{fmt::Display, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::monitoring::{DefaultAlert, Heartbeat};
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts::Status;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_filesystem::{existing, replace};
use zirbana_provisioning::record::Waiting;
use zirbana_telemetry::metrics::{Instrument, Observation, metrics, number};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::{Query, SeriesFilter};
use zirbana_telemetry::{Batch, ServiceIdentity};

use super::Evaluator;
use super::evaluation::{Absence, Silence};
use super::roles::Work;
use crate::errors::both;
use crate::observation::before;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::controllers::{Duty, Failure, Session, UnmetDemand, has_enrollment, observe_enrollment};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const METRIC: &str = "monitoring.success";
const WORKER: &str = "monitoring.worker";
const LEADER: &str = "leader.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Leader {
    session: Option<Session>,
    former: Option<Uuid>,
    through: Timestamp,
    waiting: BTreeMap<Name, Waiting>,
    reached: BTreeSet<Name>,
    off: BTreeMap<Name, Timestamp>,
}

impl Leader {
    pub(super) async fn read(beside: &Path) -> Result<Self, DeploymentError> {
        let recorded = existing(fs_err::tokio::read(beside.with_file_name(LEADER)).await)?;
        Ok(recorded.map(|recorded| zirbana::decoding::read(&recorded)).transpose()?.unwrap_or_default())
    }

    pub(super) async fn revise(beside: &Path, next: impl FnOnce(Self) -> Self + Send + 'static) -> Result<(), DeploymentError> {
        let path = beside.with_file_name(LEADER);
        let revising = tokio::task::spawn_blocking(move || {
            let _lock = LockFile::new(path.with_added_extension("lock")).lock(Access::Exclusive)?;
            let recorded = existing(fs_err::read(&path))?.and_then(|recorded| zirbana::decoding::read(&recorded).ok());
            Ok(replace(&path, Some(0o600), serde_json::to_vec(&next(recorded.unwrap_or_default()))?.as_slice()).map(drop)?)
        });
        revising.await.map_err(std::io::Error::from)?
    }

    // --- [SESSIONS]

    pub(super) fn told(self, session: Option<Session>) -> Self { Self { session, former: self.session.map(|held| held.id).or(self.former), ..self } }

    fn reported(&self, session: Session) -> Option<Session> { Some(session).filter(|session| self.session.is_some() || self.former != Some(session.id)) }

    // --- [MACHINES]

    pub(super) fn since(self, oldest: Timestamp) -> Self { if self.through >= oldest { self } else { Self { waiting: BTreeMap::new(), reached: BTreeSet::new(), ..self } } }

    pub(super) fn absence<'monitor>(&self, machine: &'monitor Name, latest: Option<Timestamp>, fresh: Timestamp, period: Duration) -> Option<Absence<'monitor>> {
        let off = self.off.get(machine).copied();
        let is_off = off.is_some_and(|at| at == self.through && latest <= Some(at));
        let rule = if self.reached.contains(machine) { DefaultAlert::CollectionLate } else { DefaultAlert::MachineSilent };
        let silence = (!is_off).then(|| Silence { rule, since: latest.max(off), latest, period, recovery: self.waiting.get(machine).cloned() });
        (is_off || latest.is_none_or(|at| at < fresh)).then_some(Absence { machine, silence })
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
    pub(super) async fn record(self, monitor: &Evaluator<'_>, reached: BTreeSet<Name>, off: BTreeSet<Name>) -> Result<(), DeploymentError> {
        let Self { session, through, failures, waiting, .. } = self;
        let collected = monitor.measured().map_or_default(|(_, measurements)| measurements.hosts.clone());
        let revising = Leader::revise(&monitor.settings.database, move |former| {
            let session = former.reported(session);
            let returned = former.off.into_iter().filter(|(machine, _)| collected.contains(machine));
            let off = returned.chain(off.into_iter().map(|machine| (machine, through))).collect();
            Leader { session, former: former.former, through, waiting, reached, off }
        });
        revising.await?;
        monitor.report(leader(session.id), through, failures.is_empty()).await
    }
}

impl Evaluator<'_> {
    pub(super) fn reporting(&self) -> ServiceIdentity { ServiceIdentity { name: Some(HostDuty::Monitor.to_string()), ..self.settings.origin() } }

    pub(super) async fn report(&self, worker: impl Display, through: Timestamp, succeeded: bool) -> Result<(), DeploymentError> {
        let reading = (METRIC, "1", Instrument::Gauge, Some(number(succeeded.into())));
        let points = Observation { time: through, start: None }.points([KeyValue::new(WORKER, worker.to_string())], [reading]);
        self.publish(&resource_metrics(self.reporting().attributes(), metrics(points)).into(), through).await
    }

    pub(super) async fn publish(&self, batch: &Batch, at: Timestamp) -> Result<(), DeploymentError> {
        let peers = self.settings.peers().collect::<Vec<_>>();
        Ok(self.observations.record(batch, at, None, &peers.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>()).await.map(drop)?)
    }

    pub(super) async fn ping(&self, Heartbeat { endpoint, .. }: &Heartbeat, client: &Client, started: Timestamp) -> Result<(), DeploymentError> {
        if !self.is_ready(started).await? {
            return Ok(());
        }
        let status = client.post(endpoint.as_ref().clone()).send().await.map_err(unreachable)?.status();
        status.is_success().ok_or_else(|| DeploymentError::reported(Status::from(status).kind().into(), format!("the monitoring heartbeat receiver returned HTTP {status}")))
    }

    async fn is_ready(&self, started: Timestamp) -> Result<bool, DeploymentError> {
        let (settings, through) = (self.settings, Timestamp::now());
        let led = Leader::read(&settings.database).await?.session.map(|session| (leader(session.id), before(through, session.lease, 1), slice::from_ref(&settings.host)));
        let required = self.alerting.works.iter().map(|Work { task, within, performers }| {
            let anew = task.try_as_evaluation_ref().map(|_| started);
            (task.to_string(), before(through, *within, 1).max(anew.unwrap_or(Timestamp::MIN)), performers.as_slice())
        });
        let required = required.chain(led).collect::<Vec<_>>();
        let query = Query {
            origin: self.reporting(),
            since: required.iter().map(|(_, oldest, _)| *oldest).min(),
            until: Some(through),
            ..Query::from(SeriesFilter { metric: Some(METRIC.to_owned()), ..SeriesFilter::default() })
        };
        let (page, standings) = tokio::join!(self.observations.read(&query, through), self.standings(through));
        let (page, standings) = both(page.map_err(DeploymentError::from), standings)?;
        let excused = standings.iter().filter_map(|standing| standing.excused(&self.alerting.defaults)).collect::<BTreeSet<_>>();
        let latest = page.records.iter().filter_map(|series| Some((series.attributes.get(WORKER)?.as_str()?, series.samples.last()?))).sorted_by_key(|(_, sample)| sample.at);
        let latest = latest.collect::<BTreeMap<_, _>>();
        Ok(required.iter().all(|(worker, oldest, performers)| {
            let is_met = latest.get(worker.as_str()).is_some_and(|sample| sample.value == Some(1.0) && sample.at >= *oldest);
            is_met || performers.iter().all(|machine| excused.contains(machine))
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn leader(enrollment: Uuid) -> String { format!("controller:{enrollment}") }

pub(super) fn unreachable(source: reqwest::Error) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, source.without_url()).during("contact the monitoring heartbeat receiver") }

pub(crate) async fn moved(context: &Context<'_>, main: &zirbana_state::Partition, preview: bool) -> Result<(), DeploymentError> {
    if !has_enrollment(main).await? {
        return Ok(());
    }
    let holder = context.host.claimant("refresh controller heartbeat after moving state");
    let scope = zirbana_state::Scope::default().reading([crate::state::environment_address()]);
    let refreshing = main.claim::<Address, Snapshot>(scope, &holder).during(async |claim| {
        let mut state = Snapshot::from(claim.found());
        state.declared.iter_mut().for_each(|named| named.preview = preview);
        let Some(operator) = state.declared.as_deref().map(|named| context.recorded(named)) else { return Ok(()) };
        observe_enrollment(main, &holder, async |session, reader| {
            let current = async || {
                claim.require_current().await?;
                reader.require_current().await
            };
            context.run.bounded(async || DeploymentError::all(operator.monitors(&state).tell_leadership(session, current).await)).await
        })
        .await
    });
    refreshing.await
}
