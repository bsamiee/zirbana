use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;

use bollard::models::{ContainerState, ContainerStateStatusEnum};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::signal::unix::SignalKind;
use tokio::time::{Instant, sleep, sleep_until, timeout_at};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana::{daemon::WORKLOADS, literal};
use zirbana_docker::containers::exec::{Exit, Limits};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_service_manager::{Control, LogStart, ProcessState, Service, ServiceId, ServiceManager};
use zirbana_state::{Environment, StateFailure};
use zirbana_terminal::{capture::Capture, process::ExitStatus};

use super::journal::{self, Active, Entry};
use super::{Executable, OUTPUT_BYTES, OUTPUT_LINES, Registration, Skip, Status, WorkloadRun, registrations};
use crate::DeploymentError;
use crate::continuity::replacement;
use crate::development::guest;
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use crate::host::{Engine, Host, Run};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::{manager, planned, service_prefix};
use crate::operator::Operator;
use crate::ownership::checkout;
use crate::plan;
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::storage::refused;
use crate::worker::{Duty, VARIABLE};

struct Dispatch<'run> {
    operator: Option<&'run Operator<'run>>,
    host: &'run Host,
    project: &'run Project,
    state: &'run Snapshot,
    ledger: &'run Environment,
    bound: NonZero<usize>,
    include_apps: bool,
    root: Option<&'run Claim>,
}

enum Observed {
    Unstarted(Docker, String),
    Running(Option<Timestamp>),
    Completed(Status, bool),
}

enum Launch {
    Direct(Docker, String),
    Service(ServiceManager, ServiceId),
    Local(Command),
}

