use core::fmt;
use core::future::ready;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use futures::future::{LocalBoxFuture, OptionFuture};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use oci_spec::image::Digest;
use serde::Serialize;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::sleep;
use tokio_util::sync::{CancellationToken, DropGuard};
use zirbana::app::process::Ready;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Producer, Segment};
use zirbana_build::Watcher;
use zirbana_docker::Project;
use zirbana_docker::containers::Exit;
use zirbana_docker::containers::events::{Action, ContainerEvent};
use zirbana_docker::containers::exec::Limits;
use zirbana_jobs::postgres::RunningRelay;
use zirbana_provisioning::graph::Wait;
use zirbana_provisioning::history::History;

use self::builds::{Artifact, Prepared, Source};
use self::environment::{Attempt, Lease, LocalEnvironment, Scope};
use self::revision::{Capture, Revision};
use self::start::Drain;
use crate::accounts::Secrets;
use crate::application::workloads::drive_local;
use crate::errors::class::FailureClass;
use crate::host::ownership::{Component, checkout};
use crate::host::progress::{self, Current, Phase, Progress, Serving, Session};
use crate::host::{Host, Run};
use crate::plan::report::Plan;
use crate::releases::{Applied, Outcome};
use crate::services::postgres::queues::relays::finish;
use crate::state::work::Infrastructure;
use crate::{DeploymentError, Failure};

// --- [MODULES] -------------------------------------------------------------------------

pub mod addresses;
mod builds;
pub mod checkouts;
pub mod cleanup;
pub mod command;
pub mod configuration;
pub mod copies;
pub mod docker;
pub(crate) mod environment;
pub mod fixtures;
mod graph;
mod revision;
pub mod sessions;
mod settings;
mod start;
pub mod telemetry;
pub mod writers;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Update<'session> {
    pub session: &'session Session,
    #[serde(skip)]
    pub lines: &'session [String],
}

impl fmt::Display for Update<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.lines.iter().try_for_each(|line| writeln!(out, "{line}")) }
}

// --- [EVENTS]

enum Event {
    Captured(String),
    Read(Result<Arc<Revision>, DeploymentError>),
    Built { artifact: Artifact, source: Digest, built: Result<Arc<Prepared>, DeploymentError> },
    Attempted(Box<Attempted>),
    Container(ContainerEvent),
    Listed(Vec<ContainerSummary>),
    Reacted { component: Address, current: Option<Current> },
    Substituted(BTreeSet<Address>),
    Lost(DeploymentError),
    Progress(Progress),
    Recorded(Progress),
}

struct Tasks<'up> {
    run: Run,
    reports: UnboundedSender<Event>,
    events: UnboundedReceiver<Event>,
    running: FuturesUnordered<LocalBoxFuture<'up, ()>>,
}

impl<'up> Tasks<'up> {
    fn new(run: &Run) -> Self {
        let (reports, events) = unbounded_channel();
        let mailbox = reports.clone();
        let run = run.watched(move |event| drop(mailbox.send(Event::Progress(event.clone()))));
        Self { run, reports, events, running: FuturesUnordered::new() }
    }

    fn start(&self, task: impl AsyncFnOnce(UnboundedSender<Event>) + 'up) {
        let reports = self.reports.clone();
        self.running.push(async move { task(reports).await }.boxed_local());
    }

    async fn next(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            tokio::select! {
                biased;
                _ = self.events.recv_many(&mut events, 256) => break events,
                Some(()) = self.running.next() => (),
            }
        }
    }
}

// --- [BUILDS]

enum Build {
    Running { source: Digest, _cancelled_on_drop: DropGuard },
    Ready(Arc<Prepared>),
    Refused { source: Option<Digest>, failure: Arc<DeploymentError> },
}

impl Build {
    fn source(&self) -> Option<&Digest> {
        match self {
            Self::Running { source, .. } => Some(source),
            Self::Ready(prepared) => Some(&prepared.source),
            Self::Refused { source, .. } => source.as_ref(),
        }
    }

    fn unbuilt_tasks(builds: &BTreeMap<Artifact, Self>, revision: &Revision, released: &BTreeMap<Address, String>) -> BTreeSet<Address> {
        let building = builds.iter().filter(|(_, build)| matches!(build, Self::Running { .. })).filter_map(|(artifact, _)| revision.source(artifact));
        building.flat_map(|source| &source.tasks).filter(|(task, inputs)| released.get(*task) != Some(*inputs)).map(|(task, _)| task.clone()).collect()
    }
}

