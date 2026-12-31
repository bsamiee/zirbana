use core::fmt::Display;
use core::future::ready;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_docker::Project;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Service, Trigger};

use super::execution::{Execution, Hosts};
use super::journal::{self, Runs};
use super::registrations;
use crate::DeploymentError;
use crate::continuity::writers;
use crate::errors::refused;
use crate::host::duty::{Duty, Output};
use crate::host::engine::Engine;
use crate::host::paths::{EngineHome, Location};
use crate::host::progress::{Phase, Progress};
use crate::host::{Host, Run, boxed, take_turns};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::UnitName;
use crate::observation::ticks;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::invocations::{Invocation, Ledger, Status, Timeline, Withdrawal, WorkloadRun};
use crate::state::work::registration::Registration;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const POLL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOSTS]

impl Hosts<'_> {
    fn is_paused(&self, workload: &Address) -> Result<bool, DeploymentError> {
        let Some((operator, writer)) = self.context.to_operator().zip(writers::of(workload)) else { return Ok(false) };
        Ok(operator.waiting_writers(self.state)?.contains(&writer))
    }

    // --- [RUNS]

    async fn each<'runs>(&self, work: impl IntoIterator<Item = (&'runs Runs<'runs>, Uuid)>, pause: Option<Duration>) -> Result<(), DeploymentError> {
        let advancing = stream::iter(work).map(|(runs, id)| self.advance(runs, id, pause));
        DeploymentError::collected(advancing.buffer_unordered(self.context.run.parallel.get()).collect::<Vec<_>>().await)
    }

    async fn advance(&self, runs: &Runs<'_>, id: Uuid, pause: Option<Duration>) -> Result<(), DeploymentError> {
        while let Some(invocation) = runs.timeline().runs.remove(&id) {
            let execution = self.execution(&invocation);
            let status = match invocation.run.status {
                Status::Queued => return self.launch(runs, id, &*execution).await,
                Status::Starting { .. } | Status::Running { .. } => execution.observe().await?,
                Status::Stopping { .. } => execution.stop(runs).await?,
                Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => {
                    runs.admit().await?;
                    execution.remove().await?;
                    return runs.revise(|timeline| drop(timeline.runs.remove(&id))).await;
                }
            };
            let continues = match status {
                None => execution.resume(runs).await.map(|()| false)?,
                Some(status) if status == invocation.run.status => false,
                Some(status) => {
                    let continues = !matches!(status, Status::Running { .. });
                    runs.revise(|timeline| timeline.record(id, status)).await?;
                    continues
                }
            };
            match pause {
                _ if continues => (),
                Some(pause) => sleep(pause).await,
                None => return Ok(()),
            }
        }
        Ok(())
    }

    async fn launch(&self, runs: &Runs<'_>, id: Uuid, execution: &dyn Execution) -> Result<(), DeploymentError> {
        let ended = match execution.retain(runs).await? {
            None if runs.timeline().dispatchable().any(|next| next.run.id == id) => execution.start(runs).await?,
            retained => retained,
        };
        match ended {
            Some(status) => runs.revise(|timeline| timeline.record(id, status)).await,
            None => Ok(()),
        }
    }

    async fn is_unchanged(&self, timeline: &Timeline) -> bool {
        let looking = stream::iter(timeline.on_hosts()).then(async |invocation| {
            let Invocation { run, registration, .. } = invocation;
            let is_same = async || self.execution(invocation).observe().await.is_ok_and(|status| status.as_ref() == Some(&run.status));
            !self.is_gone(registration) && (!self.availability(registration).retains_work() || is_same().await)
        });
        looking.all(ready).await
    }

    // --- [WORKLOADS]

    fn due<'held>(&self, timeline: &Timeline, current: Option<&'held Registration>, through: Option<Timestamp>) -> Option<(&'held Registration, Timestamp)> {
        let accepted = current.filter(|registration| self.availability(registration).accepts_work());
        accepted.zip(through).filter(|(registration, now)| timeline.is_due(registration, *now))
    }

    async fn converge(&self, runs: &Runs<'_>, current: Option<&Registration>, through: Option<Timestamp>) -> Result<(), DeploymentError> {
        let reconciling = runs.revise(|timeline| {
            timeline.abandon(|registration| self.is_gone(registration));
            timeline.reconcile(current);
        });
        reconciling.await?;
        let named = |invocation: &Invocation| (runs, invocation.run.id);
        let on_hosts = runs.timeline().on_hosts().filter(|invocation| self.availability(&invocation.registration).retains_work()).map(named).collect::<Vec<_>>();
        let settled = DeploymentError::contained(self.each(on_hosts, None).await)?;
        if let Some((registration, now)) = self.due(&runs.timeline(), current, through) {
            let registration = self.retained(&runs.workload, registration).await?;
            runs.revise(|timeline| timeline.schedule(&runs.workload, &registration, now)).await?;
        }
        let queued = runs.timeline().queued().filter(|invocation| self.availability(&invocation.registration).accepts_work()).map(named).collect::<Vec<_>>();
        let launched = DeploymentError::contained(self.each(queued, None).await)?;
        DeploymentError::collected([settled, launched])
    }

    pub(super) async fn drain(&self, workloads: &[Runs<'_>], withdrawal: Withdrawal) -> Result<(), DeploymentError> {
        let reported = |workload: &Address, phase| self.context.run.progressed(Progress::Change { address: workload.clone(), phase });
        let recording = stream::iter(workloads).then(async |runs| {
            let withdrawing = runs.revise(|timeline| {
                timeline.abandon(|registration| self.is_gone(registration));
                timeline.withdraw(withdrawal);
                timeline.pending().map(|Invocation { run, .. }| run.target.as_ref().map_or_else(|| run.id.to_string(), |target| format!("{} on {target}", run.id))).join(", ")
            });
            let stopping = Some(withdrawing.await?).filter(|named| !named.is_empty()).map(|named| format!("it stops the commands that still run: {named}"));
            Ok::<_, DeploymentError>(stopping.map(|reason| (&runs.workload, reason)))
        });
        let stopping = recording.try_filter_map(async |stopping| Ok(stopping)).try_collect::<BTreeMap<_, _>>().await?;
        stopping.iter().for_each(|(workload, reason)| reported(workload, Phase::Waiting { needs: BTreeMap::new(), reason: Some(reason.clone()), retry_in: None }));
        self.each(workloads.iter().flat_map(|runs| runs.timeline().runs.into_keys().map(move |id| (runs, id))), Some(POLL)).await?;
        stopping.into_keys().for_each(|workload| reported(workload, Phase::Completed));
        Ok(())
    }
}

