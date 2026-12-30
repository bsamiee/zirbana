use core::fmt::Display;
use core::future::ready;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;
use std::sync::Arc;

use futures::stream::FuturesUnordered;
use futures::{StreamExt, stream};
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana::{daemon::HostDuty, literal};
use zirbana_docker::Project;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Service, ServiceId, Trigger};
use zirbana_state::StateFailure;

use super::execution::{Execution, Hosts, Presence};
use super::journal::{self, Journal, Runs};
use super::timeline::Next;
use super::{Withdrawal, registrations};
use crate::DeploymentError;
use crate::continuity::replacement;
use crate::definition::target;
use crate::errors::refused;
use crate::host::duty::{Duty, Output};
use crate::host::engine::Engine;
use crate::host::ownership::checkout;
use crate::host::paths::{EngineHome, Location};
use crate::host::progress::{Phase, Progress};
use crate::host::{Host, Run};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::service_prefix;
use crate::operator::Operator;
use crate::state::invocations::{Ledger, Status, Timeline, WorkloadRun};
use crate::state::work::registration::Registration;
use crate::state::{ClaimStore, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const POLL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISPATCHER]

#[derive(Clone, Copy)]
pub(super) struct Dispatcher<'run> {
    hosts: Hosts<'run>,
    store: &'run ClaimStore,
    environment: &'run Name,
    ledger: &'run Ledger,
    bound: NonZero<usize>,
    schedules: fn(&Address) -> bool,
}

impl<'run> Dispatcher<'run> {
    pub(super) fn new(run: &Run, operator: &'run Operator<'run>, (store, environment): (&'run ClaimStore, &'run Name), ledger: &'run Ledger, state: &'run Snapshot) -> Self {
        Self { hosts: Hosts::new(operator, state), store, environment, ledger, bound: run.parallel, schedules: |_| true }
    }

