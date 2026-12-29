use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use bollard::models::ContainerStateStatusEnum;
use futures::future::OptionFuture;
use futures::stream::FuturesUnordered;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::signal::unix::SignalKind;
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana::{daemon::WORKLOADS, literal};
use zirbana_docker::containers::{id_of, labels};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, Condition, Lock};
use zirbana_filesystem::replacement::{Content, Placement};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_service_manager::supervision::{Manager, Restart, Scope};
use zirbana_service_manager::{Activation, Control, LogItem, LogQuery, LogStart, ProcessState, Service, ServiceId, ServiceManager};
use zirbana_state::{Environment, StateFailure};
use zirbana_terminal::{capture::Capture, process::ExitStatus};

use super::command::Attempt;
use super::journal::{self, Active, Entry, Timeline};
use super::{Executable, OUTPUT_BYTES, OUTPUT_LINES, Registration, Skip, Status, WorkloadRun, registrations};
use crate::DeploymentError;
use crate::continuity::replacement;
use crate::definition::Source;
use crate::development::docker::LocalEngine;
use crate::errors::refused;
use crate::host::duty::{Duty, VARIABLE};
use crate::host::engine::Engine;
use crate::host::ownership::{Component, checkout};
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use crate::host::{Host, Run};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::state::{Claim, ClaimStore, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const POLL: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

enum Observed {
    Awaiting,
    Running(Option<Timestamp>),
    Completed(Status),
}

enum Launch {
    Service(ServiceManager, ServiceId, Option<(PathBuf, [u8; 32])>),
    Local(Command),
}

impl Launch {
    async fn install(machine: Machine, mut service: Service, digest: Option<[u8; 32]>) -> Result<Self, DeploymentError> {
        let home = machine.home().await?;
        let manager = manager(machine, &home);
        let pinned = digest.map(|expected| (program_path(&manager, service.id.scope, &service.id.name), expected));
        if let Some((path, _)) = &pinned {
            let invalid = || io::Error::new(io::ErrorKind::InvalidData, format!("program path for {} is not UTF-8 text", service.id));
            path.to_str().ok_or_else(invalid)?.clone_into(&mut service.program);
        }
        manager.reconcile(&service.id.name, core::slice::from_ref(&service), NonZero::<usize>::MIN).await?;
        Ok(Self::Service(manager, service.id, pinned))
    }

    async fn start(self, sending: impl AsyncFnOnce() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        match self {
            Self::Service(manager, id, pinned) =>
                manager
                    .control_with(&id, Control::Start, async || {
                        sending().await?;
                        if let Some((path, expected)) = &pinned {
                            let found = manager.machine.digests([path.as_path()], id.scope.into()).await?;
                            (found.get(path) == Some(expected)).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("queued program for {id} is missing or changed")))?;
                        }
                        Ok(())
                    })
                    .await,
            Self::Local(mut command) => {
                sending().await?;
                let mut child = command.spawn()?;
                let worker = child.id();
                drop(tokio::spawn(async move {
                    match child.wait().await {
                        Ok(status) if status.success() => (),
                        Ok(status) => tracing::warn!(?worker, %status, "local workload worker exited unsuccessfully"),
                        Err(error) => tracing::warn!(?worker, %error, "could not reap the local workload worker"),
                    }
                }));
                Ok(())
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
        Ok(Service { restart: Restart::Always, ..Duty::Workloads(driver).service(id, &engine_path(EngineHome::User(&host.home)))? })
    }

    pub(crate) async fn run(self, run: &Run) -> Result<(), DeploymentError> {
        let Self { backend, root, home } = self;
        let host = Host {
            root,
            definition: Source::Project,
            secret_root: None,
            sql: None,
            home,
            path: std::env::var_os("PATH").unwrap_or_default(),
            engine: Engine::read(std::env::current_exe()?)?,
            started: Timestamp::now(),
        };
        drive_local(run, &backend, &host, false).await;
        Ok(())
    }
}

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

impl<'run> Dispatch<'run> {
    const fn new(operator: &'run Operator<'run>, state: &'run Snapshot, ledger: &'run Environment, root: Option<&'run Claim>) -> Self {
        Self { operator: Some(operator), host: operator.host, project: &operator.project, state, ledger, bound: operator.parallel, include_apps: true, root }
    }

    fn lost(&self, registration: &Registration) -> bool { registration.machine.as_ref().is_some_and(|machine| !self.state.hosts.contains_key(machine)) }

    fn in_maintenance(&self, registration: &Registration) -> bool { registration.machine.as_ref().is_some_and(|machine| Some(machine) == crate::controller::upkeep::unavailable(self.state)) }

    async fn admit(&self, claim: &zirbana_state::Claim<journal::Key, Entry>) -> Result<(), DeploymentError> {
        OptionFuture::from(self.root.map(Claim::require_current)).await.transpose()?;
        claim.require_current().await.map_err(DeploymentError::from)
    }

    // --- [SCHEDULING]

    async fn drain(&self, held: &zirbana_state::Claim<journal::Key, Entry>, affects: impl Fn(&Address) -> bool, reason: Skip) -> Result<(), DeploymentError> {
        let found = held.state();
        let workloads = found.iter().filter_map(|(key, entry)| match entry {
            Entry::Active(timeline) if affects(&key.workload) => Some((key, timeline)),
            Entry::Active(_) | Entry::Archived(_) | Entry::Completed(_) => None,
        });
        let draining = stream::iter(workloads).map(async |(key, recorded)| {
            let mut timeline = recorded.clone();
            for (&id, active) in &recorded.active {
                held.require_current().await?;
                let absent = self.lost(&active.configuration);
                let result = match active.run.status {
                    Status::Queued => Status::Skipped { reason },
                    _ if absent => Status::Unknown { reason: "its machine is no longer recorded".to_owned(), output: None },
                    _ => self.withdraw(active, reason, held).await?,
                };
                let ended = timeline.complete(id, result, !absent).into_iter().collect();
                journal::save(held, key, &timeline, ended).await?;
            }
            match reason {
                Skip::Removed => timeline.retire(),
                Skip::Recovery | Skip::Missed | Skip::Overlap => (),
            }
            for removing in timeline.removing.values().filter(|active| !self.lost(&active.configuration)) {
                held.require_current().await?;
                self.remove(removing).await?;
            }
            timeline.removing.clear();
            journal::save(held, key, &timeline, Vec::new()).await.map_err(DeploymentError::from)
        });
        DeploymentError::all(draining.buffer_unordered(self.bound.get()).filter_map(async |done| done.err()).collect::<Vec<_>>().await)
    }

    fn schedules(&self, address: &Address) -> bool { self.state.schedules_from().is_some() && (self.include_apps || !matches!(address.root(), Segment::App(_))) }

    async fn schedule(&self, run: &Run, store: &ClaimStore, environment: &Name) -> Result<(), DeploymentError> {
        let slots = Semaphore::new(self.bound.get());
        let (mut working, mut busy, mut failures) = (FuturesUnordered::new(), BTreeSet::new(), BTreeMap::new());
        loop {
            let now = Timestamp::now();
            match run.bounded(async || self.work(store, environment, now).await).await {
                Ok((state, workloads)) => working.extend(workloads.into_iter().filter(|(address, _)| busy.insert(address.clone())).map(|(address, running)| {
                    let (state, slots) = (Arc::clone(&state), &slots);
                    async move {
                        let _slot = slots.acquire().await;
                        let dispatch = Dispatch { state: &state, ..*self };
                        let goes_on = match &running {
                            Some(timeline) => dispatch.goes_on(timeline).await,
                            None => false,
                        };
                        let advanced = if goes_on { Ok(()) } else { dispatch.advance(run, store, environment, &address, now).await };
                        (address, advanced)
                    }
                })),
                Err(error) => drop(failures.insert(None, error)),
            }
            let finishing = async {
                while let Some((address, advanced)) = working.next().await {
                    match advanced {
                        Ok(()) => drop(busy.remove(&address)),
                        Err(error) => drop(failures.insert(Some(address.clone()), error.at(address))),
                    }
                }
            };
            if timeout(POLL, finishing).await.is_ok() {
                break DeploymentError::all(failures.into_values());
            }
        }
    }

    async fn work(&self, store: &ClaimStore, environment: &Name, now: Timestamp) -> Result<(Arc<Snapshot>, BTreeMap<Address, Option<Timeline>>), DeploymentError> {
        let state = Arc::new(store.read(environment).await?);
        let dispatch = Dispatch { state: &state, ..*self };
        let registered = registrations(&state, self.operator.is_some())?;
        let (ready, running) = journal::ready(self.ledger, &state.journal, &registered, now, |address| dispatch.schedules(address)).await?;
        let running = running.into_iter().map(|(address, timeline)| (address, Some(timeline)));
        let workloads = ready.into_iter().map(|address| (address, None)).chain(running).collect();
        Ok((state, workloads))
    }

    async fn advance(&self, run: &Run, store: &ClaimStore, environment: &Name, address: &Address, now: Timestamp) -> Result<(), DeploymentError> {
        let claimant = self.host.claimant(format_args!("dispatch {address}"));
        let advancing = store.claimed(run, environment, dispatch_scope([address]), &claimant, async |claim| {
            let state = claim.state();
            let is_available = self.operator.map(|operator| available(operator, &state, address)).transpose()?.unwrap_or(true);
            if !is_available {
                return Ok(());
            }
            let dispatch = Dispatch { state: &state, root: Some(claim), ..*self };
            let registered = registrations(&state, self.operator.is_some())?;
            Box::pin(dispatch.converge(run, address, registered.get(address), dispatch.schedules(address).then_some(now))).await
        });
        match advancing.await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) => Ok(()),
            answer => answer,
        }
    }

    async fn converge(&self, run: &Run, address: &Address, current: Option<&Registration>, through: Option<Timestamp>) -> Result<(), DeploymentError> {
        journal::work(self.ledger, self.host, address, async |claim, key, recorded| {
            let mut timeline = recorded.clone();
            let mut failures = Vec::new();
            let mut finished = Vec::new();
            let calendar = current.filter(|held| held.schedule.is_some());
            let admit = async || self.admit(claim).await;
            for (&id, active) in &recorded.active {
                let changed = active.run.due.is_some() && Some(active.configuration.registered) != calendar.map(|held| held.registered);
                match active.run.status {
                    Status::Queued if current.is_none() || changed => finished.extend(timeline.complete(id, Status::Skipped { reason: Skip::Removed }, !self.lost(&active.configuration))),
                    Status::Queued | Status::Starting { .. } | Status::Running { .. } if self.lost(&active.configuration) => {
                        let status = Status::Unknown { reason: "its machine is no longer recorded".to_owned(), output: None };
                        finished.extend(timeline.complete(id, status, false));
                    }
                    Status::Queued | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => (),
                    Status::Starting { .. } | Status::Running { .. } if self.in_maintenance(&active.configuration) => (),
                    Status::Starting { sent: began } | Status::Running { began, .. } => match self.poll(active, Some((claim, None))).await {
                        Ok(Observed::Completed(status)) => finished.extend(timeline.complete(id, status, true)),
                        Ok(Observed::Awaiting) => (),
                        Ok(Observed::Running(since)) => {
                            let began = since.unwrap_or(began);
                            let stopping = matches!(active.configuration.executable, Executable::Daemon(_))
                                && (matches!(active.run.status, Status::Running { stopping: true, .. }) || expired(active, began, Timestamp::now()));
                            timeline.active.get_mut(&id).ok_or_else(|| refused(address, "lost its active run"))?.run.status = Status::Running { began, stopping };
                            if stopping {
                                admit().await?;
                                journal::save(claim, key, &timeline, core::mem::take(&mut finished)).await?;
                                admit().await?;
                                failures.extend(self.stop(active).await.err());
                            }
                        }
                        Err(error @ DeploymentError::Store(_)) => return Err(error),
                        Err(error) => failures.push(error),
                    },
                }
            }
            match (calendar, through) {
                (Some(stated), Some(now)) if !self.in_maintenance(stated) && !self.lost(stated) => {
                    admit().await?;
                    let due = timeline.due(address, stated, now);
                    let mut uploads = timeline
                        .active
                        .iter_mut()
                        .filter_map(|(id, active)| match &mut active.configuration.executable {
                            Executable::Daemon(daemon) if daemon.uploaded && !recorded.active.contains_key(id) => Some(daemon),
                            Executable::Daemon(_) | Executable::Container(_) => None,
                        })
                        .peekable();
                    if let Some(first) = uploads.peek() {
                        let source = Path::new(&first.service.program);
                        let machine = self.machine(stated.machine.as_ref()).await?;
                        let digest = machine.digests([source], first.service.id.scope.into()).await?.remove(source).ok_or_else(|| refused(address, "its uploaded program is missing"))?;
                        uploads.for_each(|daemon| daemon.digest = Some(digest));
                    }
                    finished.extend(due.into_iter().filter(|run| !run.pending()));
                }
                (Some(_), _) => (),
                (None, _) => timeline.retire(),
            }
            admit().await?;
            journal::save(claim, key, &timeline, finished).await?;
            self.pin(claim, key, &mut timeline, recorded).await?;
            failures.extend(DeploymentError::contained(self.cleanup(claim, key, &mut timeline, None).await)?.err());
            for id in timeline.dispatchable() {
                let launched = async {
                    let Some(launch) = self.prepare(run, claim, key, &mut timeline, id).await? else { return Ok(()) };
                    launch
                        .start(async || {
                            admit().await?;
                            let active = timeline.active.get_mut(&id).ok_or_else(|| refused(address, "lost its queued run"))?;
                            active.run.status = Status::Starting { sent: Timestamp::now() };
                            journal::save(claim, key, &timeline, Vec::new()).await?;
                            admit().await
                        })
                        .await
                };
                match launched.await {
                    Err(error @ DeploymentError::Store(_)) => return Err(error),
                    Err(error) => failures.push(error),
                    Ok(()) => (),
                }
            }
            DeploymentError::all(failures)
        })
        .await
    }

    // --- [MACHINES]

    async fn machine(&self, machine: Option<&Name>) -> Result<Machine, DeploymentError> {
        let Some(machine) = machine else { return Ok(Machine::Local) };
        let absent = || DeploymentError::Unplanned { name: machine.clone() };
        let operator = self.operator.ok_or_else(absent)?;
        let named = operator.environment.ok_or_else(absent)?;
        let held = named.machines.iter().chain(self.state.declared.iter().flat_map(|recorded| &recorded.machines)).find(|held| held.id.name() == machine).ok_or_else(absent)?;
        Ok(Machine::from(operator.connections(named).client(held, self.state).await?))
    }

    async fn docker(&self, machine: &Machine) -> Result<Docker, DeploymentError> {
        match machine {
            Machine::Ssh(connection) => Ok(Docker::connect(zirbana_docker::Host::from(connection))?),
            Machine::Local => self.engine()?.connect().await,
        }
    }

    fn engine(&self) -> Result<LocalEngine<'run>, DockerError> {
        let home = EngineHome::User(&self.host.home);
        let bound = self.state.checkout.as_ref().and_then(|checkout| checkout.docker.as_ref());
        bound.map_or_else(|| LocalEngine::find(home), |engine| Ok(LocalEngine::at(home, engine.socket.clone())))
    }

    async fn services(&self, machine: Option<&Name>) -> Result<ServiceManager, DeploymentError> {
        let machine = self.machine(machine).await?;
        let home = machine.home().await?;
        Ok(manager(machine, &home))
    }

    // --- [STARTUP]

    async fn pin(&self, claim: &zirbana_state::Claim<journal::Key, Entry>, key: &journal::Key, timeline: &mut Timeline, recorded: &Timeline) -> Result<(), DeploymentError> {
        let links = timeline.active.iter().filter(|(_, active)| matches!(active.run.status, Status::Queued) && !self.in_maintenance(&active.configuration)).filter_map(|(&id, active)| {
            let Executable::Daemon(daemon) = &active.configuration.executable else { return None };
            Some((id, &active.run, active.attempt, daemon.digest?, daemon))
        });
        let mut missing = Vec::new();
        for (id, run, attempt, expected, daemon) in links {
            let manager = self.services(run.machine.as_ref()).await?;
            let scope = daemon.service.id.scope;
            let (path, privilege) = (program_path(&manager, scope, &native_name(attempt)), scope.into());
            let digest = || manager.machine.digests([path.as_path()], privilege);
            let existing = OptionFuture::from(recorded.active.contains_key(&id).then(digest)).await.transpose()?.and_then(|mut files| files.remove(&path));
            let found = match existing {
                Some(found) => Some(found),
                None => {
                    self.admit(claim).await?;
                    let link = Placement { path: path.clone(), content: Content::Copy(PathBuf::from(&daemon.service.program)) };
                    manager.machine.place(vec![link], privilege).await?;
                    digest().await?.remove(&path)
                }
            };
            if found != Some(expected) {
                missing.push(id);
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        let lost = missing.into_iter().filter_map(|id| timeline.complete(id, Status::Unknown { reason: "its queued program is no longer available".to_owned(), output: None }, true)).collect();
        self.admit(claim).await?;
        journal::save(claim, key, timeline, lost).await.map_err(DeploymentError::from)
    }

    fn attempt(&self, machine: Option<&Name>, attempt: Uuid) -> Attempt { Attempt::new(machine.map_or(EngineHome::User(&self.host.home), |_| EngineHome::System), attempt) }

    async fn prepare(&self, run: &Run, claim: &zirbana_state::Claim<journal::Key, Entry>, key: &journal::Key, timeline: &mut Timeline, id: Uuid) -> Result<Option<Launch>, DeploymentError> {
        let Some(active) = timeline.active.get(&id).filter(|active| !self.in_maintenance(&active.configuration)) else { return Ok(None) };
        let Registration { machine, executable, timeout, .. } = &active.configuration;
        let host = self.machine(machine.as_ref()).await?;
        let name = native_name(active.attempt);
        self.admit(claim).await?;
        match executable {
            Executable::Container(container) => {
                let docker = match &host {
                    Machine::Local => Box::pin(self.engine()?.start(run, None)).await?.0,
                    Machine::Ssh(_) => self.docker(&host).await?,
                };
                let attempt = self.attempt(machine.as_ref(), active.attempt);
                let timeout = timeout.map(Into::into);
                let declared = ContainerSpec { project: self.project.clone(), ..ContainerSpec::clone(container) };
                let spec = declared.invocation(name.clone(), [Component::try_from(&key.workload)?.label()]);
                let recorded = active.container.as_deref();
                let container = match docker.container(recorded.unwrap_or(&name)).await? {
                    Some(held) => {
                        let marks = labels(&held);
                        let expected = spec.labels()?;
                        let created = held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::CREATED);
                        (created && self.project.owns_invocation(marks, &name) && marks.is_some_and(|marks| expected.iter().all(|(label, value)| marks.get(label) == Some(value))))
                            .ok_or_else(|| refused(&active.run.workload, "its command name is occupied by another or previously started container"))?;
                        let id = id_of(&held)?;
                        recorded.is_none_or(|recorded| recorded == id).ok_or_else(|| refused(&key.workload, "its command container was replaced"))?;
                        id.to_owned()
                    }
                    None if recorded.is_some() => {
                        self.admit(claim).await?;
                        let lost = Status::Unknown { reason: "its prepared command container is no longer present".to_owned(), output: None };
                        let ended = timeline.complete(id, lost, true).into_iter().collect();
                        journal::save(claim, key, timeline, ended).await?;
                        return Ok(None);
                    }
                    None => {
                        let network = self.project.network();
                        self.admit(claim).await?;
                        OptionFuture::from(docker.network(&network.name).await?.is_none().then(|| docker.ensure_network(&self.project.namespace, network))).await.transpose()?;
                        self.admit(claim).await?;
                        docker.create(&spec).await?
                    }
                };
                self.admit(claim).await?;
                if recorded.is_none() {
                    timeline.active.get_mut(&id).ok_or_else(|| refused(&key.workload, "lost its queued run"))?.container = Some(container.clone());
                    journal::save(claim, key, timeline, Vec::new()).await?;
                }
                docker.populate(&spec, &container).await?;
                self.admit(claim).await?;
                attempt.prepare(&host, &container).await?;
                self.worker(host, name, attempt, &docker, container, timeout).await.map(Some)
            }
            Executable::Daemon(daemon) => {
                let digest = daemon.uploaded.then(|| daemon.digest.ok_or_else(|| refused(&key.workload, "its queued program has no recorded digest"))).transpose()?;
                Launch::install(host, daemon.run(name, *timeout), digest).await.map(Some)
            }
        }
    }

    async fn worker(&self, host: Machine, name: String, attempt: Attempt, docker: &Docker, id: String, timeout: Option<Duration>) -> Result<Launch, DeploymentError> {
        let socket = docker.host().local_socket().unwrap_or_else(|| docker.host().engine_socket()).to_owned();
        let duty = Duty::Command(attempt.command(id, socket, timeout));
        match host {
            Machine::Local => {
                let mut worker = Command::new(&self.host.engine.path);
                worker.as_std_mut().setsid(true);
                worker.args(Duty::command()).env(VARIABLE, duty.encode()?).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                Ok(Launch::Local(worker))
            }
            Machine::Ssh(_) => {
                let service = duty.service(ServiceId::new(name, Scope::System), &engine_path(EngineHome::System))?;
                let service = Service { start: Activation::OnRequest, restart: Restart::OnFailure, ..service };
                Launch::install(host, service, None).await
            }
        }
    }

    // --- [OBSERVATION]

    async fn goes_on(&self, timeline: &Timeline) -> bool {
        let sent = timeline.active.values().filter(|active| !matches!(active.run.status, Status::Queued));
        let looking = stream::iter(sent).then(async |active| match active.run.status {
            Status::Running { began, stopping: false } if !self.lost(&active.configuration) && !expired(active, began, Timestamp::now()) =>
                matches!(self.poll(active, None).await, Ok(Observed::Running(_))),
            Status::Queued | Status::Starting { .. } | Status::Running { .. } | Status::Exited { .. } | Status::Skipped { .. } | Status::Unknown { .. } => false,
        });
        looking.all(ready).await
    }

    async fn poll(&self, active: &Active, claimed: Option<(&zirbana_state::Claim<journal::Key, Entry>, Option<Skip>)>) -> Result<Observed, DeploymentError> {
        let Registration { machine, executable, timeout, .. } = &active.configuration;
        let name = native_name(active.attempt);
        match executable {
            Executable::Container(_) => {
                let id = active.container.as_deref().ok_or_else(|| refused(&active.run.workload, "has no recorded command container"))?;
                let attempt = self.attempt(machine.as_ref(), active.attempt);
                let host = self.machine(machine.as_ref()).await?;
                let outcome = match claimed {
                    Some((claim, Some(reason))) => {
                        self.admit(claim).await?;
                        attempt.cancel(&host, id, reason).await?
                    }
                    Some((_, None)) | None => attempt.read(&host, id).await?,
                };
                if let Some(status) = outcome {
                    return Ok(Observed::Completed(status));
                }
                let held = match &host {
                    Machine::Local => attempt.is_held().await?,
                    Machine::Ssh(_) => {
                        let manager = manager(host.clone(), &host.home().await?);
                        let status = manager.status(Scope::System, &name).await?.ok_or_else(|| refused(&active.run.workload, "its service manager is offline"))?;
                        status.needs_stop()
                    }
                };
                if held {
                    let docker = self.docker(&host).await?;
                    return match docker.container(id).await?.and_then(|container| container.state) {
                        Some(state) if state.running == Some(true) => Ok(Observed::Running(state.started_at.and_then(|at| at.parse().ok()))),
                        _ => Ok(Observed::Awaiting),
                    };
                }
                let Some((claim, _)) = claimed else { return Ok(Observed::Awaiting) };
                self.admit(claim).await?;
                match attempt.recover(&host, id).await? {
                    Some(status) => Ok(Observed::Completed(status)),
                    None => {
                        let docker = self.docker(&host).await?;
                        let launch = self.worker(host, name, attempt, &docker, id.to_owned(), timeout.map(Into::into)).await?;
                        launch.start(async || self.admit(claim).await).await?;
                        Ok(Observed::Awaiting)
                    }
                }
            }
            Executable::Daemon(daemon) => {
                let manager = self.services(machine.as_ref()).await?;
                let id = ServiceId::new(name, daemon.service.id.scope);
                let status = manager.status(id.scope, &id.name).await?.ok_or_else(|| refused(&active.run.workload, "its service manager is offline"))?;
                match status.process {
                    ProcessState::NotLoaded if status.is_active() => Ok(Observed::Running(status.since)),
                    ProcessState::NotLoaded => {
                        let lost = || match active.run.status {
                            Status::Starting { .. } => "the machine could not confirm whether the command started".to_owned(),
                            _ => "the machine no longer holds its exit status".to_owned(),
                        };
                        let (output, reason) = captured_output(native_output(&manager, &id).await, Some(lost()));
                        Ok(Observed::Completed(Status::Unknown { reason: reason.unwrap_or_else(lost), output }))
                    }
                    ProcessState::Running { .. } => Ok(Observed::Running(status.since)),
                    ProcessState::Ended(exit) => {
                        let (code, signal) = match exit {
                            ExitStatus::Exited(code) => (Some(code), None),
                            ExitStatus::Signalled(signal) => (None, Some(signal)),
                        };
                        let timed_out = matches!(active.run.status, Status::Running { stopping: true, .. })
                            || status.result.as_deref() == Some("timeout")
                            || manager.manager == Manager::Launchd && timeout.is_some() && signal == Some(SignalKind::alarm().as_raw_value());
                        let (output, reason) = captured_output(native_output(&manager, &id).await, status.result.filter(|result| result != "success"));
                        Ok(Observed::Completed(Status::Exited { ended: status.exited_at.unwrap_or_else(Timestamp::now), code, signal, timed_out, output, reason }))
                    }
                }
            }
        }
    }

    // --- [WITHDRAWAL]

    async fn stop(&self, active: &Active) -> Result<(), DeploymentError> {
        let Registration { machine, executable, .. } = &active.configuration;
        match executable {
            Executable::Container(_) => {
                let id = active.container.as_deref().ok_or_else(|| refused(&active.run.workload, "has no recorded command container"))?;
                Ok(self.docker(&self.machine(machine.as_ref()).await?).await?.stop(id).await?)
            }
            Executable::Daemon(daemon) => Ok(self.services(machine.as_ref()).await?.control(&ServiceId::new(native_name(active.attempt), daemon.service.id.scope), Control::Stop).await?),
        }
    }

    async fn withdraw(&self, active: &Active, reason: Skip, held: &zirbana_state::Claim<journal::Key, Entry>) -> Result<Status, DeploymentError> {
        loop {
            match self.poll(active, Some((held, Some(reason)))).await? {
                Observed::Completed(status) => return Ok(status),
                Observed::Awaiting => (),
                Observed::Running(_) => {
                    held.require_current().await?;
                    self.stop(active).await?;
                }
            }
            sleep(POLL).await;
        }
    }

    // --- [CLEANUP]

    async fn cleanup(&self, claim: &zirbana_state::Claim<journal::Key, Entry>, key: &journal::Key, timeline: &mut Timeline, only: Option<Uuid>) -> Result<(), DeploymentError> {
        let pending = timeline.removing.iter().filter(|(id, active)| only.is_none_or(|selected| selected == **id) && !self.in_maintenance(&active.configuration));
        let removing = stream::iter(pending).then(async |(&id, active)| {
            self.admit(claim).await?;
            OptionFuture::from((!self.lost(&active.configuration)).then(|| self.remove(active))).await.transpose()?;
            Ok::<_, DeploymentError>(id)
        });
        let (removed, errors): (Vec<_>, Vec<_>) = removing.collect::<Vec<_>>().await.into_iter().partition_result();
        if !removed.is_empty() {
            removed.into_iter().for_each(|id| drop(timeline.removing.remove(&id)));
            journal::save(claim, key, timeline, Vec::new()).await?;
        }
        DeploymentError::all(errors)
    }

    async fn remove(&self, active: &Active) -> Result<(), DeploymentError> {
        let Registration { machine, executable, .. } = &active.configuration;
        let name = native_name(active.attempt);
        let uninstall = async |scope: Scope| {
            let manager = self.services(machine.as_ref()).await?;
            manager.reconcile(&name, &[], NonZero::<usize>::MIN).await?;
            manager.machine.place([(manager.log_path(&ServiceId::new(name.clone(), scope)), Content::Absent)], Privilege::from(scope)).await?;
            Ok::<_, DeploymentError>(manager)
        };
        match executable {
            Executable::Daemon(daemon) => {
                let scope = daemon.service.id.scope;
                let manager = uninstall(scope).await?;
                let pinned = daemon.uploaded.then(|| program_path(&manager, scope, &name));
                OptionFuture::from(pinned.as_deref().map(|path| manager.machine.place([(path, Content::Absent)], scope.into()))).await.transpose()?;
            }
            Executable::Container(_) => {
                let host = match machine {
                    Some(_) => uninstall(Scope::System).await?.machine,
                    None => Machine::Local,
                };
                let docker = self.docker(&host).await?;
                match active.container.as_deref() {
                    Some(id) => docker.remove_stopped(id).await?,
                    None => {
                        let found = docker.container(&name).await?;
                        let owned = found.as_ref().filter(|held| self.project.owns_invocation(labels(held), &name));
                        OptionFuture::from(owned.map(id_of).transpose()?.map(|id| docker.remove_stopped(id))).await.transpose()?;
                    }
                }
                self.attempt(machine.as_ref(), active.attempt).remove(&host).await?;
            }
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCHEDULING]

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let store = operator.store().await?;
    let ledger = journal::partition(store, environment);
    Dispatch::new(&operator, &Snapshot::default(), &ledger, None).schedule(run, store, environment).await
}

pub(crate) async fn drive_local(run: &Run, backend: &Name, host: &Host, include_apps: bool) {
    let home = EngineHome::User(&host.home);
    let project = checkout(backend, &host.root);
    let store = ClaimStore::checkout(home, &project.name);
    let local = literal!(Name, LOCAL);
    let ledger = journal::partition(&store, &local);
    let driving = async {
        loop {
            let next = async {
                let lock = home.path(Location::CheckoutLock { project: &project.name });
                let Some(_holding) = Lock::acquire_if_async(lock, Access::Shared, Condition::Free).await? else { return Ok(()) };
                let dispatch = Dispatch { operator: None, host, project: &project, state: &Snapshot::default(), ledger: &ledger, bound: run.parallel, include_apps, root: None };
                dispatch.schedule(run, &store, &local).await
            };
            let next = Box::pin(next).await;
            next.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not advance local workloads"));
            sleep(POLL).await;
        }
    };
    tokio::select! {
        _ = Box::pin(driving) => (),
        _ = run.interrupted() => (),
    }
}

pub(crate) async fn running_daemons(store: &ClaimStore, environment: &Name) -> Result<BTreeSet<ServiceId>, DeploymentError> {
    let active = journal::active(&journal::partition(store, environment)).await?;
    let daemons = active.into_iter().filter_map(|active| match active.configuration.executable {
        Executable::Daemon(daemon) => Some(ServiceId::new(native_name(active.attempt), daemon.service.id.scope)),
        Executable::Container(_) => None,
    });
    Ok(daemons.collect())
}

// --- [REQUESTS]

pub(crate) async fn history(run: &Run, operator: &Operator<'_>, address: &Address, limit: NonZero<usize>) -> Result<Vec<WorkloadRun>, DeploymentError> {
    let (state, ledger, runs) = run
        .bounded(async || {
            let state = operator.state().await?;
            let ledger = journal::partition(operator.store().await?, &operator.name());
            let runs = journal::history(&ledger, &state.journal, address, limit).await?;
            Ok::<_, DeploymentError>((state, ledger, runs))
        })
        .await?;
    let dispatch = Dispatch::new(operator, &state, &ledger, None);
    let observed = stream::iter(runs).map(async |(recorded, identity)| {
        let Some((attempt, id)) = identity else { return Ok(recorded) };
        let machine = recorded.machine.as_ref();
        let outcome = run.bounded(async || dispatch.attempt(machine, attempt).read(&dispatch.machine(machine).await?, &id).await).await;
        match outcome {
            Ok(Some(status)) => Ok(WorkloadRun { status, ..recorded }),
            Ok(None) => Ok(recorded),
            Err(error @ DeploymentError::Ended { .. }) => Err(error),
            Err(error) => {
                tracing::warn!(workload = %address, run = %recorded.id, error = %Report::new(error), "could not read the host outcome, showing the journal entry");
                Ok(recorded)
            }
        }
    });
    observed.buffered(run.parallel.get()).try_collect().await
}

pub(crate) async fn start(run: &Run, operator: &Operator<'_>, address: &Address, id: Uuid) -> Result<WorkloadRun, DeploymentError> {
    matches!(address.segments(), [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]).ok_or_else(|| refused(address, "cannot run on request"))?;
    let ledger = journal::partition(run.bounded(async || operator.store().await).await?, &operator.name());
    let enqueue = async || {
        operator
            .claimed(run, dispatch_scope([address]), format_args!("request {address} {id}"), async |root| {
                let state = root.state();
                journal::work(&ledger, operator.host, address, async |claim, key, recorded| {
                    if let Some(previous) = journal::previous(claim.found(), address, id) {
                        if recorded.removing.contains_key(&id) {
                            let dispatch = Dispatch::new(operator, &state, &ledger, Some(root));
                            let cleanup = dispatch.cleanup(claim, key, &mut recorded.clone(), Some(id)).await;
                            cleanup.unwrap_or_else(|error| tracing::warn!(workload = %address, run = %id, error = %Report::new(error), "could not remove the completed workload's runtime yet"));
                        }
                        return Ok(previous);
                    }
                    let configuration = registrations(&state, operator.environment.is_some())?.remove(address).ok_or_else(|| refused(address, "has no deployed on-demand command"))?;
                    available(operator, &state, address)?.ok_or_else(|| refused(address, "is paused for data recovery"))?;
                    let mut timeline = recorded.clone();
                    let queued = timeline.request(id, address, &configuration, Timestamp::now());
                    let completed = matches!(queued.status, Status::Skipped { .. }).then(|| queued.clone()).into_iter().collect();
                    root.require_current().await?;
                    journal::save(claim, key, &timeline, completed).await?;
                    Ok(queued)
                })
                .await
            })
            .await
    };
    let contention = ExponentialBuilder::default().with_max_delay(POLL).without_max_times().with_jitter();
    let accepted = run.bounded(async || enqueue.retry(contention).when(|error| matches!(error, DeploymentError::Store(StateFailure::Held { .. }))).await).await;
    let recorded = async || run.bounded(async || journal::find(&ledger, address, id).await.map_err(DeploymentError::from)).await.ok().flatten();
    let receipt = match accepted {
        Ok(held) if !held.pending() => return Ok(held),
        Ok(queued) => queued,
        Err(error) => return recorded().await.ok_or_else(|| error.during(format!("request {address} with ID {id}. Retry using --id {id}"))),
    };
    let result = run.bounded(async || follow(run, operator, &ledger, address, id).await).await;
    match result {
        Ok(followed) => Ok(followed.unwrap_or(receipt)),
        Err(error) => {
            tracing::warn!(workload = %address, run = %id, error = %Report::new(error), "workload accepted, unable to follow it");
            Ok(recorded().await.unwrap_or(receipt))
        }
    }
}

async fn is_dispatched(operator: &Operator<'_>) -> Result<bool, DeploymentError> {
    match operator.environment {
        Some(_) => Ok(operator.document.state.is_some() && crate::controller::installed(&operator.store().await?.environment(&operator.name())).await?),
        None => {
            let manager = manager(Machine::Local, &operator.host.home);
            let name = format!("{}{WORKLOADS}", service_prefix(&operator.project));
            Ok(manager.status(Scope::User, &name).await.is_ok_and(|status| status.is_some_and(|status| status.is_active())))
        }
    }
}

pub(crate) async fn wait_until_ended(run: &Run, operator: &Operator<'_>, address: &Address, id: Uuid) -> Result<(), DeploymentError> {
    let ledger = journal::partition(operator.store().await?, &operator.name());
    let is_dispatched = is_dispatched(operator).await?;
    loop {
        let driven = OptionFuture::from((!is_dispatched).then(|| Box::pin(follow(run, operator, &ledger, address, id)))).await.transpose();
        match driven {
            Ok(_) | Err(DeploymentError::Store(StateFailure::Held { .. })) => (),
            Err(error) => return Err(error),
        }
        if journal::find(&ledger, address, id).await?.is_none_or(|found| !found.pending()) {
            return Ok(());
        }
        sleep(POLL).await;
    }
}

async fn follow(run: &Run, operator: &Operator<'_>, ledger: &Environment, address: &Address, id: Uuid) -> Result<Option<WorkloadRun>, DeploymentError> {
    let dispatch = async || {
        let state = operator.state().await?;
        let (_, running) = journal::ready(ledger, &state.journal, &registrations(&state, operator.environment.is_some())?, Timestamp::now(), |_| false).await?;
        if let Some(timeline) = running.get(address)
            && Dispatch::new(operator, &state, ledger, None).goes_on(timeline).await
        {
            return journal::find(ledger, address, id).await.map_err(DeploymentError::from);
        }
        operator
            .claimed(run, dispatch_scope([address]), format_args!("dispatch {address}"), async |root| {
                let state = root.state();
                let registered = registrations(&state, operator.environment.is_some())?;
                let current = registered.get(address);
                let dispatch = Dispatch::new(operator, &state, ledger, Some(root));
                if current.is_some_and(|held| dispatch.in_maintenance(held)) || !available(operator, &state, address)? {
                    return Ok(None);
                }
                Box::pin(dispatch.converge(run, address, current, None)).await?;
                journal::find(ledger, address, id).await.map_err(DeploymentError::from)
            })
            .await
    };
    let background = is_dispatched(operator).await?;
    loop {
        match dispatch().await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) if !background => (),
            Ok(Some(held)) if !background && held.pending() => (),
            result => return result,
        }
        sleep(POLL).await;
    }
}

