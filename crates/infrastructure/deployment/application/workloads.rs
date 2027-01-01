use core::fmt::Display;
use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Project;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Service, Trigger};

use self::execution::Hosts;
use self::journal::Runs;
use crate::DeploymentError;
use crate::errors::failure::report;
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
use crate::state::controllers::installed;
use crate::state::invocations::{Entry, Invocation, Key, Ledger, Status, Timeline, Withdrawal, WorkloadRun};
use crate::state::work::Infrastructure;
use crate::state::work::registration::Registration;
use crate::state::{ClaimStore, Snapshot, writing_program};

// --- [MODULES] -------------------------------------------------------------------------

mod execution;
mod journal;

// --- [VALUES] --------------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[report(derive_more::Display)]
#[display("Runs of {workload} in {environment}\n{}", runs.iter().format(""))]
pub struct WorkloadHistory {
    pub environment: Name,
    pub workload: Address,
    pub runs: Vec<WorkloadRun>,
}

struct Dispatcher<'run> {
    context: &'run Context<'run>,
    ledger: Ledger,
    schedules: fn(&Address) -> bool,
}

impl Dispatcher<'_> {
    const fn hosts<'state>(&'state self, state: &'state Snapshot) -> Hosts<'state> { Hosts { context: self.context, state } }

    async fn turns(&self) -> Result<(), DeploymentError> {
        let (run, slots) = (self.context.run, Semaphore::new(self.context.run.parallel.get()));
        take_turns(ticks(POLL).then(async |_| run.bounded(async || self.due(&slots).await).await)).await
    }

    async fn request(&self, workload: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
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

    async fn follow(&self, workload: &Address, id: Uuid) -> Result<Option<WorkloadRun>, DeploymentError> {
        let state = self.context.state().await?;
        let (current, waits) = (registrations(&state).remove(workload), |registration: &Registration| self.hosts(&state).waits(registration));
        let watched = journal::timelines(&self.ledger, &state.journal).await?.remove(workload).filter(|timeline| !timeline.needs_claim(current.as_ref(), waits));
        let can_advance = self.turn(&state, workload, watched, None).await?;
        Ok(journal::find(&self.ledger, workload, id).await?.filter(|_| can_advance))
    }

    async fn claimed<T>(
        &self,
        workload: &Address,
        command: impl Display,
        work: impl AsyncFnOnce(&Hosts<'_>, &Runs<'_>, Option<&Registration>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (holder, scope) = (self.context.run.claimant(&command), zirbana_state::Scope::default().reading([workload.root().clone(), Segment::Backup]));
        let working = self.context.claimed(scope, &command, async |claimed| {
            let state = claimed.state();
            let current = registrations(&state).remove(workload);
            let journal = self.ledger.claim(journal::scope([workload]), &holder).await?;
            journal.during(async |claim| work(&self.hosts(&state), &Runs { claim, root: Some(claimed.claim), workload: workload.clone() }, current.as_ref()).await).await
        });
        working.await
    }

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
            Err(error) if error.is_held() => Ok(true),
            advanced => advanced,
        }
    }
}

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
    pub async fn start_workload(&self, workload: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
        matches!(workload.segments(), [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]).ok_or_else(|| refused(workload, "cannot run on request"))?;
        let dispatcher = self.dispatcher().await?;
        let contention = ExponentialBuilder::default().with_max_delay(POLL).without_max_times().with_jitter();
        let running = self.run.bounded(async || {
            let requested = (|| dispatcher.request(workload, id)).retry(contention).when(DeploymentError::is_held).await?;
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

    pub async fn workload_history(&self, workload: Address, limit: NonZero<usize>) -> Result<WorkloadHistory, DeploymentError> {
        let (state, ledger) = (self.state().await?, Ledger::of(&self.partition().await?));
        let runs = self.run.bounded(async || Ok::<_, DeploymentError>(journal::history(&ledger, &state.journal, &workload, limit).await?)).await?;
        let hosts = Hosts { context: self, state: &state };
        let observed = stream::iter(runs).map(async |(recorded, invocation)| {
            let Some(invocation) = invocation.filter(|invocation| invocation.container.is_some()) else { return Ok(recorded) };
            match self.run.bounded(async || hosts.execution(&invocation).await?.observe().await).await {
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

    pub(crate) async fn advance_workload(&self, workload: &Address, id: Uuid) -> Result<(), DeploymentError> {
        if self.is_dispatched().await? {
            return Ok(());
        }
        self.dispatcher().await?.follow(workload, id).await.map(drop)
    }

    pub(crate) async fn dispatch_workloads(&self) -> Result<(), DeploymentError> { self.dispatcher().await?.turns().await }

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
        ledger.claim(scope, &self.run.claimant(format_args!("stop workloads for {withdrawal}"))).await?.during(withdrawing).await
    }

    pub(crate) async fn pending_workloads<T: Ord>(&self, select: impl Fn(&Invocation) -> Option<T>) -> Result<BTreeSet<T>, DeploymentError> {
        let timelines = journal::timelines(&Ledger::of(&self.partition().await?), &[]).await?;
        Ok(timelines.values().flat_map(Timeline::pending).filter_map(select).collect())
    }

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
}

pub(crate) async fn revisions(home: EngineHome<'_>, project: &Project) -> Result<Vec<Digest>, DeploymentError> {
    let (store, environment) = (ClaimStore::checkout(home, &project.name), literal!(Name, LOCAL));
    let registered = registrations(&store.read(&environment).await?);
    let timelines = journal::timelines(&Ledger::of(&store.environment(&environment)), &[]).await?;
    let queued = timelines.values().flat_map(Timeline::pending).map(|invocation| &invocation.registration);
    Ok(registered.values().chain(queued).filter_map(Registration::revision).cloned().collect())
}

// --- [TURNS]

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

impl Hosts<'_> {
    async fn drain(&self, workloads: &[Runs<'_>], withdrawal: Withdrawal) -> Result<(), DeploymentError> {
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

    fn is_paused(&self, workload: &Address) -> Result<bool, DeploymentError> {
        let Some((operator, writer)) = self.context.to_operator().zip(writing_program(workload)) else { return Ok(false) };
        Ok(operator.waiting_writers(self.state)?.contains(&writer))
    }

    async fn is_unchanged(&self, timeline: &Timeline) -> bool {
        let looking = stream::iter(timeline.on_hosts()).then(async |invocation| {
            let Invocation { run, registration, .. } = invocation;
            let observe = async || self.execution(invocation).await?.observe().await;
            !self.is_gone(registration) && (!self.availability(registration).retains_work() || observe().await.is_ok_and(|status| status.as_ref() == Some(&run.status)))
        });
        looking.all(ready).await
    }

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

    async fn each<'runs>(&self, work: impl IntoIterator<Item = (&'runs Runs<'runs>, Uuid)>, pause: Option<Duration>) -> Result<(), DeploymentError> {
        let advancing = stream::iter(work).map(|(runs, id)| self.advance(runs, id, pause));
        DeploymentError::collected(advancing.buffer_unordered(self.context.run.parallel.get()).collect::<Vec<_>>().await)
    }

    async fn advance(&self, runs: &Runs<'_>, id: Uuid, pause: Option<Duration>) -> Result<(), DeploymentError> {
        while let Some(invocation) = runs.timeline().runs.remove(&id) {
            let execution = self.execution(&invocation).await?;
            let status = match invocation.run.status {
                Status::Queued => match execution.retain(runs).await? {
                    None if runs.timeline().dispatchable().any(|next| next.run.id == id) => execution.start(runs).await?,
                    retained => retained,
                },
                Status::Starting { .. } | Status::Running { .. } => execution.observe().await?,
                Status::Stopping { .. } => execution.stop(runs).await?,
                Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => {
                    runs.admit().await?;
                    execution.remove().await?;
                    return runs.revise(|timeline| drop(timeline.runs.remove(&id))).await;
                }
            };
            let continues = match status {
                None if invocation.run.status == Status::Queued => return Ok(()),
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
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::execution::Command;