    const fn at<'state>(&self, state: &'state Snapshot) -> Dispatcher<'state>
    where 'run: 'state {
        Dispatcher { hosts: Hosts { state, ..self.hosts }, ..*self }
    }

    fn named(&self) -> Option<&'run Environment> { self.hosts.operator.and_then(|operator| operator.environment) }

    fn is_paused(&self, workload: &Address) -> Result<bool, DeploymentError> {
        let Some((operator, writer)) = self.hosts.operator.zip(replacement::writer(workload)) else { return Ok(false) };
        Ok(replacement::waiting(operator, self.hosts.state)?.contains(&writer))
    }

    async fn claimed<T>(
        &self,
        run: &Run,
        workload: &Address,
        command: impl Display,
        work: impl AsyncFnOnce(&Dispatcher<'_>, &Runs<'_>, Option<&Registration>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (holder, scope) = (self.hosts.host.claimant(command), zirbana_state::Scope::default().reading([workload.root().clone(), Segment::Backup]));
        let working = self.store.claimed(run, self.environment, scope, &holder, async |root| {
            let state = root.state();
            let current = registrations(&state, self.named()).remove(workload);
            let journal = Journal::open(self.ledger, journal::scope([workload]), &holder, Some(root)).await?;
            let worked = work(&self.at(&state), &journal.runs(workload.clone()), current.as_ref()).await;
            journal.close(worked).await
        });
        working.await
    }

    // --- [RUNS]

    async fn each<'runs>(&self, run: &Run, work: impl IntoIterator<Item = (&'runs Runs<'runs>, Uuid)>, pause: Option<Duration>) -> Result<(), DeploymentError> {
        let advancing = stream::iter(work).map(async |(runs, id)| self.advance(run, runs, id, pause).await.err());
        DeploymentError::all(advancing.buffer_unordered(self.bound.get()).filter_map(ready).collect::<Vec<_>>().await)
    }

    async fn advance(&self, run: &Run, runs: &Runs<'_>, id: Uuid, pause: Option<Duration>) -> Result<(), DeploymentError> {
        while let Some(invocation) = runs.timeline().runs.remove(&id) {
            let execution = self.hosts.execution(&invocation);
            let observed = match invocation.run.status {
                Status::Queued => return self.launch(run, runs, id, &*execution).await,
                Status::Starting { .. } | Status::Running { .. } => execution.observe().await?,
                Status::Stopping { .. } => execution.stop(runs).await?,
                Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => {
                    runs.admit().await?;
                    execution.remove().await?;
                    return runs.revise(|timeline| drop(timeline.runs.remove(&id))).await;
                }
            };
            let rests = match invocation.next(observed, Timestamp::now()) {
                Next::Rest => true,
                Next::Resume => execution.resume(runs).await.map(|()| true)?,
                Next::Record(status) => {
                    let rests = matches!(status, Status::Running { .. });
                    runs.revise(|timeline| timeline.record(id, status)).await?;
                    rests
                }
            };
            match pause {
                Some(pause) if rests => sleep(pause).await,
                None if rests => return Ok(()),
                Some(_) | None => (),
            }
        }
        Ok(())
    }

    async fn launch(&self, run: &Run, runs: &Runs<'_>, id: Uuid, execution: &dyn Execution) -> Result<(), DeploymentError> {
        let decided = match execution.retain(runs).await? {
            ControlFlow::Continue(()) if runs.timeline().dispatchable().any(|next| next.run.id == id) => execution.start(run, runs).await?,
            retained => retained,
        };
        match decided {
            ControlFlow::Break(status) => runs.revise(|timeline| timeline.record(id, status)).await,
            ControlFlow::Continue(()) => Ok(()),
        }
    }

    async fn is_unchanged(&self, timeline: &Timeline) -> bool {
        let looking = stream::iter(timeline.on_hosts()).then(async |invocation| match self.hosts.presence(&invocation.registration) {
            Presence::Available | Presence::Cordoned => self.hosts.execution(invocation).observe().await.is_ok_and(|observed| matches!(invocation.next(observed, Timestamp::now()), Next::Rest)),
            Presence::Unreachable => true,
            Presence::Removed => false,
        });
        looking.all(ready).await
    }

    // --- [WORKLOADS]

    async fn converge(&self, run: &Run, runs: &Runs<'_>, current: Option<&Registration>, through: Option<Timestamp>) -> Result<(), DeploymentError> {
        let is_available = |registration: &Registration| self.hosts.presence(registration) == Presence::Available;
        let is_reachable = |registration: &Registration| matches!(self.hosts.presence(registration), Presence::Available | Presence::Cordoned);
        let reconciling = runs.revise(|timeline| {
            timeline.abandon(|registration| self.hosts.presence(registration) == Presence::Removed);
            timeline.reconcile(current);
        });
        reconciling.await?;
        let on_hosts = runs.timeline().on_hosts().filter(|invocation| is_reachable(&invocation.registration)).map(|invocation| (runs, invocation.run.id)).collect::<Vec<_>>();
        let settled = DeploymentError::contained(self.each(run, on_hosts, None).await)?;
        if let Some((registration, now)) = current.filter(|registration| is_available(registration)).zip(through)
            && runs.timeline().is_due(registration, now)
        {
            let registration = self.hosts.retained(&runs.workload, registration).await?;
            runs.revise(|timeline| timeline.schedule(&runs.workload, &registration, now)).await?;
        }
        let queued = runs.timeline().queued().filter(|invocation| is_available(&invocation.registration)).map(|invocation| (runs, invocation.run.id)).collect::<Vec<_>>();
        let launched = DeploymentError::contained(self.each(run, queued, None).await)?;
        DeploymentError::all([settled, launched].into_iter().filter_map(Result::err))
    }

    pub(super) async fn drain(&self, run: &Run, workloads: &[Runs<'_>], withdrawal: Withdrawal) -> Result<(), DeploymentError> {
        let reported = |workload: &Address, phase| run.progressed(Progress::Change { address: workload.clone(), phase });
        let mut stopping = Vec::new();
        for runs in workloads {
            let withdrawing = runs.revise(|timeline| {
                timeline.abandon(|registration| self.hosts.presence(registration) == Presence::Removed);
                timeline.withdraw(withdrawal);
                timeline.pending().map(|invocation| (invocation.run.id, invocation.run.target.clone())).collect::<Vec<_>>()
            });
            let withdrawing = withdrawing.await?;
            if !withdrawing.is_empty() {
                let named = withdrawing.iter().map(|(id, target)| target.as_ref().map_or_else(|| id.to_string(), |target| format!("{id} on {target}")));
                let reason = format!("it stops the commands that still run: {}", named.format(", "));
                reported(&runs.workload, Phase::Waiting { needs: BTreeMap::new(), reason: Some(reason), retry_in: None });
                stopping.push(&runs.workload);
            }
        }
        let withdrawn = workloads.iter().flat_map(|runs| runs.timeline().runs.into_keys().map(move |id| (runs, id)));
        self.each(run, withdrawn, Some(POLL)).await?;
        stopping.into_iter().for_each(|workload| reported(workload, Phase::Completed));
        Ok(())
    }

    // --- [TURNS]

    async fn waiting(&self, now: Timestamp) -> Result<(Arc<Snapshot>, Vec<(Address, Option<Timeline>)>), DeploymentError> {
        let state = Arc::new(self.store.read(self.environment).await?);
        let (registered, timelines) = (registrations(&state, self.named()), journal::timelines(self.ledger, &state.journal).await?);
        let (has_calendars, hosts) = (state.schedules_from().is_some(), Hosts { state: &state, ..self.hosts });
        let waiting = registered.into_iter().merge_join_by(timelines, |(address, _), (other, _)| address.cmp(other)).filter_map(|pair| {
            let (address, registration, timeline) = match pair {
                EitherOrBoth::Left((address, registration)) => (address, Some(registration), Timeline::default()),
                EitherOrBoth::Right((address, timeline)) => (address, None, timeline),
                EitherOrBoth::Both((address, registration), (_, timeline)) => (address, Some(registration), timeline),
            };
            let is_due = registration
                .as_ref()
                .is_some_and(|registration| has_calendars && (self.schedules)(&address) && hosts.presence(registration) == Presence::Available && timeline.is_due(registration, now));
            let is_ready = is_due || timeline.needs_claim(registration.as_ref(), |registration| hosts.presence(registration).keeps_waiting());
            let is_watched = timeline.on_hosts().next().is_some();
            (is_ready || is_watched).then(|| (address, (!is_ready).then_some(timeline)))
        });
        let waiting = waiting.collect();
        Ok((state, waiting))
    }

    async fn turn(&self, run: &Run, workload: Address, watched: Option<Timeline>, now: Timestamp) -> (Address, Result<(), DeploymentError>) {
        if let Some(timeline) = &watched
            && self.is_unchanged(timeline).await
        {
            return (workload, Ok(()));
        }
        let through = self.hosts.state.schedules_from().filter(|_| (self.schedules)(&workload)).map(|_| now);
        let advancing =
            self.claimed(
                run,
                &workload,
                format!("dispatch {workload}"),
                async |dispatcher, runs, current| {
                    if dispatcher.is_paused(&runs.workload)? { Ok(()) } else { Box::pin(dispatcher.converge(run, runs, current, through)).await }
                },
            );
        let advanced = match advancing.await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
            advanced => advanced,
        };
        (workload, advanced)
    }

    async fn turns(&self, run: &Run) -> Result<(), DeploymentError> {
        let slots = Semaphore::new(self.bound.get());
        let (mut working, mut busy, mut failures) = (FuturesUnordered::new(), BTreeSet::new(), BTreeMap::new());
        loop {
            let now = Timestamp::now();
            match run.bounded(async || self.waiting(now).await).await {
                Ok((state, waiting)) => working.extend(waiting.into_iter().filter(|(workload, _)| busy.insert(workload.clone())).map(|(workload, watched)| {
                    let (state, slots) = (Arc::clone(&state), &slots);
                    async move {
                        let _slot = slots.acquire().await;
                        self.at(&state).turn(run, workload, watched, now).await
                    }
                })),
                Err(error) => drop(failures.insert(None, error)),
            }
            let finishing = async {
                while let Some((workload, advanced)) = working.next().await {
                    match advanced {
                        Ok(()) => drop(busy.remove(&workload)),
                        Err(error) => drop(failures.insert(Some(workload.clone()), error.at(workload))),
                    }
                }
            };
            if timeout(POLL, finishing).await.is_ok() {
                break DeploymentError::all(failures.into_values());
            }
        }
    }

    // --- [REQUESTS]

    pub(super) async fn request(&self, run: &Run, workload: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
        let requesting = self.claimed(run, workload, format!("request {workload} {id}"), async |dispatcher, runs, current| {
            if let Some(recorded) = runs.find(id) {
                if !recorded.status.is_pending() && runs.timeline().runs.contains_key(&id) {
                    let cleaned = dispatcher.advance(run, runs, id, None).await;
                    cleaned.unwrap_or_else(|error| tracing::warn!(%workload, run = %id, error = %Report::new(error), "could not remove what a finished command left on its host"));
                }
                return Ok(recorded);
            }
            let registration = current.ok_or_else(|| refused(workload, "has no deployed on-demand command"))?;
            (!dispatcher.is_paused(workload)?).ok_or_else(|| refused(workload, "is paused for data recovery"))?;
            runs.revise(|timeline| timeline.request(workload, registration, id, Timestamp::now())).await
        });
        requesting.await
    }

    pub(super) async fn follow(&self, run: &Run, workload: &Address, id: Uuid) -> Result<Option<WorkloadRun>, DeploymentError> {
        let state = self.store.read(self.environment).await?;
        let (current, watching) = (registrations(&state, self.named()).remove(workload), self.at(&state));
        let waits = |registration: &Registration| watching.hosts.presence(registration).keeps_waiting();
        let watched = journal::timelines(self.ledger, &state.journal).await?.remove(workload).filter(|timeline| !timeline.needs_claim(current.as_ref(), waits));
        if let Some(timeline) = watched
            && watching.is_unchanged(&timeline).await
        {
            return Ok(journal::find(self.ledger, workload, id).await?);
        }
        let advancing = self.claimed(run, workload, format!("dispatch {workload}"), async |dispatcher, runs, current| {
            let is_away = current.is_some_and(|registration| dispatcher.hosts.presence(registration) == Presence::Unreachable);
            if is_away || dispatcher.is_paused(workload)? {
                return Ok(None);
            }
            Box::pin(dispatcher.converge(run, runs, current, None)).await?;
            Ok(runs.find(id))
        });
        match advancing.await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(journal::find(self.ledger, workload, id).await?),
            advanced => advanced,
        }
    }
}