fn dispatch_scope<'work>(workloads: impl IntoIterator<Item = &'work Address>) -> zirbana_state::Scope {
    zirbana_state::Scope::default().reading(workloads.into_iter().map(|address| address.root().clone()).chain([Segment::Backup]))
}

fn available(operator: &Operator<'_>, state: &Snapshot, address: &Address) -> Result<bool, DeploymentError> {
    let waiting = replacement::waiting(operator, state)?;
    Ok(replacement::writer(address).is_none_or(|owner| !waiting.contains(&owner)))
}

// --- [WITHDRAWAL]

pub(crate) async fn pause(run: &Run, operator: &Operator<'_>, state: &Snapshot, owners: &BTreeSet<Address>) -> Result<(), DeploymentError> {
    let ledger = journal::partition(operator.store().await?, &operator.name());
    if owners.is_empty() || !ledger.is_initialized().await? {
        return Ok(());
    }
    let dispatch = Dispatch { bound: run.parallel, ..Dispatch::new(operator, state, &ledger, None) };
    let held = ledger.claim(journal::scope(owners), &operator.host.claimant("pause workloads for data recovery")).await?;
    let stopped = run.bounded(async || dispatch.drain(&held, |address| replacement::writer(address).is_some_and(|owner| owners.contains(&owner)), Skip::Recovery).await).await;
    DeploymentError::cleaned(stopped, held.release().await.map_err(DeploymentError::from))
}