// --- [ATTEMPTS]

#[derive(Clone)]
struct Basis {
    revision: Arc<Revision>,
    artifacts: BTreeSet<Artifact>,
    unbuilt_tasks: BTreeSet<Address>,
}

#[derive(Default)]
struct Attempted {
    basis: Option<Basis>,
    history: History<Infrastructure, DeploymentError>,
    outcome: Outcome,
    completed: BTreeSet<Address>,
    released: BTreeMap<Address, String>,
    relays: Vec<RunningRelay>,
}

enum Attempting {
    Idle(Box<Attempted>),
    Running { basis: Basis, drain: Drain },
}

// --- [DRIVER]

struct Driver<'up> {
    run: Run,
    host: &'up Host,
    tasks: Tasks<'up>,
    session: Session,
    lines: Vec<String>,
    revision: Option<Arc<Revision>>,
    failure: Option<DeploymentError>,
    is_reading: bool,
    builds: BTreeMap<Artifact, Build>,
    attempting: Attempting,
    reacting: BTreeMap<Address, Reacting>,
    successors: BTreeMap<Address, String>,
    returned: BTreeSet<Address>,
    substituted: BTreeSet<Address>,
    is_changed: bool,
}

// --- [REACTIONS]

struct Reacting {
    from: Current,
    later: Vec<ContainerEvent>,
}

enum Reaction {
    None,
    Attempt,
    Gone,
    Succeeded,
    Withdrawn,
    Exited { source: Option<Digest>, exit: Exit },
    Started { source: Option<Digest> },
}

