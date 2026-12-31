use core::fmt;
use core::future::ready;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum;
use futures::future::{LocalBoxFuture, OptionFuture};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use serde::Serialize;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::sleep;
use zirbana::app::process::Ready;
use zirbana_build::Watcher;
use zirbana_docker::containers::exec::Limits;

use self::environment::{Lease, Scope};
use self::revision::{Capture, Revision};
use self::state_machine::{Command, Event, State};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::application::workloads::drive_local;
use crate::errors::class::FailureClass;
use crate::host::progress::{Current, Progress, Serving, Session};
use crate::host::{Host, Run};
use crate::services::postgres::queues::relays::finish;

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
mod state_machine;
pub mod telemetry;
pub mod writers;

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
        Self { run, watched, host, reports, events, tasks: FuturesUnordered::new(), state: State::default() }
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
            self.start(async move |_| drive_local(&run, &revision.declared.definition().document().backend, host).await);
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
        let attempt = match core::mem::take(&mut self.state).end() {
            Ok(attempt) => attempt,
            Err(basis) => {
                basis.inputs.supersede(|_| true);
                loop {
                    let ended = self.next().await.into_iter().find_map(|event| if let Event::Attempted(attempt) = event { Some(attempt) } else { None });
                    if let Some(attempt) = ended {
                        break attempt;
                    }
                }
            }
        };
        _ = OptionFuture::from(lease.map(async |lease| lease.reached.docker.shutdown().await)).await;
        finish(attempt.relays, followed).await
    }

    // --- [COMMANDS]

    fn perform(&self, command: Command) {
        let (run, host) = (self.watched.clone(), self.host);
        match command {
            Command::Report(progress) => self.run.progressed(progress),
            Command::Follow(revision) => {
                let environment = revision.declared.environment(&run, host);
                let Some(lease) = environment.lease.clone() else { return };
                run.progressed(Progress::Dashboard { url: lease.session.receiver.dashboard(&environment.project) });
                let (lost, telemetry) = (lease.lost(), lease.session.receiver.events(&environment.project));
                self.start(async move |reports| drop(reports.send(Event::Lost(lost.await))));
                self.start(async move |reports| {
                    let recorded = telemetry.for_each(|event| {
                        drop(reports.send(Event::Recorded(event)));
                        ready(())
                    });
                    recorded.await;
                });
                self.start(async move |reports| follow_containers(lease, &reports).await);
            }
            Command::Build { revision, artifact, stopped } => self.start(async move |reports| {
                let run = run.renewed();
                let Some(source) = revision.files.source(&artifact) else { return };
                let environment = revision.declared.environment(&run, host);
                let building = Secrets::fresh(environment.build(&artifact, source));
                let built = stopped.run_until_cancelled(Box::pin(building)).await;
                let source = source.digest().clone();
                built.into_iter().for_each(|built| drop(reports.send(Event::Built { artifact: artifact.clone(), source: source.clone(), built: built.map(Arc::new) })));
            }),
            Command::Attempt { basis, earlier } => self.start(async move |reports| {
                let declared = &basis.revision.declared;
                let run = run.renewed().within(declared.definition().document().timeout);
                let environment = declared.environment(&run, host);
                let attempt = Secrets::fresh(environment.attempt(&basis.inputs, *earlier)).await;
                drop(reports.send(Event::Attempted(Box::new(attempt))));
            }),
            Command::ReadOutput { revision, component, container, exited } => self.start(async move |reports| {
                let limits = Limits { within: Duration::from(Ready::within()) / 16, bytes: 10 << 10, .. };
                let environment = revision.declared.environment(&run, host);
                let reading = async { Ok::<_, DeploymentError>(environment.reached()?.docker.tail_logs(&container, 10, limits).await?) };
                let printed = reading.await.unwrap_or_default();
                let output = printed.lines().map(str::to_owned).collect::<Vec<_>>();
                let current = match exited {
                    Current::Exited { source, status, cause, at, .. } if !output.is_empty() => Some(Current::Exited { source, status, cause, output, at }),
                    Current::Absent | Current::Serving(_) | Current::External(_) | Current::Exited { .. } | Current::Completed { .. } => None,
                };
                drop(reports.send(Event::Examined { component, current }));
            }),
            Command::Reach { revision, component, container, source, otherwise } => self.start(async move |reports| {
                let environment = revision.declared.environment(&run, host);
                let reaching = async { environment.reach(&environment.reached()?.docker, &component, &container).await };
                let reached = reaching.await.unwrap_or_else(|failure| {
                    tracing::warn!(%component, error = %Report::new(failure), "the container runs, and its address does not lead there yet");
                    None
                });
                let current = reached.map(|(serving, _)| Current::Serving(Serving { source, ..serving })).or(otherwise);
                drop(reports.send(Event::Examined { component, current }));
            }),
            Command::Discard(revision) => self.start(async move |_| {
                let environment = revision.declared.environment(&run, host);
                environment.discard().await.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the images of earlier edits, which stay until the next one"));
            }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn up(run: &Run, host: &Host, scope: Scope, reply: &mut dyn FnMut(&Update<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let watcher = Watcher::open(&host.root).map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source).during("watch the files of the checkout"))?;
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
                    reading = Some(Secrets::fresh(async move { Revision::read(&run, host, scope, capture, earlier).await }).boxed_local());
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

async fn follow_containers(lease: Lease, reports: &UnboundedSender<Event>) {
    const PAUSE: Duration = Duration::from_secs(1);
    let (mut since, mut substituted) = (Timestamp::now(), BTreeSet::new());
    loop {
        let mut events = pin!(lease.reached.docker.events(since));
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
        if let Ok(listed) = lease.reached.docker.summaries().await {
            since = now;
            let running = listed.into_iter().filter(|container| matches!(container.state, Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::PAUSED)));
            drop(reports.send(Event::Running(running.filter_map(|container| Some((container.id?, container.labels.unwrap_or_default()))).collect())));
        }
    }
}