pub(crate) async fn retire<T>(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    keeps: impl Fn(&Address) -> bool,
    removing: impl AsyncFnOnce() -> Result<T, DeploymentError>,
) -> Result<T, DeploymentError> {
    let ledger = journal::partition(operator.store().await?, &operator.name());
    if !ledger.is_initialized().await? {
        return removing().await;
    }
    let dispatch = Dispatch { bound: run.parallel, ..Dispatch::new(operator, state, &ledger, None) };
    let held = ledger.claim(zirbana_state::Scope::everything(), &operator.host.claimant("destroy workloads")).await?;
    let drained = async {
        run.bounded(async || dispatch.drain(&held, |address| !keeps(address), Skip::Removed).await).await?;
        held.require_current().await?;
        removing().await
    }
    .await;
    DeploymentError::cleaned(drained, held.release().await.map_err(DeploymentError::from))
}

// --- [OUTCOMES]

fn native_name(id: Uuid) -> String { format!("{RESOURCE_PREFIX}run.{}", id.simple()) }

fn program_path(manager: &ServiceManager, scope: Scope, name: &str) -> PathBuf { manager.folders(scope).programs.join(format!("{name}.bin")) }

fn expired(active: &Active, began: Timestamp, now: Timestamp) -> bool { active.configuration.timeout.is_some_and(|limit| now.duration_since(began) >= *limit.as_ref()) }

async fn native_output(manager: &ServiceManager, id: &ServiceId) -> Result<String, DeploymentError> {
    let mut output = Capture::new(OUTPUT_BYTES);
    let query = LogQuery { source: id.clone().into(), start: LogStart::Last(OUTPUT_LINES), .. };
    let mut items = manager.logs(&query).await?;
    while let Some(item) = items.try_next().await? {
        match item {
            LogItem::Entry(entry) => {
                output.push(entry.message.as_bytes());
                output.push(b"\n");
            }
            LogItem::Unreadable { error, .. } => return Err(error.into()),
            LogItem::Gap => (),
        }
    }
    Ok(String::from_utf8_lossy_owned(output.finish().into()))
}

pub(super) fn captured_output(captured: Result<String, DeploymentError>, reason: Option<String>) -> (Option<String>, Option<String>) {
    match captured {
        Ok(output) => (Some(output), reason),
        Err(error) => {
            let output = format!("output unavailable ({})", Report::new(error));
            (
                None,
                Some(match reason {
                    Some(reason) => format!("{reason}. {output}"),
                    None => output,
                }),
            )
        }
    }
}
