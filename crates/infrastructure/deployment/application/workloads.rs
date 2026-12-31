use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_docker::Project;
use zirbana_provisioning::record::Record;
use zirbana_service_manager::{ServiceId, supervision::Scope};
use zirbana_state::StateFailure;

use self::dispatch::{Dispatcher, POLL};
use self::execution::Hosts;
use self::journal::Journal;
use self::timeline::Observed;
use crate::DeploymentError;
use crate::continuity::writers;
use crate::errors::refused;
use crate::host::paths::EngineHome;
use crate::machines::daemons::UnitName;
use crate::operator::Context;
use crate::state::controllers::installed;
use crate::state::invocations::{Ledger, Status, Timeline, Withdrawal, WorkloadRun};
use crate::state::work::registration::{Executable, Registration};
use crate::state::work::workloads::Generation;
use crate::state::work::{Infrastructure, Secrets};
use crate::state::{ClaimStore, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod dispatch;
mod execution;
mod journal;
mod timeline;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("Runs of {workload} in {environment}\n{}", runs.iter().format(""))]
pub struct WorkloadHistory {
    pub environment: Name,
    pub workload: Address,
    pub runs: Vec<WorkloadRun>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REGISTRATIONS]

pub(crate) fn recorded(state: &Snapshot, address: &Address) -> bool { state.record(address).and_then(registration).is_some() }

fn registration(record: &Record<Infrastructure>) -> Option<&Registration> { record.outputs()?.secrets.registration() }

fn registrations(state: &Snapshot, named: Option<&Environment>) -> BTreeMap<Address, Registration> {
    let earliest = state.schedules_from().unwrap_or(Timestamp::MIN);
    let registered = state.records.iter().filter_map(|(address, record)| Some((address, record.current.as_ref()?))).flat_map(|(address, request)| {
        let secrets = request.outputs().map(|outputs| &outputs.secrets);
        let registrations = match (address.segments(), named) {
            ([Segment::App(_), Segment::Release], Some(_)) => secrets.into_iter().flat_map(Secrets::registrations).map(|(workload, registration)| (workload.clone(), registration)).collect::<Vec<_>>(),
            ([Segment::App(_), Segment::Process(_)], None) | ([Segment::Container(_) | Segment::Daemon(_)], _) =>
                secrets.and_then(Secrets::registration).map(|registration| (address.clone(), registration)).into_iter().collect(),
            _ => Vec::new(),
        };
        registrations.into_iter().map(move |(workload, registration)| {
            let credentials = request.work.requirements().credentials.clone();
            (workload, Registration { registered: registration.registered.max(earliest), credentials, ..registration.clone() })
        })
    });
    registered.collect()
}

// --- [RUNS]

