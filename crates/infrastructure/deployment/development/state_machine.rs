use core::mem;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use jiff::Timestamp;
use oci_spec::image::Digest;
use tokio_util::sync::{CancellationToken, DropGuard};
use zirbana::reference::{Address, Id, Kind, Producer, Segment};
use zirbana_docker::containers::Exit;
use zirbana_docker::containers::events::{Action, ContainerEvent};
use zirbana_provisioning::graph::Wait;

use super::builds::{Artifact, Image, Prepared, Source};
use super::environment::{Attempt, Inputs};
use super::graph::remover;
use super::revision::Revision;
use crate::DeploymentError;
use crate::host::ownership::Component;
use crate::host::progress::{Current, Phase, Progress, Serving, Session};
use crate::releases::Outcome;
use crate::state::work::Work;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EVENTS]

pub(super) enum Event {
    Captured(String),
    Read(Result<Arc<Revision>, DeploymentError>),
    Built { artifact: Artifact, source: Digest, built: Result<Arc<Prepared>, DeploymentError> },
    Attempted(Box<Attempt>),
    Container(ContainerEvent),
    Running(BTreeMap<String, HashMap<String, String>>),
    Examined { component: Address, current: Option<Current> },
    Substituted(BTreeSet<Address>),
    Progress(Progress),
    Recorded(Progress),
    Lost(DeploymentError),
}

pub(super) enum Command {
    Report(Progress),
    Follow(Arc<Revision>),
    Build { revision: Arc<Revision>, artifact: Artifact, stopped: CancellationToken },
    Attempt { basis: Arc<Basis>, earlier: Box<Attempt> },
    ReadOutput { revision: Arc<Revision>, component: Address, container: String, exited: Current },
    Reach { revision: Arc<Revision>, component: Address, container: String, source: Option<Digest>, otherwise: Option<Current> },
    Discard(Arc<Revision>),
}

// --- [STAGES]

#[derive(Default)]
enum Reading {
    #[default]
    Underway,
    Complete,
    Refused(DeploymentError),
}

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

    const fn is_running(&self) -> bool { matches!(self, Self::Running { .. }) }

    const fn prepared(&self) -> Option<&Arc<Prepared>> { if let Self::Ready(prepared) = self { Some(prepared) } else { None } }

    fn refusal(&self) -> Option<DeploymentError> { if let Self::Refused { failure, .. } = self { Some(Arc::clone(failure).into()) } else { None } }
}

pub(super) struct Basis {
    pub(super) revision: Arc<Revision>,
    pub(super) inputs: Inputs,
}

impl Basis {
    fn is_outdated(&self, revision: &Revision, artifact: &Artifact) -> bool { !self.inputs.images.contains_key(artifact) || revision.files.source(artifact) != self.revision.files.source(artifact) }
}

enum Attempting {
    Idle { attempt: Box<Attempt>, basis: Option<Arc<Basis>> },
    Running(Arc<Basis>),
}

impl Default for Attempting {
    fn default() -> Self { Self::Idle { attempt: Box::default(), basis: None } }
}

enum Tracking {
    Succeeded(String),
    Examined { from: Box<Current>, later: Vec<ContainerEvent> },
}

// --- [STATE]

#[derive(Default)]
pub(super) struct State {
    pub(super) session: Session,
    pub(super) update: Option<Vec<String>>,
    pub(super) revision: Option<Arc<Revision>>,
    reading: Reading,
    builds: BTreeMap<Artifact, Build>,
    attempting: Attempting,
    tracked: BTreeMap<Address, Tracking>,
    substituted: BTreeSet<Address>,
    due: BTreeSet<Address>,
    now: Timestamp,
    commands: Vec<Command>,
}

impl State {
    pub(super) fn step(&mut self, events: Vec<Event>, now: Timestamp) -> Result<Vec<Command>, DeploymentError> {
        self.now = now;
        events.into_iter().try_for_each(|event| self.receive(event))?;
        self.attempt();
        self.withhold();
        let is_idle = !matches!(self.reading, Reading::Underway) && !self.builds.values().any(Build::is_running) && matches!(self.attempting, Attempting::Idle { .. });
        if is_idle && !self.session.settled {
            self.report(Progress::Settled);
        }
        Ok(mem::take(&mut self.commands))
    }

