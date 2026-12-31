use core::fmt;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum;
use futures::future::{LocalBoxFuture, OptionFuture};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use serde::Serialize;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_build::Watcher;
use zirbana_docker::containers::events::{Action, ContainerEvent, Followed};
use zirbana_docker::containers::{self, Container};

use self::builds::Build;
use self::environment::{Lease, Scope};
use self::revision::{Capture, Revision};
use self::sessions::SessionAction;
use self::state_machine::{Command, ContainerChange, ContainerState, Event, State};
use crate::DeploymentError;
use crate::application::Attempts;
use crate::application::workloads::drive_local;
use crate::errors::class::FailureClass;
use crate::host::ownership::Component;
use crate::host::progress::{Progress, Session};
use crate::host::{Host, Run};
use crate::services::postgres::queues::relays::finish;

// --- [MODULES] -------------------------------------------------------------------------

mod addresses;
mod builds;
pub mod checkouts;
pub mod cleanup;
pub mod command;
pub(crate) mod configuration;
pub mod copies;
pub mod docker;
pub(crate) mod environment;
pub mod fixtures;
mod graph;
mod revision;
pub mod sessions;
mod settings;
mod start;
mod state_machine;
pub mod telemetry;
mod writers;

// --- [TYPES] ---------------------------------------------------------------------------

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

struct Driver<'up> {
    run: &'up Run,
    watched: Run,
    host: &'up Host,
    reports: UnboundedSender<Event>,
    events: UnboundedReceiver<Event>,
    tasks: FuturesUnordered<LocalBoxFuture<'up, ()>>,
    state: State,
}

impl<'up> Driver<'up> {
    fn new(run: &'up Run, host: &'up Host) -> Self {
        let (reports, events) = unbounded_channel();
        let mailbox = reports.clone();
        let watched = run.watched(move |event| drop(mailbox.send(Event::Progress(event.clone()))));
        Self { run, watched, host, reports, events, tasks: FuturesUnordered::new(), state: State::new(run.directory.clone()) }
    }

    fn start(&self, task: impl AsyncFnOnce(UnboundedSender<Event>) + 'up) {
        let reports = self.reports.clone();
        self.tasks.push(async move { task(reports).await }.boxed_local());
    }