// --- [DISPATCHER]

pub(super) struct Dispatcher<'run> {
    pub(super) context: &'run Context<'run>,
    pub(super) ledger: Ledger,
    pub(super) schedules: fn(&Address) -> bool,
}

impl Dispatcher<'_> {
    pub(super) const fn hosts<'state>(&'state self, state: &'state Snapshot) -> Hosts<'state> { Hosts { context: self.context, state } }

    async fn claimed<T>(
        &self,
        workload: &Address,
        command: impl Display,
        work: impl AsyncFnOnce(&Hosts<'_>, &Runs<'_>, Option<&Registration>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (holder, scope) = (self.context.host.claimant(&command), zirbana_state::Scope::default().reading([workload.root().clone(), Segment::Backup]));
        let working = self.context.claimed(scope, &command, async |claimed| {
            let state = claimed.state();
            let current = registrations(&state).remove(workload);
            let journal = self.ledger.claim(journal::scope([workload]), &holder).await?;
            journal.during(async |claim| work(&self.hosts(&state), &Runs { claim, root: Some(claimed.claim), workload: workload.clone() }, current.as_ref()).await).await
        });
        working.await
    }

    // --- [TURNS]

    async fn due(&self, slots: &Semaphore) -> Result<Vec<(Address, impl Future<Output = Result<(), DeploymentError>>)>, DeploymentError> {
        let (now, state) = (Timestamp::now(), Arc::new(self.context.state().await?));
        let (registered, mut timelines, hosts) = (registrations(&state), journal::timelines(&self.ledger, &state.journal).await?, self.hosts(&state));
        let workloads = registered.keys().chain(timelines.keys()).cloned().collect::<BTreeSet<_>>();
        let due = workloads.into_iter().filter_map(|workload| {
            let (current, timeline) = (registered.get(&workload), timelines.remove(&workload).unwrap_or_default());
            let through = state.schedules_from().filter(|_| (self.schedules)(&workload)).map(|_| now);
            let is_ready = hosts.due(&timeline, current, through).is_some() || timeline.needs_claim(current, |registration| hosts.waits(registration));
            let is_watched = timeline.on_hosts().next().is_some();
            (is_ready || is_watched).then(|| {
                let (state, subject, watched) = (Arc::clone(&state), workload.clone(), (!is_ready).then_some(timeline));
                let turn = async move || {
                    let _slot = slots.acquire().await;
                    self.turn(&state, &subject, watched, through).await.map(drop).map_err(|error| error.at(subject))
                };
                (workload, boxed(turn))
            })
        });
        Ok(due.collect())
    }

    async fn turn(&self, state: &Snapshot, workload: &Address, watched: Option<Timeline>, through: Option<Timestamp>) -> Result<bool, DeploymentError> {
        if let Some(timeline) = &watched
            && self.hosts(state).is_unchanged(timeline).await
        {
            return Ok(true);
        }
        let advancing = self.claimed(workload, format!("dispatch {workload}"), async |hosts, runs, current| {
            if hosts.is_paused(workload)? {
                return Ok(false);
            }
            Box::pin(hosts.converge(runs, current, through)).await?;
            Ok(current.is_none_or(|registration| hosts.availability(registration).retains_work() || hosts.is_gone(registration)))
        });
        match advancing.await {
            Err(error) if error.holder().is_some() => Ok(true),
            advanced => advanced,
        }
    }

    pub(super) async fn turns(&self) -> Result<(), DeploymentError> {
        let (run, slots) = (self.context.run, Semaphore::new(self.context.run.parallel.get()));
        take_turns(ticks(POLL).then(async |_| run.bounded(async || self.due(&slots).await).await)).await
    }

    // --- [REQUESTS]

    pub(super) async fn request(&self, workload: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
        let requesting = self.claimed(workload, format!("request {workload} {id}"), async |hosts, runs, current| {
            if let Some(recorded) = runs.find(id) {
                if !recorded.status.is_pending() && runs.timeline().runs.contains_key(&id) {
                    let cleaned = hosts.advance(runs, id, None).await;
                    cleaned.unwrap_or_else(|error| tracing::warn!(%workload, run = %id, %error, "could not remove what a finished command left on its host"));
                }
                return Ok(recorded);
            }
            let registration = current.ok_or_else(|| refused(workload, "has no deployed on-demand command"))?;
            (!hosts.is_paused(workload)?).ok_or_else(|| refused(workload, "is paused for data recovery"))?;
            let run = WorkloadRun { id, workload: workload.clone(), target: registration.target.clone(), requested: Timestamp::now(), due: None, status: Status::Queued };
            runs.revise(|timeline| timeline.enqueue(registration, run)).await
        });
        requesting.await
    }

    pub(super) async fn follow(&self, workload: &Address, id: Uuid) -> Result<Option<WorkloadRun>, DeploymentError> {
        let state = self.context.state().await?;
        let (current, waits) = (registrations(&state).remove(workload), |registration: &Registration| self.hosts(&state).waits(registration));
        let watched = journal::timelines(&self.ledger, &state.journal).await?.remove(workload).filter(|timeline| !timeline.needs_claim(current.as_ref(), waits));
        let can_advance = self.turn(&state, workload, watched, None).await?;
        Ok(journal::find(&self.ledger, workload, id).await?.filter(|_| can_advance))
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
        let (id, home) = (UnitName::from(HostDuty::Workloads).id(project, Scope::User), EngineHome::User(&host.home));
        let settings = home.path(Location::Workloads).join(format!("{project}.json"));
        Ok(Service { trigger: Trigger::Continuous { restart: Restart::Always, .. }, ..driver.unit((id, settings), &engine_path(home))? })
    }
}

impl Duty for Local {
    const NAME: &'static str = HostDuty::Workloads.into_str();

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let Self { backend, root, home } = self;
        let host = Host::new(root, home, Engine::read(std::env::current_exe()?)?);
        drive_local(run, &backend, &host, |workload| !matches!(workload.root(), Segment::App(_))).await;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn drive_local(run: &Run, backend: &Name, host: &Host, schedules: fn(&Address) -> bool) {
    let document = Document::new(backend.clone());
    let context = Context::new(run, host, &document);
    let driving = async {
        loop {
            let turning = async {
                match LockFile::new(context.home().path(Location::CheckoutLock { project: &context.project.name })).try_lock(Access::Shared)? {
                    Some(_checkout) => Dispatcher { schedules, ..context.dispatcher().await? }.turns().await,
                    None => Ok(()),
                }
            };
            Box::pin(turning).await.unwrap_or_else(|error| tracing::warn!(%error, "could not advance local workloads"));
            sleep(POLL).await;
        }
    };
    tokio::select! {
        _ = Box::pin(driving) => (),
        _ = run.interrupted() => (),
    }
}