impl Reaction {
    fn of(kind: Kind, component: &progress::Component, (id, successor): (&str, Option<&str>), action: Action) -> Self {
        let serves = |serving: &Serving| serving.container.as_deref() == Some(id);
        match (action, &component.current) {
            (Action::Exited { .. } | Action::Removed, _) if successor == Some(id) => Self::Withdrawn,
            _ if component.update.as_ref().is_some_and(Phase::is_working) => Self::None,
            (Action::Exited { exit, .. }, Current::Serving(serving)) if serves(serving) => Self::Exited { source: serving.source.clone(), exit },
            (Action::Started, Current::Serving(serving)) if serving.container.is_some() && !serves(serving) && matches!(kind, Kind::Process | Kind::Container) => Self::Succeeded,
            (Action::Started, Current::Exited { source, .. }) if matches!(kind, Kind::Process | Kind::Container) => Self::Started { source: source.clone() },
            (Action::Started | Action::Removed, Current::Exited { .. }) => Self::Attempt,
            (Action::Removed, Current::Serving(serving)) if serves(serving) => Self::Attempt,
            (
                Action::Created
                | Action::Started
                | Action::Exited { .. }
                | Action::OutOfMemory
                | Action::Healthy
                | Action::Unhealthy
                | Action::Paused
                | Action::Resumed
                | Action::Updated
                | Action::Signalled
                | Action::Removed,
                Current::Absent | Current::Serving(_) | Current::External(_) | Current::Exited { .. } | Current::Completed { .. },
            ) => Self::None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn inspect(run: &Run, document: &Document, host: &Host) -> Result<Plan, DeploymentError> {
    run.bounded(async || Box::pin(LocalEnvironment::installed(document, host, run.parallel).await?.inspect(run)).await).await
}

pub async fn apply(run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
    let environment = run.bounded(async || LocalEnvironment::installed(document, host, run.parallel).await).await?;
    Box::pin(environment.apply(run)).await
}

pub(crate) async fn up(run: &Run, host: &Host, scope: Scope, reply: &mut dyn FnMut(&Update<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let watcher = Watcher::open(&host.root).map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source).during("watch the files of the checkout"))?;
    let tasks = Tasks::new(run);
    let reading = tasks.run.clone();
    tasks.start(async move |reports| follow_edits(&reading, host, &scope, watcher, &reports).await);
    tasks.start(|_| cleanup::collect_if_due(&host.home));
    let driver = Driver {
        run: run.clone(),
        host,
        tasks,
        session: Session::default(),
        lines: Vec::new(),
        revision: None,
        failure: None,
        is_reading: true,
        builds: BTreeMap::new(),
        attempting: Attempting::Idle(Box::default()),
        reacting: BTreeMap::new(),
        successors: BTreeMap::new(),
        returned: BTreeSet::new(),
        substituted: BTreeSet::new(),
        is_changed: false,
    };
    Box::pin(driver.follow(reply)).await
}

// --- [EDITS]

async fn follow_edits(run: &Run, host: &Host, scope: &Scope, mut watcher: Watcher, reports: &UnboundedSender<Event>) {
    let (mut captured, mut revision) = (None::<Capture>, None::<Arc<Revision>>);
    let mut reading = None::<LocalBoxFuture<'_, Result<Arc<Revision>, DeploymentError>>>;
    loop {
        tokio::select! {
            () = watcher.edited() => match Capture::read(host, revision.as_deref(), captured.as_ref()).await {
                Ok(capture) if captured.as_ref() == Some(&capture) => (),
                Ok(capture) => {
                    drop(reports.send(Event::Captured(revision::name(&capture.tree))));
                    watcher.watch(&capture.tree, capture.named.keys().cloned());
                    let (run, earlier) = (run.renewed(), revision.clone());
                    captured = Some(capture.clone());
                    reading = Some(Secrets::fresh(async move { Revision::read(&run, host, scope, capture, earlier).await }).boxed_local());
                }
                Err(failure) => {
                    reading = None;
                    drop(reports.send(Event::Read(Err(failure))));
                }
            },
            Some(read) = OptionFuture::from(reading.as_mut()) => {
                reading = None;
                if let Ok(read) = &read {
                    watcher.watch(&read.capture.tree, read.capture.named.keys().cloned());
                    (captured, revision) = (Some(read.capture.clone()), Some(Arc::clone(read)));
                }
                drop(reports.send(Event::Read(read)));
            }
        }
    }
}

// --- [CONTAINERS]

async fn follow_containers(lease: Lease, project: Project, reports: &UnboundedSender<Event>) {
    const PAUSE: Duration = Duration::from_secs(1);
    let (mut since, mut substituted) = (Timestamp::now(), BTreeSet::new());
    loop {
        let mut events = pin!(lease.reached.docker.events(&project, since));
        loop {
            let event = tokio::select! {
                event = events.next() => event.map(Some),
                () = sleep(PAUSE) => Some(None),
            };
            let replaced = lease.addresses.substituted().await.unwrap_or_else(|failure| {
                tracing::warn!(error = %Report::new(failure), "cannot see which programs of this computer stand in for a process");
                substituted.clone()
            });
            if replaced != substituted {
                drop(reports.send(Event::Substituted(replaced.clone())));
                substituted = replaced;
            }
            match event {
                Some(Some(Ok(event))) => {
                    since = event.at;
                    drop(reports.send(Event::Container(event)));
                }
                Some(Some(Err(failure))) => tracing::debug!(error = %Report::new(failure), "the events of the containers end, so the containers are listed and followed from now"),
                Some(None) => (),
                None => break,
            }
        }
        sleep(PAUSE).await;
        let now = Timestamp::now();
        if let Ok(listed) = lease.reached.docker.project_containers(&project).await {
            since = now;
            drop(reports.send(Event::Listed(listed)));
        }
    }
}

impl Driver<'_> {
    async fn follow(mut self, reply: &mut dyn FnMut(&Update<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let run = self.run.clone();
        let following = async {
            let starting = async || {
                while !self.session.settled {
                    self.advance(reply).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            run.bounded(starting).await?;
            self.refusal()?;
            if let Some(revision) = self.revision.clone() {
                let (run, host) = (self.tasks.run.unlimited(), self.host);
                self.tasks.start(async move |_| drive_local(&run, &revision.declared.definition().document().backend, host).await);
            }
            let serving = async || -> Result<(), DeploymentError> {
                loop {
                    self.advance(reply).await?;
                }
            };
            run.serve(serving).await
        };
        let ended = following.await;
        finish(self.close().await, ended).await
    }

    async fn advance(&mut self, reply: &mut dyn FnMut(&Update<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        for event in self.tasks.next().await {
            self.apply(event)?;
        }
        self.attempt();
        self.withhold();
        self.settle();
        if core::mem::take(&mut self.is_changed) { reply(&Update { session: &self.session, lines: &core::mem::take(&mut self.lines) }) } else { Ok(()) }
    }

    fn fold(&mut self, event: &Progress) {
        self.is_changed |= !event.is_live();
        self.lines.extend(self.session.apply(event, Timestamp::now()));
    }

    fn report(&mut self, event: Progress) {
        self.fold(&event);
        self.run.progressed(event);
    }

    fn apply(&mut self, event: Event) -> Result<(), DeploymentError> {
        match event {
            Event::Progress(progress) => self.fold(&progress),
            Event::Recorded(progress) => {
                let is_ours = |address: &Address| address.kind() != Kind::Container || self.revision.as_ref().is_some_and(|revision| revision.declared.declares(address));
                if matches!(&progress, Progress::Output { address, .. } | Progress::Exception { address, .. } if is_ours(address)) {
                    self.report(progress);
                }
            }
            Event::Captured(revision) => {
                self.is_reading = true;
                self.report(Progress::Revision { revision: Some(revision) });
            }
            Event::Read(Ok(revision)) => self.read(&revision),
            Event::Read(Err(failure)) => {
                self.is_reading = false;
                self.fail(&failure);
                self.failure = Some(failure);
            }
            Event::Built { artifact, source, built } => self.built(artifact, source, built),
            Event::Attempted(attempted) => self.attempted(attempted),
            Event::Container(event) => self.observe(event),
            Event::Listed(containers) => self.compare(containers),
            Event::Reacted { component, current } => self.reacted(component, current),
            Event::Substituted(substituted) => {
                self.returned.extend(&self.substituted - &substituted);
                self.substituted = substituted;
            }
            Event::Lost(failure) => return Err(failure),
        }
        Ok(())
    }

    fn withhold(&mut self) {
        while matches!(self.attempting, Attempting::Idle(_))
            && let Some((address, needs)) = self.blocked()
        {
            self.change(&address, Phase::Withheld { needs });
        }
    }

    fn settle(&mut self) {
        let is_building = self.builds.values().any(|build| matches!(build, Build::Running { .. }));
        let is_idle = !self.is_reading && !is_building && matches!(self.attempting, Attempting::Idle(_));
        if is_idle && !self.session.settled {
            self.report(Progress::Settled);
        }
    }

    fn refusal(&mut self) -> Result<(), DeploymentError> {
        let serves = |is_counted: fn(Kind) -> bool| self.session.components.iter().any(|(address, component)| matches!(component.current, Current::Serving(_)) && is_counted(address.kind()));
        let has_apps = self.revision.as_ref().is_some_and(|revision| !revision.sources.is_empty());
        if serves(if has_apps { |kind| kind == Kind::Process } else { |_| true }) {
            return Ok(());
        }
        let attempted = if let Attempting::Idle(attempted) = &mut self.attempting { core::mem::take(&mut attempted.outcome).into_errors().collect() } else { Vec::new() };
        let unbuilt = self.builds.values().filter_map(|build| if let Build::Refused { failure, .. } = build { Some(DeploymentError::from(Arc::clone(failure))) } else { None });
        DeploymentError::all(self.failure.take().into_iter().chain(attempted).chain(unbuilt))
    }

    async fn close(mut self) -> Vec<RunningRelay> {
        loop {
            match &self.attempting {
                Attempting::Idle(_) => break,
                Attempting::Running { drain, .. } => drain.supersede(|_| true),
            }
            let attempted = self.tasks.next().await.into_iter().find_map(|event| if let Event::Attempted(attempted) = event { Some(attempted) } else { None });
            attempted.into_iter().for_each(|attempted| self.attempting = Attempting::Idle(attempted));
        }
        let lease = self.revision.as_ref().and_then(|revision| revision.lease.as_ref());
        _ = OptionFuture::from(lease.map(|lease| lease.reached.docker.shutdown())).await;
        if let Attempting::Idle(attempted) = self.attempting { attempted.relays } else { Vec::new() }
    }

    fn fail(&mut self, failure: &DeploymentError) { self.report(Progress::Failed { failure: Failure::new(failure, None) }); }

    fn change(&mut self, address: &Address, phase: Phase) { self.report(Progress::Change { address: address.clone(), phase }); }

    // --- [REVISIONS]

    fn read(&mut self, revision: &Arc<Revision>) {
        let earlier = self.revision.replace(Arc::clone(revision));
        (self.failure, self.is_reading) = (None, false);
        let opened = revision.lease.clone().filter(|_| earlier.is_none_or(|earlier| earlier.lease.is_none()));
        opened.into_iter().for_each(|lease| self.hold(lease, revision));
        let read = revision.sources.iter().filter_map(|(artifact, source)| Some((artifact, source.as_ref().ok()?)));
        let written = read.flat_map(|(artifact, source)| source.files.iter().map(move |path| (artifact.address(), path.clone()))).collect::<BTreeSet<_>>();
        written.into_iter().for_each(|(address, path)| self.report(Progress::Written { address, path }));
        let mut former = core::mem::take(&mut self.builds);
        let builds = revision.sources.iter().map(|(artifact, source)| {
            let kept = former.remove(artifact).filter(|former| source.as_ref().is_ok_and(|source| former.source() == Some(source.digest())));
            let begun = kept.is_none().then(|| artifact.app.clone());
            let build = kept.unwrap_or_else(|| match source {
                Ok(source) => self.build(revision, artifact, source),
                Err(failure) => Build::Refused { source: None, failure: Arc::clone(failure) },
            });
            (begun, (artifact.clone(), build))
        });
        let (begun, builds): (Vec<_>, BTreeMap<_, _>) = builds.unzip();
        self.builds = builds;
        let left = former.into_keys().map(|artifact| artifact.app).filter(|app| self.builds.keys().any(|artifact| artifact.app == *app));
        let changed = begun.into_iter().flatten().chain(left).collect::<BTreeSet<_>>();
        changed.iter().for_each(|app| self.report_builds(app));
        if let Attempting::Idle(attempted) = &mut self.attempting
            && attempted.outcome.errors().any(|failure| failure.class().is_transient())
        {
            attempted.basis = None;
        }
    }

    fn hold(&mut self, lease: Lease, revision: &Revision) {
        let project = checkout(&revision.declared.definition().document().backend, &self.host.root);
        self.report(Progress::Dashboard { url: lease.session.receiver.dashboard(&project) });
        let (lost, telemetry) = (lease.lost(), lease.session.receiver.events(&project));
        self.tasks.start(async move |reports| drop(reports.send(Event::Lost(lost.await))));
        self.tasks.start(async move |reports| {
            let recorded = telemetry.for_each(|event| {
                drop(reports.send(Event::Recorded(event)));
                ready(())
            });
            recorded.await;
        });
        self.tasks.start(async move |reports| follow_containers(lease, project, &reports).await);
    }

    fn build(&self, revision: &Arc<Revision>, artifact: &Artifact, source: &Source) -> Build {
        let (stop, digest) = (CancellationToken::new(), source.digest().clone());
        let (stopped, run, host, revision, artifact) = (stop.clone(), self.tasks.run.renewed(), self.host, Arc::clone(revision), artifact.clone());
        self.tasks.start(async move |reports| {
            let building = Secrets::fresh(async {
                let (lease, source) = revision.lease.as_ref().zip(revision.source(&artifact)).ok_or(DeploymentError::Unresolved("the captured source of an app"))?;
                revision.declared.environment(&run, host).build(&run, lease, &artifact, source).await
            });
            let built = stopped.run_until_cancelled(Box::pin(building)).await;
            built.into_iter().for_each(|built| drop(reports.send(Event::Built { artifact: artifact.clone(), source: digest.clone(), built: built.map(Arc::new) })));
        });
        Build::Running { source: source.digest().clone(), _cancelled_on_drop: stop.drop_guard() }
    }

    fn report_builds(&mut self, app: &Id<{ Kind::App }>) {
        let builds = || self.builds.iter().filter(|(artifact, _)| artifact.app == *app).map(|(_, build)| build);
        let refused = builds().filter_map(|build| if let Build::Refused { failure, .. } = build { Some(DeploymentError::from(Arc::clone(failure))) } else { None });
        let phase = match DeploymentError::all(refused) {
            Err(failure) => Phase::Failed { failure: Failure::new(&failure, None) },
            Ok(()) if builds().any(|build| matches!(build, Build::Running { .. })) => Phase::Preparing,
            Ok(()) => Phase::Completed,
        };
        self.change(&Address::from(app).child(Segment::Artifacts), phase);
    }

    fn built(&mut self, artifact: Artifact, source: Digest, built: Result<Arc<Prepared>, DeploymentError>) {
        let is_awaited = |build: &Build| matches!(build, Build::Running { source: awaited, .. } if *awaited == source);
        if !self.builds.get(&artifact).is_some_and(is_awaited) {
            return;
        }
        let build = match built {
            Ok(prepared) => Build::Ready(prepared),
            Err(failure) => Build::Refused { source: (!failure.class().is_transient()).then_some(source), failure: Arc::new(failure) },
        };
        let app = artifact.app.clone();
        self.builds.insert(artifact, build);
        self.report_builds(&app);
    }

    // --- [ATTEMPTS]

    fn attempt(&mut self) {
        let Some(revision) = self.revision.clone() else { return };
        let prepared = self.builds.iter().filter_map(|(artifact, build)| if let Build::Ready(prepared) = build { Some((artifact.clone(), Arc::clone(prepared))) } else { None });
        let prepared = prepared.collect::<BTreeMap<_, _>>();
        let is_new = |basis: &Basis, artifact: &Artifact| !basis.artifacts.contains(artifact) || revision.source(artifact) != basis.revision.source(artifact);
        if let Attempting::Running { basis, drain } = &self.attempting {
            let is_redeclared = revision.redeclares(&basis.revision);
            let is_superseded = |artifact: &Artifact| is_redeclared || prepared.contains_key(artifact) && is_new(basis, artifact);
            if is_redeclared || basis.artifacts.iter().any(is_superseded) {
                drain.supersede(is_superseded);
            }
            return;
        }
        let is_due = |attempted: &Attempted| {
            let is_outdated = |basis: &Basis| {
                revision.redeclares(&basis.revision)
                    || prepared.keys().any(|artifact| is_new(basis, artifact))
                    || basis.unbuilt_tasks != Build::unbuilt_tasks(&self.builds, &revision, &attempted.released)
            };
            !self.returned.is_empty() || attempted.basis.as_ref().is_none_or(is_outdated)
        };
        let earlier = match &mut self.attempting {
            Attempting::Idle(attempted) if is_due(attempted) => core::mem::take(&mut **attempted),
            Attempting::Idle(_) | Attempting::Running { .. } => return,
        };
        let exited = self.session.components.iter().filter(|(_, component)| matches!(component.current, Current::Exited { .. })).map(|(address, _)| address.clone());
        let touched = exited.chain(core::mem::take(&mut self.returned)).collect::<BTreeSet<_>>();
        let (artifacts, unbuilt_tasks) = (prepared.keys().cloned().collect::<BTreeSet<_>>(), Build::unbuilt_tasks(&self.builds, &revision, &earlier.released));
        let drain = Drain::new(artifacts.iter().cloned());
        let basis = Basis { revision: Arc::clone(&revision), artifacts, unbuilt_tasks };
        self.attempting = Attempting::Running { basis: basis.clone(), drain: drain.clone() };
        let (run, host) = (self.tasks.run.renewed(), self.host);
        self.tasks.start(async move |reports| {
            let attempting = Secrets::fresh(async {
                let Attempted { mut history, relays, released, .. } = earlier;
                history.retain(|address| revision.declared.declares(address) && !touched.iter().any(|component| component.contains(address)));
                let run = run.within(revision.declared.definition().document().timeout);
                let environment = revision.declared.environment(&run, host);
                let inputs = revision.inputs(prepared, basis.unbuilt_tasks.clone());
                let tasks = inputs.tasks.clone();
                let attempt = Box::pin(environment.attempt(&run, revision.lease.clone(), inputs, &mut history, drain.clone())).await;
                let (outcome, completed, started) = match attempt {
                    Ok(Attempt { outcome, completed, relays, .. }) => (outcome, completed, relays),
                    Err(failure) => (Outcome { failures: vec![failure], ..Outcome::default() }, BTreeSet::new(), None),
                };
                let (relays, former) = match started {
                    Some(started) => (started, relays),
                    None => (relays, Vec::new()),
                };
                finish(former, Ok(())).await.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not end what delivered messages before the edit"));
                let released = released.into_iter().chain(tasks.into_iter().filter(|(task, _)| completed.contains(task))).collect();
                let basis = (!drain.whole.is_cancelled()).then_some(basis);
                drop(reports.send(Event::Attempted(Box::new(Attempted { basis, history, outcome, completed, released, relays }))));
            });
            attempting.await;
        });
    }

    fn attempted(&mut self, attempted: Box<Attempted>) {
        attempted.outcome.failures.iter().for_each(|failure| self.fail(failure));
        if let Some(Basis { revision, .. }) = attempted.basis.as_ref().filter(|_| attempted.outcome.failures.is_empty()) {
            let is_gone = |address: &Address, component: &progress::Component| {
                let is_removed = || graph::remover(address, |app| revision.declared.declares(app)).is_some_and(|step| attempted.completed.contains(&step));
                !revision.declared.declares(address) && (!matches!(component.current, Current::Serving(_)) || is_removed())
            };
            let gone = self.session.components.iter().filter(|(address, component)| is_gone(address, component)).map(|(address, _)| address.clone()).collect::<Vec<_>>();
            gone.iter().for_each(|address| self.leave(address));
            self.discard(revision);
        }
        self.attempting = Attempting::Idle(attempted);
    }

    fn leave(&mut self, address: &Address) {
        self.report(Progress::Current { address: address.clone(), current: Current::Absent });
        self.change(address, Phase::Completed);
    }

    fn blocked(&self) -> Option<(Address, BTreeMap<Producer, Wait>)> {
        let is_refused = |needed: &Address| {
            let artifact = self.revision.as_ref().and_then(|revision| revision.declared.artifact(needed));
            let is_withheld = self.session.components.get(needed).is_some_and(|component| matches!(&component.update, Some(Phase::Withheld { needs }) if !needs.is_empty()));
            is_withheld || artifact.is_some_and(|artifact| matches!(self.builds.get(&artifact), Some(Build::Refused { .. })))
        };
        self.session.components.iter().find_map(|(address, component)| match &component.update {
            Some(Phase::Waiting { needs, .. }) if needs.keys().any(|needed| matches!(needed, Producer::Declared(declared) if is_refused(declared))) => Some((address.clone(), needs.clone())),
            _ => None,
        })
    }

    fn discard(&self, revision: &Arc<Revision>) {
        let apps = &revision.declared.definition().document().apps;
        let mut declared = apps.iter().flat_map(|app| app.processes().map(|(_, process)| Artifact::new(app, process, true)));
        let is_whole = !apps.is_empty() && declared.all(|artifact| matches!(self.builds.get(&artifact), Some(Build::Ready(_))));
        let Some(revision) = is_whole.then(|| Arc::clone(revision)) else { return };
        let (run, host) = (self.tasks.run.clone(), self.host);
        self.tasks.start(async move |_| {
            let discarding = OptionFuture::from(revision.lease.as_ref().map(async |lease| revision.declared.environment(&run, host).discard(lease).await));
            let discarded = discarding.await.transpose();
            discarded.map_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the images of earlier edits, which stay until the next one"), drop);
        });
    }

    // --- [CONTAINERS]

    fn compare(&mut self, containers: Vec<ContainerSummary>) {
        let at = Timestamp::now();
        let running =
            containers.into_iter().filter(|container| container.state == Some(ContainerSummaryStateEnum::RUNNING)).filter_map(|container| Some((container.id?, container.labels.unwrap_or_default())));
        let running = running.collect::<BTreeMap<_, _>>();
        let ended = self.session.components.iter().filter_map(|(address, component)| match &component.current {
            Current::Serving(Serving { source, container: Some(id), .. }) if !running.contains_key(id) => Some((address.clone(), source.clone())),
            Current::Serving(_) | Current::Absent | Current::External(_) | Current::Exited { .. } | Current::Completed { .. } => None,
        });
        let ended = ended.collect::<BTreeMap<_, _>>();
        for (address, source) in ended {
            if self.revision.as_ref().is_none_or(|revision| revision.declared.declares(&address)) {
                self.report(Progress::Current { address: address.clone(), current: Current::Exited { source, status: None, cause: None, output: Vec::new(), at } });
                self.returned.insert(address);
            } else {
                self.leave(&address);
            }
        }
        running.into_iter().for_each(|(id, labels)| self.observe(ContainerEvent { at, name: String::new(), id, labels, action: Action::Started }));
    }

    fn observe(&mut self, event: ContainerEvent) {
        let Some(address) = Component::read(Some(&event.labels)).map(|component| Address::from(&component)) else { return };
        if let Some(Reacting { later, .. }) = self.reacting.get_mut(&address) {
            return later.push(event);
        }
        let Some(component) = self.session.components.get(&address).filter(|_| !self.substituted.contains(&address)) else { return };
        let Some((lease, revision)) = self.revision.as_ref().and_then(|revision| Some((revision.lease.clone()?, Arc::clone(revision)))) else { return };
        let ContainerEvent { at, id, action, .. } = event;
        let successor = self.successors.get(&address).cloned();
        let from = component.current.clone();
        let reaction = match Reaction::of(address.kind(), component, (&id, successor.as_deref()), action) {
            Reaction::Exited { .. } | Reaction::Attempt if !revision.declared.declares(&address) => Reaction::Gone,
            reaction => reaction,
        };
        match reaction {
            Reaction::None => (),
            Reaction::Gone => self.leave(&address),
            Reaction::Succeeded => drop(self.successors.insert(address, id)),
            Reaction::Withdrawn => drop(self.successors.remove(&address)),
            Reaction::Attempt => drop(self.returned.insert(address)),
            Reaction::Exited { source, exit: Exit { status, cause } } => {
                let exited = move |output| Current::Exited { source: source.clone(), status: Some(status), cause: cause.as_ref().map(ToString::to_string), output, at };
                match self.successors.remove(&address) {
                    Some(successor) => self.reach(&revision, lease, (address, successor), from, None, Some(exited(Vec::new()))),
                    None => {
                        let left = exited(Vec::new());
                        self.report(Progress::Current { address: address.clone(), current: left.clone() });
                        self.reacting.insert(address.clone(), Reacting { from: left, later: Vec::new() });
                        self.tasks.start(async move |reports| {
                            let limits = Limits { within: Duration::from(Ready::within()) / 16, bytes: 10 << 10, .. };
                            let printed = lease.reached.docker.tail_logs(&id, 10, limits).await.unwrap_or_default();
                            let output = printed.lines().map(str::to_owned).collect::<Vec<_>>();
                            let current = (!output.is_empty()).then(|| exited(output));
                            drop(reports.send(Event::Reacted { component: address, current }));
                        });
                    }
                }
            }
            Reaction::Started { source } => self.reach(&revision, lease, (address, id), from, source, None),
        }
    }

    fn reach(&mut self, revision: &Arc<Revision>, lease: Lease, (address, container): (Address, String), from: Current, source: Option<Digest>, otherwise: Option<Current>) {
        let (run, host, revision) = (self.tasks.run.clone(), self.host, Arc::clone(revision));
        self.reacting.insert(address.clone(), Reacting { from, later: Vec::new() });
        self.tasks.start(async move |reports| {
            let reached = revision.declared.environment(&run, host).reach(&lease.reached.docker, Some(&lease), &address, &container).await;
            let serving = reached.unwrap_or_else(|failure| {
                tracing::warn!(%address, error = %Report::new(failure), "the container runs, and its address does not lead there yet");
                None
            });
            let current = serving.map(|(serving, _)| Current::Serving(Serving { source, ..serving })).or(otherwise);
            drop(reports.send(Event::Reacted { component: address, current }));
        });
    }

    fn reacted(&mut self, address: Address, current: Option<Current>) {
        let Some(Reacting { from, later }) = self.reacting.remove(&address) else { return };
        let stands = self.session.components.get(&address).is_some_and(|component| component.current == from);
        if let Some(current) = current.filter(|_| stands) {
            let returns = matches!((&from, &current), (Current::Exited { .. }, Current::Serving(Serving { restarts: 0, .. })));
            self.report(Progress::Current { address: address.clone(), current });
            self.returned.extend(returns.then_some(address));
        }
        later.into_iter().for_each(|event| self.observe(event));
    }
}
