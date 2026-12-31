use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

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
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Project;
use zirbana_provisioning::record::Record;
use zirbana_service_manager::supervision::Scope;

use self::dispatch::{Dispatcher, POLL};
use self::execution::Hosts;
use self::journal::Runs;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::paths::EngineHome;
use crate::machines::daemons::UnitName;
use crate::operator::Context;
use crate::state::controllers::installed;
use crate::state::invocations::{Entry, Invocation, Key, Ledger, Timeline, Withdrawal, WorkloadRun};
use crate::state::work::Infrastructure;
use crate::state::work::registration::Registration;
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

fn registrations(state: &Snapshot) -> BTreeMap<Address, Registration> {
    let earliest = state.schedules_from().unwrap_or(Timestamp::MIN);
    let registered = state.records.iter().filter_map(|(address, record)| {
        let (registration, own) = (registration(record)?, record.current.as_ref()?);
        let release = address.parent().and_then(|app| state.current(&app.child(Segment::Release)));
        let credentials = release.unwrap_or(own).work.requirements().credentials.clone();
        Some((address.clone(), Registration { registered: registration.registered.max(earliest), credentials, ..registration.clone() }))
    });
    registered.collect()
}

// --- [RUNS]

impl Context<'_> {
    async fn dispatcher(&self) -> Result<Dispatcher<'_>, DeploymentError> { Ok(Dispatcher { context: self, ledger: Ledger::of(&self.partition().await?), schedules: |_| true }) }

    async fn is_dispatched(&self) -> Result<bool, DeploymentError> {
        match self.environment {
            local if local.is_local() => {
                let service = self.home().services().status(&UnitName::from(HostDuty::Workloads).id(&self.project, Scope::User)).await;
                Ok(service.is_ok_and(|status| status.is_some_and(|status| status.is_active())))
            }
            _ => Ok(self.document.state.is_some() && installed(&self.partition().await?).await?),
        }
    }

    pub async fn start_workload(&self, workload: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
        matches!(workload.segments(), [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]).ok_or_else(|| refused(workload, "cannot run on request"))?;
        let dispatcher = self.dispatcher().await?;
        let contention = ExponentialBuilder::default().with_max_delay(POLL).without_max_times().with_jitter();
        let running = self.run.bounded(async || {
            let requested = (|| dispatcher.request(workload, id)).retry(contention).when(|error: &DeploymentError| error.holder().is_some()).await?;
            if !requested.status.is_pending() {
                return Ok(requested);
            }
            let is_dispatched = self.is_dispatched().await?;
            loop {
                match dispatcher.follow(workload, id).await? {
                    Some(pending) if pending.status.is_pending() && !is_dispatched => sleep(POLL).await,
                    followed => break Ok::<_, DeploymentError>(followed.unwrap_or(requested)),
                }
            }
        });
        match running.await {
            Err(error) => {
                let recorded = self.run.bounded(async || journal::find(&dispatcher.ledger, workload, id).await.map_err(DeploymentError::from)).await.ok().flatten();
                recorded
                    .filter(|run| !run.status.is_pending())
                    .ok_or_else(|| error.during(format!("run {workload}. Once requested, its run {id} goes on, and the same command with --id {id} follows it")))
            }
            ended => ended,
        }
    }

    pub(crate) async fn advance_workload(&self, workload: &Address, id: Uuid) -> Result<(), DeploymentError> {
        if self.is_dispatched().await? {
            return Ok(());
        }
        self.dispatcher().await?.follow(workload, id).await.map(drop)
    }

    pub(crate) async fn dispatch_workloads(&self) -> Result<(), DeploymentError> { self.dispatcher().await?.turns().await }

    pub async fn workload_history(&self, workload: Address, limit: NonZero<usize>) -> Result<WorkloadHistory, DeploymentError> {
        let (state, ledger) = (self.state().await?, Ledger::of(&self.partition().await?));
        let runs = self.run.bounded(async || Ok::<_, DeploymentError>(journal::history(&ledger, &state.journal, &workload, limit).await?)).await?;
        let hosts = Hosts { context: self, state: &state };
        let observed = stream::iter(runs).map(async |(recorded, invocation)| {
            let Some(invocation) = invocation.filter(|invocation| invocation.container.is_some()) else { return Ok(recorded) };
            match self.run.bounded(async || hosts.execution(&invocation).observe().await).await {
                Ok(Some(status)) if !status.is_pending() => Ok(WorkloadRun { status, ..recorded }),
                Ok(_) => Ok(recorded),
                Err(error) if error.cancel().is_some() => Err(error),
                Err(error) => {
                    tracing::warn!(%workload, run = %recorded.id, %error, "could not read the host outcome, showing the journal entry");
                    Ok(recorded)
                }
            }
        });
        let runs = observed.buffered(self.run.parallel.get()).try_collect().await?;
        Ok(WorkloadHistory { environment: self.name().clone(), workload, runs })
    }

    // --- [WITHDRAWAL]

    pub(crate) async fn withdraw_workloads<T>(
        &self,
        state: &Snapshot,
        owners: Option<&BTreeSet<Address>>,
        keeps: impl Fn(&Address) -> bool,
        work: impl AsyncFnOnce() -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (ledger, hosts) = (Ledger::of(&self.partition().await?), Hosts { context: self, state });
        if owners.is_some_and(BTreeSet::is_empty) || !ledger.is_initialized().await? {
            return work().await;
        }
        let (scope, withdrawal) = owners.map_or_else(|| (zirbana_state::Scope::everything(), Withdrawal::Removed), |owners| (journal::scope(owners), Withdrawal::Recovery));
        let withdrawing = async |claim: &zirbana_state::Claim<Key, Entry>| {
            let workloads = Runs::all(claim).into_iter().filter(|runs| !keeps(&runs.workload)).collect::<Vec<_>>();
            self.run.bounded(async || hosts.drain(&workloads, withdrawal).await).await?;
            claim.require_current().await?;
            work().await
        };
        ledger.claim(scope, &self.host.claimant(format_args!("stop workloads for {withdrawal}"))).await?.during(withdrawing).await
    }

    // --- [QUESTIONS]

    pub(crate) async fn pending_workloads<T: Ord>(&self, select: impl Fn(&Invocation) -> Option<T>) -> Result<BTreeSet<T>, DeploymentError> {
        let timelines = journal::timelines(&Ledger::of(&self.partition().await?), &[]).await?;
        Ok(timelines.values().flat_map(Timeline::pending).filter_map(select).collect())
    }
}

pub(crate) async fn revisions(home: EngineHome<'_>, project: &Project) -> Result<Vec<Digest>, DeploymentError> {
    let (store, environment) = (ClaimStore::checkout(home, &project.name), literal!(Name, LOCAL));
    let registered = registrations(&store.read(&environment).await?);
    let timelines = journal::timelines(&Ledger::of(&store.environment(&environment)), &[]).await?;
    let queued = timelines.values().flat_map(Timeline::pending).map(|invocation| &invocation.registration);
    Ok(registered.values().chain(queued).filter_map(Registration::revision).cloned().collect())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::dispatch::{Local, drive_local};
pub(crate) use self::execution::Command;