    fn receive(&mut self, event: Event) -> Result<(), DeploymentError> {
        match event {
            Event::Progress(progress) => self.fold(&progress),
            Event::Recorded(progress) => {
                let is_ours = |address: &Address| address.kind() != Kind::Container || self.revision.as_ref().is_some_and(|revision| revision.declared.declares(address));
                if matches!(&progress, Progress::Output { address, .. } | Progress::Exception { address, .. } if is_ours(address)) {
                    self.report(progress);
                }
            }
            Event::Captured(revision) => {
                self.reading = Reading::Underway;
                self.report(Progress::Revision { revision: Some(revision) });
            }
            Event::Read(Ok(revision)) => self.read(&revision),
            Event::Read(Err(failure)) => {
                self.fail(&failure);
                self.reading = Reading::Refused(failure);
            }
            Event::Built { artifact, source, built } => self.built(&artifact, source, built),
            Event::Attempted(attempt) => self.attempted(attempt),
            Event::Container(event) => self.observe(event),
            Event::Running(containers) => self.compare(containers),
            Event::Examined { component, current } => self.examined(component, current),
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

    fn fail(&mut self, failure: &DeploymentError) { self.report(Progress::Failed { failure: failure.into() }); }

    fn change(&mut self, address: &Address, phase: Phase) { self.report(Progress::Change { address: address.clone(), phase }); }

    fn replace(&mut self, address: &Address, current: Current) { self.report(Progress::Current { address: address.clone(), current }); }

    fn leave(&mut self, address: &Address) {
        self.replace(address, Current::Absent);
        self.change(address, Phase::Completed);
    }

    pub(super) fn refusal(&mut self) -> Result<(), DeploymentError> {
        let has_apps = self.revision.as_ref().is_some_and(|revision| !revision.files.sources.is_empty());
        if self.session.components.iter().any(|(address, component)| matches!(component.current, Current::Serving(_)) && (!has_apps || address.kind() == Kind::Process)) {
            return Ok(());
        }
        let unread = if let Reading::Refused(failure) = mem::replace(&mut self.reading, Reading::Complete) { Some(failure) } else { None };
        let attempted = if let Attempting::Idle { attempt, .. } = &mut self.attempting { mem::take(&mut attempt.outcome) } else { Outcome::default() };
        DeploymentError::all(unread.into_iter().chain(attempted.into_errors()).chain(self.builds.values().filter_map(Build::refusal)))
    }

    // --- [REVISIONS]

    fn read(&mut self, revision: &Arc<Revision>) {
        self.reading = Reading::Complete;
        let earlier = self.revision.replace(Arc::clone(revision));
        if revision.declared.lease.is_some() && earlier.is_none_or(|earlier| earlier.declared.lease.is_none()) {
            self.commands.push(Command::Follow(Arc::clone(revision)));
        }
        let read = revision.files.sources.iter().filter_map(|(artifact, source)| Some((artifact, source.as_ref().ok()?)));
        let written = read.flat_map(|(artifact, source)| source.written.iter().map(move |path| (artifact.address(), path.clone()))).collect::<BTreeSet<_>>();
        written.into_iter().for_each(|(address, path)| self.report(Progress::Written { address, path }));
        let mut former = mem::take(&mut self.builds);
        let mut changed = BTreeSet::new();
        for (artifact, source) in &revision.files.sources {
            let standing = former.remove(artifact).filter(|former| source.as_ref().is_ok_and(|source| former.source() == Some(source.digest())));
            changed.extend(standing.is_none().then(|| artifact.app.clone()));
            let build = standing.unwrap_or_else(|| match source {
                Ok(source) => self.build(revision, artifact, source),
                Err(failure) => Build::Refused { source: None, failure: Arc::clone(failure) },
            });
            self.builds.insert(artifact.clone(), build);
        }
        changed.extend(former.into_keys().map(|artifact| artifact.app).filter(|app| self.builds.keys().any(|artifact| artifact.app == *app)));
        changed.iter().for_each(|app| self.report_builds(app));
        if let Attempting::Idle { attempt, basis } = &mut self.attempting
            && attempt.outcome.errors().any(|failure| failure.class().is_transient())
        {
            *basis = None;
        }
    }

    // --- [BUILDS]

    fn build(&mut self, revision: &Arc<Revision>, artifact: &Artifact, source: &Source) -> Build {
        let stopped = CancellationToken::new();
        self.commands.push(Command::Build { revision: Arc::clone(revision), artifact: artifact.clone(), stopped: stopped.clone() });
        Build::Running { source: source.digest().clone(), _cancelled_on_drop: stopped.drop_guard() }
    }

    fn report_builds(&mut self, app: &Id<{ Kind::App }>) {
        let builds = || self.builds.iter().filter(|(artifact, _)| artifact.app == *app).map(|(_, build)| build);
        let phase = match DeploymentError::all(builds().filter_map(Build::refusal)) {
            Err(failure) => Phase::Failed { failure: failure.into() },
            Ok(()) if builds().any(Build::is_running) => Phase::Preparing,
            Ok(()) => Phase::Completed,
        };
        self.change(&Address::from(app).child(Segment::Artifacts), phase);
    }

    fn built(&mut self, artifact: &Artifact, source: Digest, built: Result<Arc<Prepared>, DeploymentError>) {
        let Some(build) = self.builds.get_mut(artifact).filter(|build| build.is_running() && build.source() == Some(&source)) else { return };
        *build = match built {
            Ok(prepared) => Build::Ready(prepared),
            Err(failure) => Build::Refused { source: (!failure.class().is_transient()).then_some(source), failure: Arc::new(failure) },
        };
        self.report_builds(&artifact.app);
    }

    // --- [ATTEMPTS]

    fn unbuilt_tasks(&self, revision: &Revision, attempt: &Attempt) -> BTreeSet<Address> {
        let released = |task: &Address| if let Some(Work::Process(process)) = attempt.history.completed(task) { process.inputs.as_ref() } else { None };
        let building = self.builds.iter().filter(|(_, build)| build.is_running()).filter_map(|(artifact, _)| revision.files.source(artifact));
        building.flat_map(|source| &source.tasks).filter(|&(task, inputs)| released(task) != Some(inputs)).map(|(task, _)| task.clone()).collect()
    }

    fn attempt(&mut self) {
        let Some(revision) = self.revision.clone() else { return };
        let prepared = self.builds.iter().filter_map(|(artifact, build)| Some((artifact, build.prepared()?))).collect::<BTreeMap<_, _>>();
        let unbuilt_tasks = match &self.attempting {
            Attempting::Running(basis) => {
                let is_redeclared = revision.redeclares(&basis.revision);
                let is_superseded = |artifact: &Artifact| is_redeclared || prepared.contains_key(artifact) && basis.is_outdated(&revision, artifact);
                if is_redeclared || basis.inputs.images.keys().any(is_superseded) {
                    basis.inputs.supersede(is_superseded);
                }
                return;
            }
            Attempting::Idle { attempt, basis } => {
                let unbuilt_tasks = self.unbuilt_tasks(&revision, attempt);
                let is_current = |basis: &Arc<Basis>| {
                    !revision.redeclares(&basis.revision) && !prepared.keys().any(|artifact| basis.is_outdated(&revision, artifact)) && basis.inputs.unbuilt_tasks == unbuilt_tasks
                };
                if self.due.is_empty() && basis.as_ref().is_some_and(is_current) {
                    return;
                }
                unbuilt_tasks
            }
        };
        let images = prepared.into_iter().map(|(artifact, prepared)| (artifact.clone(), Image::new(Arc::clone(prepared)))).collect();
        let inputs = Inputs { files: Arc::clone(&revision.files), images, unbuilt_tasks, superseded: CancellationToken::new() };
        let basis = Arc::new(Basis { revision: Arc::clone(&revision), inputs });
        let Attempting::Idle { attempt: mut earlier, .. } = mem::replace(&mut self.attempting, Attempting::Running(Arc::clone(&basis))) else { return };
        let exited = self.session.components.iter().filter(|(_, component)| matches!(component.current, Current::Exited { .. })).map(|(address, _)| address.clone());
        let again = exited.chain(mem::take(&mut self.due)).collect::<BTreeSet<_>>();
        earlier.history.retain(|address| revision.declared.declares(address) && !again.iter().any(|component| component.contains(address)));
        self.commands.push(Command::Attempt { basis, earlier });
    }

    pub(super) fn end(self) -> Result<Box<Attempt>, Arc<Basis>> {
        match self.attempting {
            Attempting::Idle { attempt, .. } => Ok(attempt),
            Attempting::Running(basis) => Err(basis),
        }
    }

    fn attempted(&mut self, attempt: Box<Attempt>) {
        attempt.outcome.failures.iter().for_each(|failure| self.fail(failure));
        let basis = if let Attempting::Running(basis) = &self.attempting { Some(Arc::clone(basis)).filter(|basis| !basis.inputs.superseded.is_cancelled()) } else { None };
        if let Some(Basis { revision, .. }) = basis.as_deref().filter(|_| attempt.outcome.failures.is_empty()) {
            let declares = |address: &Address| revision.declared.declares(address);
            let is_removed = |address: &Address| remover(address, declares).is_some_and(|step| attempt.history.completed(&step).is_some());
            let undeclared = self.session.components.iter().filter(|(address, _)| !declares(address));
            let gone = undeclared.filter(|(address, component)| !matches!(component.current, Current::Serving(_)) || is_removed(address)).map(|(address, _)| address.clone()).collect::<Vec<_>>();
            gone.iter().for_each(|address| self.leave(address));
            let mut artifacts = revision.declared.artifacts().peekable();
            let is_whole = artifacts.peek().is_some() && artifacts.all(|artifact| self.builds.get(&artifact).is_some_and(|build| build.prepared().is_some()));
            self.commands.extend(is_whole.then(|| Command::Discard(Arc::clone(revision))));
        }
        self.attempting = Attempting::Idle { attempt, basis };
    }

    fn withhold(&mut self) {
        while matches!(self.attempting, Attempting::Idle { .. })
            && let Some((address, needs)) = self.blocked()
        {
            self.change(&address, Phase::Withheld { needs });
        }
    }

    fn blocked(&self) -> Option<(Address, BTreeMap<Producer, Wait>)> {
        let is_refused = |needed: &Address| {
            let artifact = self.revision.as_ref().and_then(|revision| revision.declared.artifact(needed));
            let is_withheld = self.session.components.get(needed).is_some_and(|component| matches!(&component.update, Some(Phase::Withheld { needs }) if !needs.is_empty()));
            is_withheld || artifact.is_some_and(|artifact| matches!(self.builds.get(&artifact), Some(Build::Refused { .. })))
        };
        self.session.components.iter().find_map(|(address, component)| {
            let Some(Phase::Waiting { needs, .. }) = &component.update else { return None };
            needs.keys().any(|needed| matches!(needed, Producer::Declared(declared) if is_refused(declared))).then(|| (address.clone(), needs.clone()))
        })
    }

    // --- [CONTAINERS]

    fn compare(&mut self, running: BTreeMap<String, HashMap<String, String>>) {
        let at = self.now;
        let ended = self.session.components.iter().filter_map(|(address, component)| match &component.current {
            Current::Serving(Serving { source, container: Some(id), .. }) if !running.contains_key(id) => Some((address.clone(), source.clone())),
            Current::Serving(_) | Current::Absent | Current::External(_) | Current::Exited { .. } | Current::Completed { .. } => None,
        });
        let ended = ended.collect::<Vec<_>>();
        for (address, source) in ended {
            if self.revision.as_ref().is_none_or(|revision| revision.declared.declares(&address)) {
                self.replace(&address, Current::Exited { source, status: None, cause: None, output: Vec::new(), at });
                self.due.insert(address);
            } else {
                self.leave(&address);
            }
        }
        running.into_iter().for_each(|(id, labels)| self.observe(ContainerEvent { at, name: String::new(), id, labels, action: Action::Started }));
    }

    fn observe(&mut self, event: ContainerEvent) {
        let Some(address) = Component::read(Some(&event.labels)).map(|component| Address::from(&component)) else { return };
        let successor = match self.tracked.get_mut(&address) {
            Some(Tracking::Examined { later, .. }) => return later.push(event),
            _ if self.substituted.contains(&address) => return,
            Some(Tracking::Succeeded(successor)) => Some(successor.clone()),
            None => None,
        };
        let (Some(component), Some(revision)) = (self.session.components.get(&address), self.revision.clone()) else { return };
        let (current, is_working) = (component.current.clone(), component.update.as_ref().is_some_and(Phase::is_working));
        let (is_declared, is_program) = (revision.declared.declares(&address), matches!(address.kind(), Kind::Process | Kind::Container));
        let ContainerEvent { at, id, action, .. } = event;
        let serves = |serving: &Serving| serving.container.as_ref() == Some(&id);
        match (action, &current) {
            (Action::Exited { .. } | Action::Removed, _) if successor.as_ref() == Some(&id) => drop(self.tracked.remove(&address)),
            _ if is_working => (),
            (Action::Exited { exit: Exit { status, cause }, .. }, Current::Serving(serving)) if serves(serving) && is_declared => {
                let exited = Current::Exited { source: serving.source.clone(), status: Some(status), cause: cause.map(|cause| cause.to_string()), output: Vec::new(), at };
                match successor {
                    Some(container) => {
                        self.examine(&address, current);
                        self.commands.push(Command::Reach { revision, component: address, container, source: None, otherwise: Some(exited) });
                    }
                    None => {
                        self.replace(&address, exited.clone());
                        self.examine(&address, exited.clone());
                        self.commands.push(Command::ReadOutput { revision, component: address, container: id, exited });
                    }
                }
            }
            (Action::Started, Current::Serving(serving)) if is_program && serving.container.is_some() && !serves(serving) => drop(self.tracked.insert(address, Tracking::Succeeded(id))),
            (Action::Started, Current::Exited { source, .. }) if is_program => {
                let source = source.clone();
                self.examine(&address, current);
                self.commands.push(Command::Reach { revision, component: address, container: id, source, otherwise: None });
            }
            (Action::Exited { .. } | Action::Removed, Current::Serving(serving)) if !serves(serving) => (),
            (Action::Started | Action::Removed, Current::Exited { .. }) | (Action::Exited { .. } | Action::Removed, Current::Serving(_)) =>
                if is_declared {
                    self.due.extend([address])
                } else {
                    self.leave(&address)
                },
            (Action::Started | Action::Exited { .. } | Action::Removed, Current::Absent | Current::Serving(_) | Current::External(_) | Current::Exited { .. } | Current::Completed { .. })
            | (Action::Created | Action::OutOfMemory | Action::Healthy | Action::Unhealthy | Action::Paused | Action::Resumed | Action::Updated | Action::Signalled, _) => (),
        }
    }

    fn examine(&mut self, address: &Address, from: Current) { self.tracked.insert(address.clone(), Tracking::Examined { from: Box::new(from), later: Vec::new() }); }

    fn examined(&mut self, address: Address, current: Option<Current>) {
        let Some(Tracking::Examined { from, later }) = self.tracked.remove(&address) else { return };
        let is_unchanged = self.session.components.get(&address).is_some_and(|component| component.current == *from);
        if let Some(current) = current.filter(|_| is_unchanged) {
            let is_new = matches!((&*from, &current), (Current::Exited { .. }, Current::Serving(Serving { restarts: 0, .. })));
            self.replace(&address, current);
            self.due.extend(is_new.then_some(address));
        }
        later.into_iter().for_each(|event| self.observe(event));
    }
}