impl Context<'_> {
    async fn dispatcher<'run>(&'run self, state: &'run Snapshot) -> Result<Dispatcher<'run>, DeploymentError> {
        Ok(Dispatcher { hosts: Hosts { context: self, state }, ledger: Ledger::of(&self.partition().await?), schedules: |_| true })
    }

    async fn is_dispatched(&self) -> Result<bool, DeploymentError> {
        match self.environment {
            Some(_) => Ok(self.document.state.is_some() && installed(&self.partition().await?).await?),
            None => {
                let service = self.home().services().status(&UnitName::from(HostDuty::Workloads).id(&self.project, Scope::User)).await;
                Ok(service.is_ok_and(|status| status.is_some_and(|status| status.is_active())))
            }
        }
    }

    pub async fn start_workload(&self, workload: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
        matches!(workload.segments(), [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]).ok_or_else(|| refused(workload, "cannot run on request"))?;
        let (run, state) = (self.run, Snapshot::default());
        let dispatcher = self.dispatcher(&state).await?;
        let recorded = async || run.bounded(async || journal::find(&dispatcher.ledger, workload, id).await.map_err(DeploymentError::from)).await.ok().flatten();
        let contention = ExponentialBuilder::default().with_max_delay(POLL).without_max_times().with_jitter();
        let is_contended = |error: &DeploymentError| matches!(error, DeploymentError::Store(StateFailure::Held { .. }));
        let requested = run.bounded(async || (|| dispatcher.request(workload, id)).retry(contention).when(is_contended).await).await;
        let queued = match requested {
            Ok(ended) if !ended.status.is_pending() => return Ok(ended),
            Ok(queued) => queued,
            Err(error) => return recorded().await.ok_or_else(|| error.during(format!("request {workload} with ID {id}. Retry using --id {id}"))),
        };
        let followed = run.bounded(async || {
            let is_dispatched = self.is_dispatched().await?;
            loop {
                match dispatcher.follow(workload, id).await? {
                    Some(pending) if pending.status.is_pending() && !is_dispatched => sleep(POLL).await,
                    followed => break Ok::<_, DeploymentError>(followed),
                }
            }
        });
        match followed.await {
            Ok(followed) => Ok(followed.unwrap_or(queued)),
            Err(error) => {
                let ended = recorded().await.filter(|run| !run.status.is_pending());
                ended.ok_or_else(|| error.during(format!("follow {workload}. Its run {id} goes on, and the same command with --id {id} follows it again")))
            }
        }
    }

    pub(crate) async fn advance_workload(&self, workload: &Address, id: Uuid) -> Result<(), DeploymentError> {
        if self.is_dispatched().await? {
            return Ok(());
        }
        self.dispatcher(&Snapshot::default()).await?.follow(workload, id).await.map(drop)
    }

    pub(crate) async fn dispatch_workloads(&self) -> Result<(), DeploymentError> { self.dispatcher(&Snapshot::default()).await?.turns().await }

    pub async fn workload_history(&self, workload: Address, limit: NonZero<usize>) -> Result<WorkloadHistory, DeploymentError> {
        let state = self.state().await?;
        let dispatcher = self.dispatcher(&state).await?;
        let runs = self.run.bounded(async || Ok::<_, DeploymentError>(journal::history(&dispatcher.ledger, &state.journal, &workload, limit).await?)).await?;
        let observed = stream::iter(runs).map(async |(recorded, invocation)| {
            let Some(invocation) = invocation.filter(|invocation| invocation.container.is_some()) else { return Ok(recorded) };
            match self.run.bounded(async || dispatcher.hosts.execution(&invocation).observe().await).await {
                Ok(Observed::Ended(status)) => Ok(WorkloadRun { status, ..recorded }),
                Ok(Observed::Awaiting | Observed::Unsupervised | Observed::Running(_)) => Ok(recorded),
                Err(error @ DeploymentError::Ended { .. }) => Err(error),
                Err(error) => {
                    tracing::warn!(%workload, run = %recorded.id, error = %Report::new(error), "could not read the host outcome, showing the journal entry");
                    Ok(recorded)
                }
            }
        });
        let runs = observed.buffered(self.run.parallel.get()).try_collect().await?;
        Ok(WorkloadHistory { environment: self.name(), workload, runs })
    }

    // --- [WITHDRAWAL]

    pub(crate) async fn pause_workloads(&self, state: &Snapshot, owners: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        if owners.is_empty() {
            return Ok(());
        }
        let is_affected = |workload: &Address| writers::of(workload).is_some_and(|owner| owners.contains(&owner));
        self.withdraw(state, journal::scope(owners), Withdrawal::Recovery, is_affected, async || Ok(())).await
    }

    pub(crate) async fn retire_workloads<T>(&self, state: &Snapshot, keeps: impl Fn(&Address) -> bool, removing: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.withdraw(state, zirbana_state::Scope::everything(), Withdrawal::Removed, |workload| !keeps(workload), removing).await
    }

    async fn withdraw<T>(
        &self,
        state: &Snapshot,
        scope: zirbana_state::Scope,
        withdrawal: Withdrawal,
        is_affected: impl Fn(&Address) -> bool,
        work: impl AsyncFnOnce() -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let dispatcher = self.dispatcher(state).await?;
        if !dispatcher.ledger.is_initialized().await? {
            return work().await;
        }
        let journal = Journal::open(&dispatcher.ledger, scope, &self.host.claimant(format_args!("stop workloads for {withdrawal}")), None).await?;
        let working = async {
            let workloads = journal.workloads().into_iter().filter(|runs| is_affected(&runs.workload)).collect::<Vec<_>>();
            self.run.bounded(async || dispatcher.drain(&workloads, withdrawal).await).await?;
            journal.admit().await?;
            work().await
        };
        let worked = working.await;
        journal.close(worked).await
    }

    // --- [QUESTIONS]

    async fn timelines(&self) -> Result<BTreeMap<Address, Timeline>, DeploymentError> { Ok(journal::timelines(&Ledger::of(&self.partition().await?), &[]).await?) }

    pub(crate) async fn pending_workloads<T: Ord>(&self, select: impl Fn(&WorkloadRun, &BTreeSet<Generation>) -> Option<T>) -> Result<BTreeSet<T>, DeploymentError> {
        Ok(self.timelines().await?.values().flat_map(Timeline::pending).filter_map(|invocation| select(&invocation.run, &invocation.registration.credentials)).collect())
    }

    pub(crate) async fn busy_machines(&self) -> Result<BTreeSet<Id<{ Kind::Machine }>>, DeploymentError> {
        self.pending_workloads(|run, _| run.target.clone().filter(|_| run.status != Status::Queued)?.try_as_machine()).await
    }

    pub(crate) async fn running_daemons(&self) -> Result<BTreeSet<ServiceId>, DeploymentError> {
        let timelines = self.timelines().await?;
        let daemons = timelines.values().flat_map(Timeline::pending).filter_map(|invocation| match &invocation.registration.executable {
            Executable::Daemon(daemon) => Some(ServiceId::new(invocation.name(), daemon.service.id.scope)),
            Executable::Container(_) => None,
        });
        Ok(daemons.collect())
    }
}

pub(crate) async fn revisions(home: EngineHome<'_>, project: &Project) -> Result<Vec<Digest>, DeploymentError> {
    let (store, environment) = (ClaimStore::checkout(home, &project.name), literal!(Name, LOCAL));
    let registered = registrations(&store.read(&environment).await?, None);
    let timelines = journal::timelines(&Ledger::of(&store.environment(&environment)), &[]).await?;
    let queued = timelines.values().flat_map(Timeline::pending).map(|invocation| &invocation.registration);
    Ok(registered.values().chain(queued).filter_map(Registration::revision).cloned().collect())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::dispatch::{Local, drive_local};
pub(crate) use self::execution::Command;
