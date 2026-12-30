use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use oci_spec::image::Digest;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_provisioning::record::Record;
use zirbana_service_manager::{ServiceId, supervision::Scope};
use zirbana_state::StateFailure;

use self::dispatch::{Dispatcher, POLL, service_name};
use self::execution::Hosts;
use self::journal::Journal;
use crate::DeploymentError;
use crate::continuity::replacement;
use crate::errors::refused;
use crate::host::Run;
use crate::host::paths::EngineHome;
use crate::machines::daemons::manager;
use crate::operator::Operator;
use crate::state::invocations::{Ledger, Skip, Status, Stop, Timeline, WorkloadRun};
use crate::state::work::registration::{Executable, Registration};
use crate::state::work::{Infrastructure, Secrets, Settled};
use crate::state::{ClaimStore, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod dispatch;
mod execution;
mod journal;
mod timeline;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WITHDRAWALS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Withdrawal {
    Removed,
    Recovery,
}

impl From<Withdrawal> for Skip {
    fn from(withdrawal: Withdrawal) -> Self {
        match withdrawal {
            Withdrawal::Removed => Self::Removed,
            Withdrawal::Recovery => Self::Recovery,
        }
    }
}

impl From<Withdrawal> for Stop {
    fn from(withdrawal: Withdrawal) -> Self {
        match withdrawal {
            Withdrawal::Removed => Self::Removed,
            Withdrawal::Recovery => Self::Recovery,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REGISTRATIONS]

pub(crate) fn recorded(state: &Snapshot, address: &Address) -> bool { state.record(address).and_then(registration).is_some() }

fn registration(record: &Record<Infrastructure>) -> Option<&Registration> { record.settled()?.secrets.registration() }

fn registrations(state: &Snapshot, named: Option<&Environment>) -> BTreeMap<Address, Registration> {
    let earliest = state.schedules_from().unwrap_or(Timestamp::MIN);
    let registered = state.records.iter().filter_map(|(address, record)| Some((address, record.current.as_ref()?))).flat_map(|(address, request)| {
        let secrets = request.settled().map(|settled| &settled.secrets);
        let registrations = match (address.segments(), named) {
            ([Segment::App(_), Segment::Release], Some(_)) => secrets.into_iter().flat_map(Secrets::registrations).map(|(workload, registration)| (workload.clone(), registration)).collect::<Vec<_>>(),
            ([Segment::App(_), Segment::Process(_)], None) | ([Segment::Container(_) | Segment::Daemon(_)], _) =>
                secrets.and_then(Secrets::registration).map(|registration| (address.clone(), registration)).into_iter().collect(),
            _ => Vec::new(),
        };
        registrations.into_iter().map(move |(workload, registration)| {
            let credentials = request.work.credentials().cloned().unwrap_or_default();
            (workload, Registration { registered: registration.registered.max(earliest), credentials, ..registration.clone() })
        })
    });
    registered.collect()
}

// --- [REQUESTS]

async fn is_dispatched(operator: &Operator<'_>) -> Result<bool, DeploymentError> {
    match operator.environment {
        Some(_) => Ok(operator.document.state.is_some() && crate::state::controllers::installed(&operator.store().await?.environment(&operator.name())).await?),
        None => {
            let service = manager(Machine::LOCAL, &operator.host.home).status(&ServiceId::new(service_name(&operator.project), Scope::User)).await;
            Ok(service.is_ok_and(|status| status.is_some_and(|status| status.is_active())))
        }
    }
}

pub(crate) async fn start(run: &Run, operator: &Operator<'_>, workload: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
    matches!(workload.segments(), [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]).ok_or_else(|| refused(workload, "cannot run on request"))?;
    let (store, environment, state) = (run.bounded(async || operator.store().await).await?, operator.name(), Snapshot::default());
    let ledger = Ledger::of(&store.environment(&environment));
    let dispatcher = Dispatcher::new(run, operator, (store, &environment), &ledger, &state);
    let recorded = async || run.bounded(async || journal::find(&ledger, workload, id).await.map_err(DeploymentError::from)).await.ok().flatten();
    let contention = ExponentialBuilder::default().with_max_delay(POLL).without_max_times().with_jitter();
    let is_contended = |error: &DeploymentError| matches!(error, DeploymentError::Store(StateFailure::Held { .. }));
    let requested = run.bounded(async || (|| dispatcher.request(run, workload, id)).retry(contention).when(is_contended).await).await;
    let queued = match requested {
        Ok(ended) if !ended.status.is_pending() => return Ok(ended),
        Ok(queued) => queued,
        Err(error) => return recorded().await.ok_or_else(|| error.during(format!("request {workload} with ID {id}. Retry using --id {id}"))),
    };
    let followed = run.bounded(async || {
        let is_dispatched = is_dispatched(operator).await?;
        loop {
            match dispatcher.follow(run, workload, id).await? {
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

pub(crate) async fn wait_until_ended(run: &Run, operator: &Operator<'_>, workload: &Address, id: Uuid) -> Result<(), DeploymentError> {
    let (store, environment, state) = (operator.store().await?, operator.name(), Snapshot::default());
    let ledger = Ledger::of(&store.environment(&environment));
    let (dispatcher, is_dispatched) = (Dispatcher::new(run, operator, (store, &environment), &ledger, &state), is_dispatched(operator).await?);
    loop {
        if !is_dispatched {
            dispatcher.follow(run, workload, id).await?;
        }
        if journal::find(&ledger, workload, id).await?.is_none_or(|recorded| !recorded.status.is_pending()) {
            return Ok(());
        }
        sleep(POLL).await;
    }
}

pub(crate) async fn history(run: &Run, operator: &Operator<'_>, workload: &Address, limit: NonZero<usize>) -> Result<Vec<WorkloadRun>, DeploymentError> {
    let reading = run.bounded(async || {
        let state = operator.state().await?;
        let runs = journal::history(&Ledger::of(&operator.store().await?.environment(&operator.name())), &state.journal, workload, limit).await?;
        Ok::<_, DeploymentError>((state, runs))
    });
    let (state, runs) = reading.await?;
    let hosts = Hosts::new(operator, &state);
    let observed = stream::iter(runs).map(async |(recorded, invocation)| {
        let Some(invocation) = invocation.filter(|invocation| invocation.container.is_some()) else { return Ok(recorded) };
        match run.bounded(async || hosts.execution(&invocation).outcome().await).await {
            Ok(outcome) => Ok(outcome.map_or(recorded.clone(), |status| WorkloadRun { status, ..recorded })),
            Err(error @ DeploymentError::Ended { .. }) => Err(error),
            Err(error) => {
                tracing::warn!(%workload, run = %recorded.id, error = %Report::new(error), "could not read the host outcome, showing the journal entry");
                Ok(recorded)
            }
        }
    });
    observed.buffered(run.parallel.get()).try_collect().await
}

// --- [WITHDRAWAL]

pub(crate) async fn pause(run: &Run, operator: &Operator<'_>, state: &Snapshot, owners: &BTreeSet<Address>) -> Result<(), DeploymentError> {
    if owners.is_empty() {
        return Ok(());
    }
    let is_affected = |workload: &Address| replacement::writer(workload).is_some_and(|owner| owners.contains(&owner));
    withdraw(run, operator, state, (journal::scope(owners), Withdrawal::Recovery), is_affected, async || Ok(())).await
}

pub(crate) async fn retire<T>(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    keeps: impl Fn(&Address) -> bool,
    removing: impl AsyncFnOnce() -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    withdraw(run, operator, state, (zirbana_state::Scope::everything(), Withdrawal::Removed), |workload| !keeps(workload), removing).await
}

async fn withdraw<T>(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    (scope, withdrawal): (zirbana_state::Scope, Withdrawal),
    is_affected: impl Fn(&Address) -> bool,
    work: impl AsyncFnOnce() -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let (store, environment) = (operator.store().await?, operator.name());
    let ledger = Ledger::of(&store.environment(&environment));
    if !ledger.is_initialized().await? {
        return work().await;
    }
    let journal = Journal::open(&ledger, scope, &operator.host.claimant(format_args!("stop workloads for {}", Stop::from(withdrawal))), None).await?;
    let working = async {
        let workloads = journal.workloads().into_iter().filter(|runs| is_affected(&runs.workload)).collect::<Vec<_>>();
        let dispatcher = Dispatcher::new(run, operator, (store, &environment), &ledger, state);
        run.bounded(async || dispatcher.drain(run, &workloads, withdrawal).await).await?;
        journal.admit().await?;
        work().await
    };
    let worked = working.await;
    journal.close(worked).await
}

// --- [QUESTIONS]

pub(crate) async fn running(store: &ClaimStore, environment: &Name) -> Result<BTreeSet<Id<{ Kind::Machine }>>, StateFailure> {
    pending(store, environment, |run, _| run.target.clone().filter(|_| run.status != Status::Queued)?.try_as_machine()).await
}

pub(crate) async fn running_daemons(store: &ClaimStore, environment: &Name) -> Result<BTreeSet<ServiceId>, StateFailure> {
    let timelines = journal::timelines(&Ledger::of(&store.environment(environment)), &[]).await?;
    let daemons = timelines.values().flat_map(Timeline::pending).filter_map(|invocation| match &invocation.registration.executable {
        Executable::Daemon(daemon) => Some(ServiceId::new(invocation.name(), daemon.service.id.scope)),
        Executable::Container(_) => None,
    });
    Ok(daemons.collect())
}

pub(crate) async fn revisions(home: EngineHome<'_>, project: &Project) -> Result<Vec<Digest>, DeploymentError> {
    let (store, environment) = (ClaimStore::checkout(home, &project.name), literal!(Name, LOCAL));
    let registered = registrations(&store.read(&environment).await?, None);
    let timelines = journal::timelines(&Ledger::of(&store.environment(&environment)), &[]).await?;
    let queued = timelines.values().flat_map(Timeline::pending).map(|invocation| &invocation.registration);
    Ok(registered.values().chain(queued).filter_map(Registration::revision).cloned().collect())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::dispatch::{Local, drive_local, tick};
pub(crate) use self::execution::Command;
pub(crate) use self::journal::pending;
