use core::mem;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;
use tokio_util::sync::CancellationToken;
use zirbana::reference::{Address, Id, Kind, Producer, Segment};
use zirbana_docker::containers::Exit;

use super::builds::{Artifact, Build};
use super::environment::{Attempt, Inputs, Lease};
use super::graph::remover;
use super::revision::Revision;
use crate::host::progress::{Current, Phase, Progress, Serving, Session};
use crate::{DeploymentError, Failure};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EVENTS]

#[derive(strum::EnumTryAs)]
pub(super) enum Event {
    Captured(String),
    Read(Result<Arc<Revision>, DeploymentError>),
    Built(Artifact, Build),
    Attempted(Box<Attempt>),
    Container(ContainerChange),
    Substituted(BTreeSet<Address>),
    Progress(Progress),
    Recorded(Progress),
    Lost(DeploymentError),
}

pub(super) enum Command {
    Report(Progress),
    Follow(Arc<Lease>),
    Build { revision: Arc<Revision>, artifact: Artifact, build: Build },
    Attempt { basis: Arc<Basis>, earlier: Box<Attempt> },
    Discard(Arc<Revision>),
}

pub(super) struct ContainerChange {
    pub(super) component: Address,
    pub(super) container: String,
    pub(super) state: ContainerState,
}

pub(super) enum ContainerState {
    Running(Serving),
    Exited { exit: Exit, output: Vec<String>, at: Timestamp },
    Removed,
}

// --- [STATE]

pub(super) struct Basis {
    pub(super) revision: Arc<Revision>,
    pub(super) inputs: Inputs,
}

#[derive(Default)]
pub(super) struct State {
    directory: Option<PathBuf>,
    pub(super) session: Session,
    pub(super) update: Option<Vec<String>>,
    pub(super) revision: Option<Arc<Revision>>,
    reading: Option<Result<(), DeploymentError>>,
    builds: BTreeMap<Artifact, Build>,
    attempt: Box<Attempt>,
    basis: Option<Arc<Basis>>,
    running: Option<Arc<Basis>>,
    substituted: BTreeSet<Address>,
    due: BTreeSet<Address>,
    now: Timestamp,
    commands: Vec<Command>,
}

impl State {
    pub(super) fn new(directory: Option<PathBuf>) -> Self { Self { directory, ..Self::default() } }

    pub(super) fn step(&mut self, events: Vec<Event>, now: Timestamp) -> Result<Vec<Command>, DeploymentError> {
        self.now = now;
        events.into_iter().try_for_each(|event| self.receive(event))?;
        self.attempt();
        let is_idle = self.reading.is_some() && self.running.is_none() && self.builds.values().all(|build| build.outcome.is_some());
        if is_idle && !self.session.settled {
            self.report(Progress::Settled);
        }
        Ok(mem::take(&mut self.commands))
    }

    fn receive(&mut self, event: Event) -> Result<(), DeploymentError> {
        match event {
            Event::Progress(Progress::Change { address, phase: Phase::Withheld { needs } }) if needs.keys().any(|needed| self.awaits_build(needed)) =>
                self.fold(&Progress::Change { address, phase: Phase::Waiting { needs, reason: None, retry_in: None } }),
            Event::Progress(progress) => self.fold(&progress),
            Event::Recorded(progress) => {
                let is_ours = |address: &Address| address.kind() != Kind::Container || self.revision.as_ref().is_some_and(|revision| revision.declared.declares(address));
                if matches!(&progress, Progress::Output { address, .. } | Progress::Exception { address, .. } if is_ours(address)) {
                    self.report(progress);
                }
            }
            Event::Captured(revision) => {
                self.reading = None;
                self.report(Progress::Revision { revision: Some(revision) });
            }
            Event::Read(Ok(revision)) => self.read(&revision),
            Event::Read(Err(failure)) => {
                self.fail(&failure);
                self.reading = Some(Err(failure));
            }
            Event::Built(artifact, build) => self.built(&artifact, build),
            Event::Attempted(attempt) => self.attempted(attempt),
            Event::Container(change) => self.observe(change),
            Event::Substituted(programs) => {
                self.due.extend(&self.substituted - &programs);
                self.substituted = programs;
            }
            Event::Lost(failure) => return Err(failure),
        }
        Ok(())
    }

    // --- [REPORTS]

    fn fold(&mut self, event: &Progress) {
        let line = self.session.apply(event, self.now);
        if !event.is_live() {
            self.update.get_or_insert_default().extend(line);
        }
    }

    fn report(&mut self, event: Progress) {
        self.fold(&event);
        self.commands.push(Command::Report(event));
    }

    fn failure(&self, error: &DeploymentError) -> Failure { Failure::new(error, None).in_directory(self.directory.as_deref()) }