    async fn next(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            tokio::select! {
                biased;
                _ = self.events.recv_many(&mut events, 256) => break events,
                Some(()) = self.tasks.next() => (),
            }
        }
    }

    async fn follow(&mut self, reply: &mut dyn FnMut(&Update<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let run = self.run;
        let starting = async || {
            while !self.state.session.settled {
                self.advance(reply).await?;
            }
            Ok::<_, DeploymentError>(())
        };
        run.bounded(starting).await?;
        self.state.refusal()?;
        if let Some(revision) = self.state.revision.clone() {
            let (run, host) = (self.watched.unlimited(), self.host);
            self.start(async move |_| drive_local(&run, &revision.declared.definition.document().backend, host, |_| true).await);
        }
        let serving = async || -> Result<(), DeploymentError> {
            loop {
                self.advance(reply).await?;
            }
        };
        run.serve(serving).await
    }

    async fn advance(&mut self, reply: &mut dyn FnMut(&Update<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let events = self.next().await;
        self.state.step(events, Timestamp::now())?.into_iter().for_each(|command| self.perform(command));
        self.state.update.take().map_or(Ok(()), |lines| reply(&Update { session: &self.state.session, lines: &lines }))
    }

    async fn close(mut self, followed: Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let lease = self.state.revision.as_ref().and_then(|revision| revision.declared.lease.clone());
        let (mut attempt, running) = core::mem::take(&mut self.state).end();
        if let Some(basis) = running {
            basis.inputs.supersede(|_, _| true);
            attempt = loop {
                if let Some(ended) = self.next().await.into_iter().find_map(Event::try_as_attempted) {
                    break ended;
                }
            };
        }
        _ = OptionFuture::from(lease.map(async |lease| lease.docker.shutdown().await)).await;
        finish(attempt.relays, followed).await
    }

    // --- [COMMANDS]

    fn perform(&self, command: Command) {
        let (run, host) = (self.watched.clone(), self.host);
        match command {
            Command::Report(progress) => self.run.progressed(progress),
            Command::Follow(lease) => {
                let (receiver, project) = (&lease.session.receiver, &lease.docker.project);
                run.progressed(Progress::Dashboard { url: receiver.dashboard(project) });
                let (lost, mut telemetry) = (lease.lost(), receiver.events(project));
                self.start(async move |reports| drop(reports.send(Event::Lost(lost.await))));
                self.start(async move |reports| {
                    while let Some(event) = telemetry.next().await {
                        drop(reports.send(Event::Recorded(event)));
                    }
                });
                self.start(async move |reports| follow_containers(lease, &reports).await);
            }
            Command::Build { revision, artifact, build } => self.start(async move |reports| {
                let run = run.renewed();
                let environment = revision.declared.environment(&run, host);
                let building = environment.build(&artifact, &build.source);
                if let Some(built) = build.superseded.run_until_cancelled(Box::pin(building)).await {
                    drop(reports.send(Event::Built(artifact, Build { outcome: Some(built), ..build.clone() })));
                }
            }),
            Command::Attempt { basis, earlier } => self.start(async move |reports| {
                let declared = &basis.revision.declared;
                let run = run.renewed().within(declared.definition.document().timeout);
                let environment = declared.environment(&run, host);
                let attempt = environment.attempt(&basis.inputs, *earlier).await;
                drop(reports.send(Event::Attempted(Box::new(attempt))));
            }),
            Command::Discard(revision) => self.start(async move |_| {
                let environment = revision.declared.environment(&run, host);
                environment.discard().await.unwrap_or_else(|failure| tracing::warn!(error = %failure, "could not remove the images of earlier edits, which stay until the next one"));
            }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn up(run: &Run, host: &Host, scope: Scope, reply: &mut dyn FnMut(&Update<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let watcher = Watcher::open(&host.root).map_err(|source| DeploymentError::reported(FailureClass::Unavailable, source).during("watch the files of the checkout"))?;
    let mut driver = Driver::new(run, host);
    let watched = driver.watched.clone();
    driver.start(async move |reports| follow_edits(&watched, host, &scope, watcher, &reports).await);
    driver.start(|_| cleanup::collect_if_due(&host.home));
    let followed = Box::pin(driver.follow(reply)).await;
    Box::pin(driver.close(followed)).await
}

async fn follow_edits(run: &Run, host: &Host, scope: &Scope, mut watcher: Watcher, reports: &UnboundedSender<Event>) {
    let (mut captured, mut revision) = (None::<Capture>, None::<Arc<Revision>>);
    let mut reading = None::<LocalBoxFuture<'_, Result<Arc<Revision>, DeploymentError>>>;
    loop {
        tokio::select! {
            () = watcher.edited() => match Capture::read(host, revision.as_deref(), captured.as_ref()).await {
                Ok(capture) if captured.as_ref() == Some(&capture) => (),
                Ok(capture) => {
                    drop(reports.send(Event::Captured(builds::name(&capture.tree))));
                    watcher.watch(&capture.tree, capture.named.keys().cloned());
                    let (run, earlier) = (run.renewed(), revision.clone());
                    captured = Some(capture.clone());
                    reading = Some(async move { Revision::read(&run, host, scope, capture, earlier).await }.boxed_local());
                }
                Err(failure) => {
                    (captured, reading) = (None, None);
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

async fn follow_containers(lease: Arc<Lease>, reports: &UnboundedSender<Event>) -> ! {
    const PAUSE: Duration = Duration::from_secs(1);
    let docker = &lease.docker;
    let mut changes = pin!(docker.follow(vec![docker.project.clone()], PAUSE));
    let (mut running, mut substituted) = (BTreeMap::<String, Container>::new(), BTreeSet::new());
    loop {
        let change = timeout(PAUSE, changes.next()).await.ok().flatten();
        match lease.perform(SessionAction::Hold(BTreeSet::new())).await.map(|held| held.substituted) {
            Ok(programs) if programs == substituted => (),
            Ok(programs) => {
                drop(reports.send(Event::Substituted(programs.clone())));
                substituted = programs;
            }
            Err(failure) => tracing::warn!(error = %failure, "cannot see which programs of this computer stand in for a process"),
        }
        let touched = match change {
            Some(Ok(Followed::Changed(ContainerEvent { at, id, labels, action, .. }))) => match action {
                Action::Started | Action::Removed => vec![(id, labels, None)],
                Action::Exited { exit, .. } => vec![(id, labels, Some((exit, at)))],
                Action::Created | Action::OutOfMemory | Action::Healthy | Action::Unhealthy | Action::Paused | Action::Resumed | Action::Updated | Action::Signalled => Vec::new(),
            },
            Some(Ok(Followed::Listed(listed))) => {
                let active = listed.into_iter().filter(|held| matches!(held.state, Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::PAUSED)));
                let active = active.filter_map(|held| Some((held.id?, held.labels.unwrap_or_default())));
                let known = running.iter().map(|(id, held)| (id.clone(), held.labels().cloned().unwrap_or_default()));
                known.chain(active).collect::<BTreeMap<_, _>>().into_iter().map(|(id, labels)| (id, labels, None)).collect()
            }
            Some(Err(failure)) => {
                tracing::debug!(error = %Report::new(failure), "the events of the containers end, so the containers are listed and followed from now");
                Vec::new()
            }
            None => Vec::new(),
        };
        for (id, labels, exited) in touched {
            let Some(component) = Component::read(Some(&labels)) else { continue };
            let held = match &exited {
                Some(_) => None,
                None => match docker.container(&id).await {
                    Ok(held) => held,
                    Err(_) => continue,
                },
            };
            let exited = exited.or_else(|| held.as_ref().and_then(|held| Some((held.exit()?.clone(), held.finished?))));
            match held.filter(|held| matches!(held.state, containers::State::Running | containers::State::Paused)) {
                Some(held) => drop(running.insert(id.clone(), held)),
                None => drop(running.remove(&id)),
            }
            let address = Address::from(&component);
            if substituted.contains(&address) {
                continue;
            }
            let state = match (lease.follow(&address, running.values().filter(|held| Component::read(held.labels()).as_ref() == Some(&component))).await, exited) {
                (Some(serving), _) => ContainerState::Running(serving),
                (None, Some((exit, at))) => {
                    let printed = Attempts::output(&docker.docker, &id, 20).await.ok().flatten().unwrap_or_default();
                    ContainerState::Exited { exit, output: printed.lines().map(str::to_owned).collect(), at }
                }
                (None, None) => ContainerState::Removed,
            };
            drop(reports.send(Event::Container(ContainerChange { component: address, container: id, state })));
        }
    }
}