impl Launch {
    async fn start(self, sending: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        match self {
            Self::Service(manager, id) => manager.control_with(&id, Control::Start, sending).await,
            Self::Direct(docker, id) => {
                sending().await?;
                docker.launch(&id).await?;
                Ok(())
            }
            Self::Local(mut command) => {
                sending().await?;
                command.spawn()?;
                Ok(())
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TimedContainer {
    id: String,
    socket: PathBuf,
    within: Duration,
    lock: Option<PathBuf>,
}

impl TimedContainer {
    pub(crate) async fn run(self) -> Result<(), DeploymentError> {
        let Self { id, socket, within, lock } = self;
        let _owner = match lock {
            Some(path) => {
                let Some(held) = Lock::try_acquire(&path, Access::Exclusive)? else { return Ok(()) };
                Some(held)
            }
            None => None,
        };
        let docker = zirbana_docker::Host::socket(&socket).answer().await?;
        let state = docker.container(&id).await?.and_then(|container| container.state);
        let startup = Instant::now() + within;
        let started = async {
            if matches!(state, Some(ContainerState { status: Some(ContainerStateStatusEnum::CREATED), .. })) {
                docker.launch(&id).await?;
                return docker.container(&id).await.map(|held| held.and_then(|container| container.state));
            }
            Ok(state)
        };
        let until = match timeout_at(startup, started).await {
            Ok(Ok(Some(observed))) if observed.running == Some(true) => {
                let since = observed.started_at.and_then(|at| at.parse().ok()).unwrap_or_else(Timestamp::now);
                let elapsed = Timestamp::now().duration_since(since).max(jiff::SignedDuration::ZERO).unsigned_abs();
                Instant::now() + within.saturating_sub(elapsed)
            }
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(_)) | Err(_) => startup,
        };
        match timeout_at(until, docker.wait_exit(&id, None)).await {
            Ok(Ok(_)) => Ok(()),
            _ => {
                sleep_until(until).await;
                Ok(docker.kill(&id).await?)
            }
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
        let id = ServiceId::new(format!("{}{WORKLOADS}", service_prefix(project)), Scope::User);
        let environment = [(VARIABLE.to_owned(), serde_json::to_string(&Duty::Workloads(Box::new(driver)))?)].into();
        Ok(Service { id, program: engine_path(EngineHome::User(&host.home)).display().to_string(), arguments: Duty::command(), environment, restart: Restart::Always, .. })
    }

    pub(crate) async fn run(self, run: &Run) -> Result<(), DeploymentError> {
        let Self { backend, root, home } = self;
        let host = Host { root, secret_root: None, sql: None, home, path: std::env::var_os("PATH").unwrap_or_default(), engine: Engine::read(std::env::current_exe()?)?, started: Timestamp::now() };
        drive_local(run, &backend, &host, false).await;
        Ok(())
    }
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = plan::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let (store, observed) = (operator.store().await?, operator.state().await?);
    let ledger = journal::environment(store, environment);
    let recorded = registrations(&observed, true)?;
    let workloads = journal::ready(&ledger, &observed.journal, &recorded, Timestamp::now(), |_| true).await?;
    if workloads.is_empty() {
        return Ok(());
    }
    let advancing = operator.claimed(run, dispatch_scope(&workloads), "dispatch workloads", async |claim| {
        let state = claim.state();
        let waiting = replacement::waiting(&operator, &state)?;
        let workloads = workloads.into_iter().filter(|address| replacement::writer(address).is_none_or(|owner| !waiting.contains(&owner))).collect();
        let registered = registrations(&state, true)?;
        let dispatch = Dispatch { operator: Some(&operator), host, project: &operator.project, state: &state, ledger: &ledger, bound: run.parallel, include_apps: true, root: Some(claim) };
        Box::pin(dispatch.advance(&registered, workloads)).await
    });
    match advancing.await {
        Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
        answer => answer,
    }
}

pub(crate) async fn drive_local(run: &Run, backend: &Name, host: &Host, include_apps: bool) {
    let home = EngineHome::User(&host.home);
    let project = checkout(backend, &host.root);
    let store = ClaimStore::checkout(home, &project.name);
    let local = literal!(Name, LOCAL);
    let ledger = journal::environment(&store, &local);
    let driving = async {
        loop {
            let next = async {
                let observed = store.read(&local).await?;
                let registered = registrations(&observed, false)?;
                let workloads = journal::ready(&ledger, &observed.journal, &registered, Timestamp::now(), |address| include_apps || !matches!(address.root(), Segment::App(_))).await?;
                if workloads.is_empty() {
                    return Ok(());
                }
                let next = store
                    .claimed(run, &local, dispatch_scope(&workloads), &host.claimant("dispatch workloads"), async |claim| {
                        let state = claim.state();
                        let dispatch = Dispatch { operator: None, host, project: &project, state: &state, ledger: &ledger, bound: run.parallel, include_apps, root: Some(claim) };
                        Box::pin(dispatch.advance(&registrations(&state, false)?, workloads)).await
                    })
                    .await;
                match next {
                    Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
                    answer => answer,
                }
            };
            let next = Box::pin(next).await;
            next.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not advance local workloads"));
            sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::select! {
        _ = Box::pin(driving) => (),
        _ = run.interrupted() => (),
    }
}

pub(crate) async fn start(run: &Run, operator: &Operator<'_>, address: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
    matches!(address.segments(), [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]).ok_or_else(|| refused(address, "cannot run on request"))?;
    let ledger = journal::environment(operator.store().await?, &operator.name());
    let enqueue = async || {
        operator
            .claimed(run, dispatch_scope([address]), format_args!("request {address} {id}"), async |root| {
                let state = root.state();
                journal::work(&ledger, operator.host, address, async |claim, key, recorded| {
                    if let Some(previous) = journal::previous(claim.found(), address, id) {
                        return Ok(previous);
                    }
                    let configuration = registrations(&state, operator.environment.is_some())?.remove(address).ok_or_else(|| refused(address, "has no deployed on-demand command"))?;
                    available(operator, &state, address)?.ok_or_else(|| refused(address, "is paused for data recovery"))?;
                    let mut timeline = recorded.clone();
                    let queued = timeline.request(id, address, &configuration, Timestamp::now(), None, false);
                    let completed = matches!(queued.status, Status::Skipped { .. }).then(|| queued.clone()).into_iter().collect();
                    root.require_current().await?;
                    journal::save(claim, key, &timeline, completed).await?;
                    Ok(queued)
                })
                .await
            })
            .await
    };
    let accepted = run
        .bounded(async || {
            loop {
                match enqueue().await {
                    Err(DeploymentError::Store(StateFailure::Held { .. })) => sleep(Duration::from_millis(100)).await,
                    answer => break answer,
                }
            }
        })
        .await;
    let receipt = match accepted {
        Ok(queued) => queued,
        Err(error) => return journal::find(&ledger, address, id).await.ok().flatten().ok_or_else(|| error.during(format!("request {address} with ID {id}. Retry using --id {id}"))),
    };
    if !receipt.pending() {
        return Ok(receipt);
    }
    let result = run.bounded(async || follow(run, operator, &ledger, address, id).await).await;
    Ok(result
        .unwrap_or_else(|error| {
            tracing::warn!(workload = %address, run = %id, error = %Report::new(error), "workload accepted, unable to follow it");
            None
        })
        .unwrap_or(receipt))
}

async fn follow(run: &Run, operator: &Operator<'_>, ledger: &Environment, address: &Address, id: Uuid) -> Result<Option<WorkloadRun>, DeploymentError> {
    let dispatch = async || {
        operator
            .claimed(run, dispatch_scope([address]), format_args!("dispatch {address}"), async |root| {
                let state = root.state();
                let registered = registrations(&state, operator.environment.is_some())?;
                let current = registered.get(address);
                let paused = current.and_then(|held| held.machine.as_ref()).is_some_and(|machine| Some(machine) == crate::upkeep::unavailable(&state));
                if paused || !available(operator, &state, address)? {
                    return Ok(false);
                }
                let dispatch =
                    Dispatch { operator: Some(operator), host: operator.host, project: &operator.project, state: &state, ledger, bound: run.parallel, include_apps: false, root: Some(root) };
                Box::pin(dispatch.converge(address, current, false)).await.map(|()| true)
            })
            .await
    };
    let background = match operator.environment {
        Some(_) => operator.document.state.is_some() && crate::controller::installed(&operator.store().await?.environment(&operator.name())).await?,
        None => {
            let manager = manager(Machine::Local, &operator.host.home);
            let name = format!("{}{WORKLOADS}", service_prefix(&operator.project));
            manager.status(Scope::User, &name).await.is_ok_and(|status| status.is_some_and(|status| status.is_active()))
        }
    };
    loop {
        match dispatch().await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) if !background => (),
            Err(error) => return Err(error),
            Ok(false) => return Ok(None),
            Ok(true) if background => return Ok(None),
            Ok(true) => {
                let Some(ended) = journal::find(ledger, address, id).await? else { return Ok(None) };
                if !ended.pending() {
                    drop(dispatch().await.inspect_err(|error| tracing::warn!(workload = %address, run = %id, error = %Report::new(error), "could not remove the completed workload's runtime yet")));
                    return Ok(Some(ended));
                }
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}
fn dispatch_scope<'work>(workloads: impl IntoIterator<Item = &'work Address>) -> zirbana_state::Scope {
    zirbana_state::Scope::default().reading(workloads.into_iter().map(|address| address.root().clone()).chain([Segment::Backup]))
}

fn available(operator: &Operator<'_>, state: &Snapshot, address: &Address) -> Result<bool, DeploymentError> {
    let waiting = replacement::waiting(operator, state)?;
    Ok(replacement::writer(address).is_none_or(|owner| !waiting.contains(&owner)))
}

pub(crate) async fn pause(operator: &Operator<'_>, state: &Snapshot, owners: &BTreeSet<Address>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let ledger = journal::environment(operator.store().await?, &operator.name());
    if owners.is_empty() || !ledger.is_initialized().await? {
        return Ok(());
    }
    let dispatch = Dispatch { operator: Some(operator), host: operator.host, project: &operator.project, state, ledger: &ledger, bound, include_apps: true, root: None };
    let held = ledger.claim(journal::scope(owners), &operator.host.claimant("pause workloads for data recovery")).await?;
    let stopped = Box::pin(dispatch.drain(&held, |address| replacement::writer(address).is_some_and(|owner| owners.contains(&owner)), Skip::Recovery)).await;
    DeploymentError::cleaned(stopped, held.release().await.map_err(DeploymentError::from))
}

pub(crate) async fn retire<T>(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    keeps: impl Fn(&Address) -> bool,
    removing: impl AsyncFnOnce() -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let ledger = journal::environment(operator.store().await?, &operator.name());
    if !ledger.is_initialized().await? {
        return removing().await;
    }
    let dispatch = Dispatch { operator: Some(operator), host: operator.host, project: &operator.project, state, ledger: &ledger, bound: run.parallel, include_apps: true, root: None };
    let held = ledger.claim(zirbana_state::Scope::everything(), &operator.host.claimant("destroy workloads")).await?;
    let drained = async {
        Box::pin(dispatch.drain(&held, |address| !keeps(address), Skip::Removed)).await?;
        held.require_current().await?;
        removing().await
    }
    .await;
    DeploymentError::cleaned(drained, held.release().await.map_err(DeploymentError::from))
}
impl Dispatch<'_> {
    async fn drain(&self, held: &zirbana_state::Claim<journal::Key, Entry>, affects: impl Fn(&Address) -> bool, reason: Skip) -> Result<(), DeploymentError> {
        let found = held.state();
        let workloads = found.iter().filter_map(|(key, entry)| match entry {
            Entry::Active(timeline) if affects(&key.workload) => Some((key, timeline)),
            Entry::Completed(_) | Entry::Active(_) => None,
        });
        let draining = stream::iter(workloads).map(async |(key, recorded)| {
            let mut timeline = recorded.clone();
            let lost = |active: &Active| active.run.machine.as_ref().is_some_and(|machine| !self.state.hosts.contains_key(machine));
            for (&id, active) in &recorded.active {
                held.require_current().await?;
                let absent = lost(active);
                let result = match active.run.status {
                    Status::Queued => Status::Skipped { reason },
                    _ if absent => Status::Unknown { reason: "its machine is no longer recorded".to_owned(), output: None },
                    _ => self.withdraw(active, reason).await?,
                };
                let ended = timeline.complete(id, result, !absent).into_iter().collect();
                journal::save(held, key, &timeline, ended).await?;
            }
            if matches!(reason, Skip::Removed) {
                timeline.retire();
            }
            for removing in timeline.removing.values() {
                if !lost(removing) {
                    held.require_current().await?;
                    self.remove(removing).await?;
                }
            }
            timeline.removing.clear();
            journal::save(held, key, &timeline, Vec::new()).await.map_err(DeploymentError::from)
        });
        DeploymentError::all(draining.buffer_unordered(self.bound.get()).filter_map(async |done| done.err()).collect::<Vec<_>>().await)
    }
    async fn advance(&self, registered: &BTreeMap<Address, Registration>, workloads: BTreeSet<Address>) -> Result<(), DeploymentError> {
        let advancing = stream::iter(workloads).map(async |address| {
            let current = registered.get(&address);
            match self.converge(&address, current, true).await {
                Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
                answer => answer.map_err(|error| error.at(address)),
            }
        });
        DeploymentError::all(advancing.buffer_unordered(self.bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }

    async fn converge(&self, address: &Address, current: Option<&Registration>, is_tick: bool) -> Result<(), DeploymentError> {
        journal::work(self.ledger, self.host, address, async |claim, key, recorded| {
            let mut timeline = recorded.clone();
            let mut failures = Vec::new();
            let mut finished = Vec::new();
            let calendar = current.filter(|held| held.schedule.is_some());
            let available = |active: &Active| active.run.machine.as_ref().is_none_or(|machine| Some(machine) != crate::upkeep::unavailable(self.state));
            let admit = async || {
                if let Some(root) = self.root {
                    root.require_current().await?;
                }
                claim.require_current().await.map_err(DeploymentError::from)
            };
            for (id, removing) in &recorded.removing {
                if available(removing) {
                    admit().await?;
                    match self.remove(removing).await {
                        Ok(()) => drop(timeline.removing.remove(id)),
                        Err(error) => failures.push(error),
                    }
                }
            }
            for (&id, active) in &recorded.active {
                let changed = active.run.due.is_some() && Some(active.configuration.registered) != calendar.map(|held| held.registered);
                match active.run.status {
                    Status::Queued if current.is_none() || changed => finished.extend(timeline.complete(id, Status::Skipped { reason: Skip::Removed }, true)),
                    Status::Queued | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => (),
                    Status::Starting { .. } | Status::Running { .. } if !available(active) => (),
                    Status::Starting { sent: began } | Status::Running { began, .. } => match self.observe(active).await {
                        Ok(Observed::Completed(status, remove)) => finished.extend(timeline.complete(id, status, remove)),
                        Ok(Observed::Unstarted(..)) if active.run.machine.is_none() && active.configuration.timeout.is_some() && Lock::is_held(&self.local_lock(&native_name(active.attempt)))? => (),
                        Ok(Observed::Unstarted(docker, container)) => {
                            let launch = self.prepare(active, Some((docker, container))).await?;
                            failures.extend(launch.start(&admit).await.err());
                        }
                        Ok(Observed::Running(since)) => {
                            let began = since.unwrap_or(began);
                            let stopping = matches!(active.run.status, Status::Running { stopping: true, .. }) || expired(active, began, Timestamp::now());
                            timeline.active.get_mut(&id).ok_or_else(|| refused(address, "lost its active run"))?.run.status = Status::Running { began, stopping };
                            if stopping {
                                journal::save(claim, key, &timeline, core::mem::take(&mut finished)).await?;
                                admit().await?;
                                let timed_out = timeline.active.get(&id).ok_or_else(|| refused(address, "lost its stopping run"))?;
                                failures.extend(self.stop(timed_out).await.err());
                            }
                        }
                        Err(DeploymentError::Unplanned { .. }) => {
                            let status = Status::Unknown { reason: "its machine is no longer recorded".to_owned(), output: None };
                            finished.extend(timeline.complete(id, status, false));
                        }
                        Err(error) => failures.push(error),
                    },
                }
            }
            if calendar.is_none() {
                timeline.retire();
            }
            if is_tick
                && (self.include_apps || !matches!(address.root(), Segment::App(_)))
                && let Some(stated) = calendar
            {
                for run in timeline.due(address, stated, Timestamp::now()) {
                    match timeline.active.get_mut(&run.id) {
                        Some(active) => self.pin(active).await?,
                        None => finished.push(run),
                    }
                }
            }
            journal::save(claim, key, &timeline, finished).await?;
            for id in timeline.dispatchable() {
                let active = timeline.active.get(&id).ok_or_else(|| refused(address, "lost its queued run"))?;
                if available(active) {
                    admit().await?;
                    let launch = match self.prepare(active, None).await {
                        Ok(launch) => launch,
                        Err(error) => {
                            failures.push(error);
                            continue;
                        }
                    };
                    let launched = launch
                        .start(async || {
                            timeline.active.get_mut(&id).ok_or_else(|| refused(address, "lost its queued run"))?.run.status = Status::Starting { sent: Timestamp::now() };
                            journal::save(claim, key, &timeline, Vec::new()).await?;
                            admit().await
                        })
                        .await;
                    failures.extend(launched.err());
                }
            }
            DeploymentError::all(failures)
        })
        .await
    }
    async fn machine(&self, machine: Option<&Name>) -> Result<Machine, DeploymentError> {
        let Some(machine) = machine else { return Ok(Machine::Local) };
        let operator = self.operator.ok_or_else(|| DeploymentError::Unplanned { name: machine.clone() })?;
        let named = operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: machine.clone() })?;
        let held = named
            .machines
            .iter()
            .chain(self.state.declared.iter().flat_map(|recorded| &recorded.machines))
            .find(|held| held.id.name() == machine)
            .ok_or_else(|| DeploymentError::Unplanned { name: machine.clone() })?;
        Ok(Machine::from(operator.connections(named).client(held, self.state).await?))
    }

    async fn docker(&self, machine: Option<&Name>) -> Result<Docker, DeploymentError> {
        match machine {
            Some(_) => {
                let Machine::Ssh(connection) = self.machine(machine).await? else { return Err(DeploymentError::Unresolved("the workload's Docker engine")) };
                Ok(Docker::connect(zirbana_docker::Host::from(&connection))?)
            }
            None => match self.state.checkout.as_ref().and_then(|checkout| checkout.docker.as_ref()) {
                Some(held) => Ok(zirbana_docker::Host::socket(&held.socket).answer().await?),
                None => guest::reached(EngineHome::User(&self.host.home)).await?.map_err(|(error, _)| error.into()),
            },
        }
    }

    async fn services(&self, machine: Option<&Name>) -> Result<ServiceManager, DeploymentError> {
        let machine = self.machine(machine).await?;
        let home = machine.home().await?;
        Ok(manager(machine, &home))
    }

    async fn pin(&self, active: &mut Active) -> Result<(), DeploymentError> {
        if let Executable::Daemon(daemon) = &mut active.configuration.executable
            && daemon.uploaded
        {
            let manager = self.services(active.run.machine.as_ref()).await?;
            let path = manager.folders(daemon.scope).programs.join(format!("{}.bin", native_name(active.attempt)));
            let pinned = path.to_str().ok_or_else(|| refused(&active.run.workload, "its program path is not UTF-8 text"))?;
            manager.machine.exec(["ln", "-f", &daemon.program, pinned], &[], daemon.scope.into()).await?;
            pinned.clone_into(&mut daemon.program);
        }
        Ok(())
    }

    fn local_lock(&self, name: &str) -> PathBuf { EngineHome::User(&self.host.home).path(Location::Deadline { id: WORKLOADS }).join(name) }

    async fn prepare(&self, active: &Active, existing: Option<(Docker, String)>) -> Result<Launch, DeploymentError> {
        let Registration { machine, executable, timeout, .. } = &active.configuration;
        let name = native_name(active.attempt);
        let service = match executable {
            Executable::Container(container) => {
                let (docker, id) = match existing {
                    Some(existing) => existing,
                    None => {
                        let docker = self.docker(machine.as_ref()).await?;
                        let network = self.project.network();
                        if docker.network(&network.name).await?.is_none() {
                            docker.ensure_network(&self.project.namespace, network).await?;
                        }
                        let spec = container.spec(self.project, name.clone());
                        let id = docker.create(&spec).await?;
                        docker.upload(&id, &spec.uploads).await?;
                        (docker, id)
                    }
                };
                let Some(within) = timeout else { return Ok(Launch::Direct(docker, id)) };
                let socket = match docker.host() {
                    zirbana_docker::Host::Socket(socket) | zirbana_docker::Host::VirtualMachine(socket) => socket.to_path_buf(),
                    _ => docker.host().engine_socket().to_owned(),
                };
                let lock = machine.is_none().then(|| self.local_lock(&name));
                let command = Duty::Command(TimedContainer { id, socket, within: (*within).into(), lock });
                let settings = serde_json::to_string(&command)?;
                if machine.is_none() {
                    let mut worker = Command::new(&self.host.engine.path);
                    worker.as_std_mut().setsid(true);
                    worker.args(Duty::command()).env(VARIABLE, settings).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                    return Ok(Launch::Local(worker));
                }
                Service {
                    id: ServiceId::new(name.clone(), Scope::System),
                    program: engine_path(EngineHome::System).display().to_string(),
                    arguments: Duty::command(),
                    environment: [(VARIABLE.to_owned(), settings)].into(),
                    start: Start::Manual,
                    restart: Restart::OnFailure,
                    ..
                }
            }
            Executable::Daemon(daemon) => daemon.service(name.clone(), *timeout),
        };
        let manager = self.services(machine.as_ref()).await?;
        manager.recover(&name, NonZero::<usize>::MIN).await?;
        let plan = planned(&manager, &name, core::slice::from_ref(&service)).await?.1;
        manager.apply(&plan, NonZero::<usize>::MIN).await?;
        Ok(Launch::Service(manager, service.id))
    }
    async fn stop(&self, active: &Active) -> Result<(), DeploymentError> {
        let name = native_name(active.attempt);
        let Registration { machine, executable, .. } = &active.configuration;
        match executable {
            Executable::Container(_) if matches!(active.run.status, Status::Running { stopping: true, .. }) => Ok(self.docker(machine.as_ref()).await?.kill(&name).await?),
            Executable::Container(_) => Ok(self.docker(machine.as_ref()).await?.stop(&name).await?),
            Executable::Daemon(daemon) => Ok(self.services(machine.as_ref()).await?.control(&ServiceId::new(name, daemon.scope), Control::Stop).await?),
        }
    }

    async fn withdraw(&self, active: &Active, reason: Skip) -> Result<Status, DeploymentError> {
        let observed = self.observe(active).await?;
        let observed = match observed {
            Observed::Running(_) => {
                self.stop(active).await?;
                self.observe(active).await?
            }
            observed => observed,
        };
        match observed {
            Observed::Completed(status, _) => Ok(status),
            Observed::Unstarted(..) => Ok(Status::Skipped { reason }),
            Observed::Running(_) => Err(refused(&active.run.workload, "is still stopping")),
        }
    }

    async fn observe(&self, active: &Active) -> Result<Observed, DeploymentError> {
        let Registration { machine, executable, timeout, .. } = &active.configuration;
        let name = native_name(active.attempt);
        let now = Timestamp::now();
        let lost = || match active.run.status {
            Status::Starting { .. } => "the machine could not confirm whether the command started".to_owned(),
            _ => "the machine no longer holds its exit status".to_owned(),
        };
        match executable {
            Executable::Container(_) => {
                let docker = self.docker(machine.as_ref()).await?;
                let stopping = matches!(active.run.status, Status::Running { stopping: true, .. });
                let container = docker.container(&name).await?;
                let state = container.as_ref().and_then(|held| held.state.as_ref());
                match state {
                    None => Ok(Observed::Completed(Status::Unknown { reason: lost(), output: None }, timeout.is_some())),
                    Some(state @ ContainerState { status: Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD), .. }) => {
                        let Exit { status, cause } = Exit::from(state);
                        let captured = docker.tail_logs(&name, OUTPUT_LINES, Limits { bytes: OUTPUT_BYTES.get() * 2, .. }).await.map_err(DeploymentError::from);
                        let (output, reason) = captured_output(captured, cause.map(|cause| cause.to_string()));
                        let ended = state.finished_at.as_ref().and_then(|at| at.parse().ok()).filter(|at| *at >= active.run.requested).unwrap_or(now);
                        let timed_out = stopping || state.started_at.as_ref().and_then(|at| at.parse().ok()).is_some_and(|began| expired(active, began, ended));
                        Ok(Observed::Completed(Status::Exited { ended, code: Some(status), signal: None, timed_out, output, reason }, true))
                    }
                    Some(ContainerState { status: Some(ContainerStateStatusEnum::CREATED), error: Some(error), .. }) if !error.is_empty() => {
                        let failed = Status::Exited { ended: now, code: None, signal: None, timed_out: false, output: None, reason: Some(error.clone()) };
                        Ok(Observed::Completed(failed, true))
                    }
                    Some(ContainerState { status: Some(ContainerStateStatusEnum::CREATED), .. }) => {
                        let id = container.and_then(|held| held.id).ok_or_else(|| DockerError::Missing { subject: name })?;
                        Ok(Observed::Unstarted(docker, id))
                    }
                    Some(state) => Ok(Observed::Running(state.started_at.as_ref().and_then(|at| at.parse().ok()).filter(|at| *at >= active.run.requested))),
                }
            }
            Executable::Daemon(daemon) => {
                let manager = self.services(machine.as_ref()).await?;
                let id = ServiceId::new(name, daemon.scope);
                let status = manager.status(id.scope, &id.name).await?.ok_or_else(|| refused(&active.run.workload, "its service manager is offline"))?;
                match status.process {
                    ProcessState::NotLoaded if status.is_active() => Ok(Observed::Running(status.since)),
                    ProcessState::NotLoaded => {
                        let (output, reason) = captured_output(native_output(&manager, &id).await, Some(lost()));
                        Ok(Observed::Completed(Status::Unknown { reason: reason.unwrap_or_else(lost), output }, true))
                    }
                    ProcessState::Running { .. } => Ok(Observed::Running(status.since)),
                    ProcessState::Ended(exit) => {
                        let (code, signal) = match exit {
                            ExitStatus::Exited(code) => (Some(code), None),
                            ExitStatus::Signalled(signal) => (None, Some(signal)),
                        };
                        let timed_out = matches!(active.run.status, Status::Running { stopping: true, .. })
                            || status.result.as_deref() == Some("timeout")
                            || timeout.is_some() && signal == Some(SignalKind::alarm().as_raw_value());
                        let (output, reason) = captured_output(native_output(&manager, &id).await, status.result.filter(|result| result != "success"));
                        Ok(Observed::Completed(Status::Exited { ended: status.exited_at.unwrap_or(now), code, signal, timed_out, output, reason }, true))
                    }
                }
            }
        }
    }

    async fn remove(&self, active: &Active) -> Result<(), DeploymentError> {
        let Registration { machine, executable, timeout, .. } = &active.configuration;
        let name = native_name(active.attempt);
        let scope = match executable {
            Executable::Container(_) => (machine.is_some() && timeout.is_some()).then_some(Scope::System),
            Executable::Daemon(daemon) => Some(daemon.scope),
        };
        if let Some(scope) = scope {
            let manager = self.services(machine.as_ref()).await?;
            manager.recover(&name, NonZero::<usize>::MIN).await?;
            let plan = planned(&manager, &name, &[]).await?.1;
            manager.apply(&plan, NonZero::<usize>::MIN).await?;
            manager.machine.remove(&manager.log_path(&ServiceId::new(name.clone(), scope)), Privilege::from(scope)).await?;
            if let Executable::Daemon(daemon) = executable
                && daemon.uploaded
            {
                manager.machine.remove(&manager.folders(scope).programs.join(format!("{name}.bin")), scope.into()).await?;
            }
        }
        if matches!(executable, Executable::Container(_)) {
            self.docker(machine.as_ref()).await?.stop_and_remove(&name).await?;
            if machine.is_none() && timeout.is_some() {
                zirbana_filesystem::existing(fs_err::tokio::remove_file(self.local_lock(&name)).await).map(drop)?;
            }
        }
        Ok(())
    }
}

fn native_name(id: Uuid) -> String { format!("{RESOURCE_PREFIX}run.{}", id.simple()) }

fn expired(active: &Active, began: Timestamp, now: Timestamp) -> bool { active.configuration.timeout.is_some_and(|limit| now.duration_since(began) >= *limit.as_ref()) }

async fn native_output(manager: &ServiceManager, id: &ServiceId) -> Result<String, DeploymentError> {
    let output = manager
        .logs(id, &LogStart::Last(OUTPUT_LINES), false)
        .await?
        .try_fold(Capture::new(OUTPUT_BYTES), async |mut held, entry| {
            held.push(entry.message.as_bytes());
            held.push(b"\n");
            Ok(held)
        })
        .await?;
    Ok(String::from_utf8_lossy_owned(output.finish().into()))
}

fn captured_output(captured: Result<String, DeploymentError>, reason: Option<String>) -> (Option<String>, Option<String>) {
    match captured {
        Ok(output) => (Some(output), reason),
        Err(error) => {
            let output = format!("output unavailable ({})", Report::new(error));
            (None, Some(reason.map_or_else(|| output.clone(), |reason| format!("{reason}. {output}"))))
        }
    }
}