    fn fail(&mut self, error: &DeploymentError) { self.report(Progress::Failed { failure: self.failure(error) }); }

    fn change(&mut self, address: &Address, phase: Phase) { self.report(Progress::Change { address: address.clone(), phase }); }

    fn replace(&mut self, address: &Address, current: Current) { self.report(Progress::Current { address: address.clone(), current }); }

    fn leave(&mut self, address: &Address) {
        self.replace(address, Current::Absent);
        self.change(address, Phase::Completed);
    }

    pub(super) fn refusal(&mut self) -> Result<(), DeploymentError> {
        if self.session.components.iter().any(|(address, component)| matches!(component.current, Current::Serving(_)) && (self.builds.is_empty() || address.kind() == Kind::Process)) {
            return Ok(());
        }
        let unread = self.reading.clone().and_then(Result::err);
        let attempted = mem::take(&mut self.attempt.outcome).into_errors();
        DeploymentError::all(unread.into_iter().chain(attempted).chain(self.builds.values().filter_map(Build::refusal).cloned()))
    }

    // --- [REVISIONS]

    fn read(&mut self, revision: &Arc<Revision>) {
        self.reading = Some(Ok(()));
        let followed = self.revision.replace(Arc::clone(revision)).and_then(|earlier| earlier.declared.lease.clone());
        self.commands.extend(revision.declared.lease.clone().filter(|_| followed.is_none()).map(Command::Follow));
        let sources = &revision.files.sources;
        let written = sources.iter().flat_map(|(artifact, source)| source.written.iter().map(move |path| (artifact.address(), path.clone()))).collect::<BTreeSet<_>>();
        written.into_iter().for_each(|(address, path)| self.report(Progress::Written { address, path }));
        let former = self.builds.extract_if(.., |artifact, build| !sources.get(artifact).is_some_and(|source| build.holds_for(source))).collect::<Vec<_>>();
        former.iter().for_each(|(_, build)| build.superseded.cancel());
        let due = sources.iter().filter(|(artifact, _)| !self.builds.contains_key(*artifact)).map(|(artifact, source)| (artifact.clone(), Build::new(source))).collect::<Vec<_>>();
        let changed = former.iter().chain(&due).map(|(artifact, _)| &artifact.app).filter(|app| sources.keys().any(|artifact| artifact.app == **app)).collect::<BTreeSet<_>>();
        let begun = due.iter().filter(|(_, build)| build.outcome.is_none());
        self.commands.extend(begun.map(|(artifact, build)| Command::Build { revision: Arc::clone(revision), artifact: artifact.clone(), build: build.clone() }));
        self.builds.extend(due.iter().cloned());
        changed.into_iter().for_each(|app| self.report_builds(app));
        self.basis.take_if(|_| self.attempt.outcome.errors().any(|failure| failure.class().is_transient()));
    }

    // --- [BUILDS]

    fn report_builds(&mut self, app: &Id<{ Kind::App }>) {
        let builds = || self.builds.iter().filter(|(artifact, _)| artifact.app == *app).map(|(_, build)| build);
        let phase = match DeploymentError::all(builds().filter_map(Build::refusal).cloned()) {
            Err(error) => Phase::Failed { failure: self.failure(&error) },
            Ok(()) if builds().any(|build| build.outcome.is_none()) => Phase::Preparing,
            Ok(()) => Phase::Completed,
        };
        self.change(&Address::from(app).child(Segment::Artifacts), phase);
    }

    fn built(&mut self, artifact: &Artifact, build: Build) {
        let Some(current) = self.builds.get_mut(artifact).filter(|current| Arc::ptr_eq(&current.source, &build.source)) else { return };
        *current = build;
        self.report_builds(&artifact.app);
    }

    // --- [ATTEMPTS]

    fn awaits_build(&self, needed: &Producer) -> bool {
        let Producer::Declared(needed) = needed else { return false };
        let is_waiting = |phase: &Phase| matches!(phase, Phase::Waiting { needs, .. } if !needs.is_empty());
        let update = self.session.components.get(needed).and_then(|component| component.update.as_ref());
        let artifact = self.revision.as_ref().and_then(|revision| revision.declared.artifact(needed));
        update.is_some_and(|update| is_waiting(&update.phase)) || artifact.and_then(|artifact| self.builds.get(&artifact)).is_some_and(|build| build.outcome.is_none())
    }