// --- [SERVICES]

#[derive(Serialize, Deserialize)]
pub(crate) struct Local {
    backend: Name,
    root: PathBuf,
    home: PathBuf,
}

impl Local {
    pub(crate) fn service(host: &Host, document: &Document, project: &Project) -> Result<Service, DeploymentError> {
        let driver = Self { backend: document.backend.clone(), root: host.root.clone(), home: host.home.clone() };
        let (id, home) = (ServiceId::new(service_name(project), Scope::User), EngineHome::User(&host.home));
        let settings = home.path(Location::Workloads).join(format!("{project}.json"));
        Ok(Service { trigger: Trigger::Continuous { restart: Restart::Always, .. }, ..driver.unit((id, settings), &engine_path(home))? })
    }
}

impl Duty for Local {
    const NAME: &'static str = HostDuty::Workloads.into_str();

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let Self { backend, root, home } = self;
        let host = Host::new(root, home, Engine::read(std::env::current_exe()?)?);
        drive(run, &backend, &host, |workload| !matches!(workload.root(), Segment::App(_))).await;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn service_name(project: &Project) -> String { format!("{}{}", service_prefix(project), HostDuty::Workloads) }

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let store = operator.store().await?;
    Dispatcher::new(run, &operator, (store, environment), &Ledger::of(&store.environment(environment)), &Snapshot::default()).turns(run).await
}

pub(crate) async fn drive_local(run: &Run, backend: &Name, host: &Host) { drive(run, backend, host, |_| true).await; }

async fn drive(run: &Run, backend: &Name, host: &Host, schedules: fn(&Address) -> bool) {
    let (home, project, environment, state) = (EngineHome::User(&host.home), checkout(backend, &host.root), literal!(Name, LOCAL), Snapshot::default());
    let store = ClaimStore::checkout(home, &project.name);
    let ledger = Ledger::of(&store.environment(&environment));
    let hosts = Hosts { operator: None, host, project: &project, state: &state };
    let dispatcher = Dispatcher { hosts, store: &store, environment: &environment, ledger: &ledger, bound: run.parallel, schedules };
    let driving = async {
        loop {
            let turning = async {
                match LockFile::new(home.path(Location::CheckoutLock { project: &project.name })).try_lock(Access::Shared)? {
                    Some(_checkout) => dispatcher.turns(run).await,
                    None => Ok(()),
                }
            };
            Box::pin(turning).await.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not advance local workloads"));
            sleep(POLL).await;
        }
    };
    tokio::select! {
        _ = Box::pin(driving) => (),
        _ = run.interrupted() => (),
    }
}
