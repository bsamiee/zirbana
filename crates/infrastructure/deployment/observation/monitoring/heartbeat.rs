use core::{fmt::Display, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use jiff::Timestamp;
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
use zirbana_telemetry::metrics::{Instrument::Gauge, metrics, with_attributes};
use zirbana_telemetry::storage::{Query, SeriesFilter};
use zirbana_telemetry::{Batch, ServiceIdentity};

use super::Evaluator;
use super::evaluation::Absence;
use super::roles::Work;
use crate::errors::both;
use crate::observation::before;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::controllers::{Session, enrolled, observe_enrollment};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Leader {
    pub(super) session: Option<Session>,
    pub(super) former: Option<Uuid>,
    pub(super) through: Timestamp,
    pub(super) waiting: BTreeMap<Name, Waiting>,
    pub(super) reached: BTreeSet<Name>,
    pub(super) off: BTreeMap<Name, Timestamp>,
}

impl Leader {
    const FILE: &str = "leader.json";

    pub(super) async fn read(beside: &Path) -> Result<Self, DeploymentError> {
        let recorded = existing(fs_err::tokio::read(beside.with_file_name(Self::FILE)).await)?;
        Ok(recorded.map(|recorded| zirbana::decoding::read(&recorded)).transpose()?.unwrap_or_default())
    }

    pub(super) async fn revise(beside: &Path, next: impl FnOnce(Self) -> Self + Send + 'static) -> Result<(), DeploymentError> {
        let path = beside.with_file_name(Self::FILE);
        let revising = tokio::task::spawn_blocking(move || {
            let _lock = LockFile::new(path.with_added_extension("lock")).lock(Access::Exclusive)?;
            let recorded = existing(fs_err::read(&path))?.and_then(|recorded| zirbana::decoding::read(&recorded).ok());
            Ok(replace(&path, Some(0o600), serde_json::to_vec(&next(recorded.unwrap_or_default()))?.as_slice()).map(drop)?)
        });
        revising.await.map_err(std::io::Error::from)?
    }

    // --- [SESSIONS]

    pub(super) fn told(self, session: Option<Session>) -> Self { Self { session, former: self.session.map(|held| held.id).or(self.former), ..self } }

    fn followed(self, next: Self, hosts: &BTreeSet<Name>) -> Self {
        let session = next.session.filter(|session| self.session.is_some() || self.former != Some(session.id));
        let returned = self.off.into_iter().filter(|(machine, _)| hosts.contains(machine));
        Self { session, former: self.former, off: returned.chain(next.off).collect(), ..next }
    }

    // --- [MACHINES]

    pub(super) fn since(self, oldest: Timestamp) -> Self { if self.through >= oldest { self } else { Self { waiting: BTreeMap::new(), reached: BTreeSet::new(), ..self } } }

    pub(super) fn absence<'monitor>(&self, machine: &'monitor Name, latest: Option<Timestamp>, fresh: Timestamp, period: Duration) -> Option<Absence<'monitor>> {
        let off = self.off.get(machine).copied();
        let is_off = off.is_some_and(|at| at == self.through && latest <= Some(at));
        let silent = if self.reached.contains(machine) { DefaultAlert::CollectionLate } else { DefaultAlert::MachineSilent };
        let is_absent = is_off || latest.is_none_or(|at| at < fresh);
        is_absent.then(|| Absence { machine, rule: (!is_off).then_some(silent), since: latest.max(off), latest, period, recovery: self.waiting.get(machine).cloned() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn moved(context: &Context<'_>, main: &zirbana_state::Partition, preview: bool) -> Result<(), DeploymentError> {
    if enrolled(main).await?.is_none() {
        return Ok(());
    }
    let holder = context.run.claimant("refresh controller heartbeat after moving state");
    let scope = zirbana_state::Scope::default().reading([crate::state::environment_address()]);
    let refreshing = main.claim::<Address, Snapshot>(scope, &holder).await?.during(async |claim| {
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

pub(super) fn leader(enrollment: Uuid) -> String { format!("controller:{enrollment}") }
pub(super) fn unreachable(source: reqwest::Error) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, source.without_url()).during("contact the monitoring heartbeat receiver") }

impl Evaluator<'_> {
    const METRIC: &str = "monitoring.success";
    const WORKER: &str = "monitoring.worker";

    pub(super) async fn follow_leader(&self, next: Leader, is_healthy: bool) -> Result<(), DeploymentError> {
        let (session, through, hosts) = (next.session, next.through, self.measured().map_or_default(|(_, measurements)| measurements.hosts.clone()));
        Leader::revise(&self.settings.database, move |former| former.followed(next, &hosts)).await?;
        let Some(session) = session else { return Ok(()) };
        self.report(leader(session.id), through, is_healthy).await
    }

    pub(super) fn reporting(&self) -> ServiceIdentity { ServiceIdentity { name: Some(HostDuty::Monitor.to_string()), ..self.settings.origin() } }

    pub(super) async fn report(&self, worker: impl Display, through: Timestamp, succeeded: bool) -> Result<(), DeploymentError> {
        let measured = with_attributes([(Self::WORKER, worker.to_string())], [Gauge.integer(Self::METRIC, "1", u64::from(succeeded))]);
        let batch = Batch::new(self.reporting().attributes(), metrics(through, None, measured));
        Ok(self.observations.record(&batch, through, None).await.map(drop)?)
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
            ..Query::from(SeriesFilter { metric: Some(Self::METRIC.to_owned()), ..SeriesFilter::default() })
        };
        let (page, standings) = tokio::join!(self.observations.read(&query, through), self.standings(through));
        let (page, standings) = both(page.map_err(DeploymentError::from), standings)?;
        let excused = standings.iter().filter_map(|standing| standing.excused(&self.alerting.defaults)).collect::<BTreeSet<_>>();
        let latest = page.records.iter().filter_map(|series| Some((series.attributes.get(Self::WORKER)?.as_str()?, series.samples.last()?))).sorted_by_key(|(_, sample)| sample.at);
        let latest = latest.collect::<BTreeMap<_, _>>();
        Ok(required.iter().all(|(worker, oldest, performers)| {
            let is_met = latest.get(worker.as_str()).is_some_and(|sample| sample.value == Some(1.0) && sample.at >= *oldest);
            is_met || performers.iter().all(|machine| excused.contains(machine))
        }))
    }
}