    fn attempt(&mut self) {
        let Some(revision) = self.revision.clone() else { return };
        let builds = self.builds.iter().filter_map(|(artifact, build)| {
            let source = Arc::clone(revision.files.sources.get(artifact)?);
            Some((artifact.clone(), Build { source, superseded: CancellationToken::new(), ..build.clone() }))
        });
        let builds = builds.collect::<BTreeMap<_, _>>();
        if let Some(Basis { revision: earlier, inputs }) = self.running.as_deref() {
            let is_redeclared = revision.redeclares(earlier);
            let is_superseded = |artifact: &Artifact, former: &Build| is_redeclared || former.outcome.is_some() && builds.get(artifact).is_some_and(|build| build.image().is_some() && build != former);
            if is_redeclared || inputs.builds.iter().any(|(artifact, former)| is_superseded(artifact, former)) {
                inputs.supersede(is_superseded);
            }
            return;
        }
        let mut ended = builds.iter().filter(|(_, build)| build.outcome.is_some());
        let is_current = |Basis { revision: earlier, inputs }: &Basis| !revision.redeclares(earlier) && ended.all(|(artifact, build)| inputs.builds.get(artifact) == Some(build));
        if self.due.is_empty() && self.basis.as_deref().is_some_and(is_current) {
            return;
        }
        let inputs = Inputs { files: Arc::clone(&revision.files), builds, superseded: CancellationToken::new() };
        let basis = Arc::new(Basis { revision: Arc::clone(&revision), inputs });
        self.running = Some(Arc::clone(&basis));
        let mut earlier = mem::take(&mut self.attempt);
        let exited = self.session.components.iter().filter(|(_, component)| matches!(component.current, Current::Exited { .. })).map(|(address, _)| address.clone());
        let again = exited.chain(mem::take(&mut self.due)).collect::<BTreeSet<_>>();
        earlier.history.retain(|address| revision.declared.declares(address) && !again.iter().any(|component| component.contains(address)));
        self.commands.push(Command::Attempt { basis, earlier });
    }

    pub(super) fn end(self) -> (Box<Attempt>, Option<Arc<Basis>>) {
        self.builds.values().for_each(|build| build.superseded.cancel());
        (self.attempt, self.running)
    }

    fn attempted(&mut self, attempt: Box<Attempt>) {
        attempt.outcome.failures.iter().for_each(|failure| self.fail(failure));
        self.basis = self.running.take().filter(|basis| !basis.inputs.superseded.is_cancelled());
        if let Some(Basis { revision, .. }) = self.basis.clone().filter(|_| attempt.outcome.failures.is_empty()).as_deref() {
            let declares = |address: &Address| revision.declared.declares(address);
            let is_removed = |address: &Address| remover(address, declares).is_some_and(|step| attempt.history.completed(&step).is_some());
            let undeclared = self.session.components.iter().filter(|(address, _)| !declares(address));
            let gone = undeclared.filter(|(address, component)| !matches!(component.current, Current::Serving(_)) || is_removed(address)).map(|(address, _)| address.clone()).collect::<Vec<_>>();
            gone.iter().for_each(|address| self.leave(address));
            let is_whole = revision.declared.is_whole() && !self.builds.is_empty() && self.builds.values().all(|build| build.image().is_some());
            self.commands.extend(is_whole.then(|| Command::Discard(Arc::clone(revision))));
        }
        self.attempt = attempt;
    }

    // --- [CONTAINERS]

    fn observe(&mut self, ContainerChange { component: address, container, state }: ContainerChange) {
        let Some(component) = self.session.components.get(&address).filter(|component| !component.update.as_ref().is_some_and(|update| update.phase.is_working())) else { return };
        let is_unchanged = |serving: &Serving| {
            serving.container.as_ref() != Some(&container) || matches!(&state, ContainerState::Running(next) if (&next.container, next.restarts) == (&serving.container, serving.restarts))
        };
        let (source, was_down) = match (&component.current, &state) {
            (Current::Serving(serving), _) if !is_unchanged(serving) => (serving.source.clone(), false),
            (Current::Exited { source, .. }, ContainerState::Running(_) | ContainerState::Removed) => (source.clone(), true),
            (Current::Absent | Current::Serving(_) | Current::External(_) | Current::Exited { .. } | Current::Completed { .. }, _) => return,
        };
        match state {
            _ if !self.revision.as_ref().is_some_and(|revision| revision.declared.declares(&address)) => self.leave(&address),
            ContainerState::Running(serving) if matches!(address.kind(), Kind::Process | Kind::Container) => {
                self.due.extend((was_down && serving.restarts == 0).then(|| address.clone()));
                self.replace(&address, Current::Serving(Serving { source, ..serving }));
            }
            ContainerState::Exited { exit: Exit { status, cause }, output, at } => {
                self.replace(&address, Current::Exited { source, status: Some(status), cause: cause.map(|cause| cause.to_string()), output, at });
            }
            ContainerState::Running(_) | ContainerState::Removed => _ = self.due.insert(address),
        }
    }
}
