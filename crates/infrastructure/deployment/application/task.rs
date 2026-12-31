use core::{fmt, future::ready, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::supervision::Dispatch;
use zirbana_docker::{Docker, DockerError, ProjectClient};
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::docker::{Identity, identity};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Scope;
use zirbana_state::records::Fingerprint;
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::{Attempts, Outcome, Output, Progress, Runtime, Version};
use crate::DeploymentError;
use crate::continuity::lost_machine::Awaited;
use crate::continuity::writers;
use crate::definition::target;
use crate::errors::refused;
use crate::operator::{Claimed, Context, Operator};
use crate::releases::Applied;
use crate::state::volumes::VolumeEntry;
use crate::state::work::workloads::{self, Attempt, Exit, ProcessOutputs, Purpose, TaskRun};
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

impl TaskRun {
    pub(crate) fn latest(record: &Record<Infrastructure>) -> Option<Self> {
        let started = match &record.latest {
            Some(request) => Attempt::of(request)?.started(),
            None => match record.outputs_of::<workloads::Process>()? {
                ProcessOutputs::Task(run) => Some(run),
                ProcessOutputs::Copies(_) => None,
            },
        };
        started.cloned()
    }

    pub(crate) fn machine(&self) -> Option<&Id<{ Kind::Machine }>> { self.target.as_ref()?.try_as_machine_ref() }

    const fn is_open(&self) -> bool { self.exit.is_none() }

    const fn has_succeeded(&self) -> bool { matches!(self.exit, Some(Exit { status: 0, cause: None })) }

    pub(crate) fn has_finished(&self, contents: Fingerprint) -> bool { self.has_succeeded() && matches!(self.purpose, Purpose::Release { contents: held, .. } if held == contents) }
}

impl Attempt {
    pub(crate) fn of(request: &Request<Infrastructure>) -> Option<&Self> { request.receipt_of::<workloads::Process>() }

    const fn started(&self) -> Option<&TaskRun> {
        match self {
            Self::Due(_) | Self::Retired(_) => None,
            Self::Started(run) => Some(run),
        }
    }

    const fn seed(&self) -> Option<&Address> {
        match self {
            Self::Due(database) | Self::Started(TaskRun { purpose: Purpose::Seed(database), .. }) | Self::Retired(Purpose::Seed(database)) => Some(database),
            Self::Started(TaskRun { purpose: Purpose::Release { .. }, .. }) | Self::Retired(Purpose::Release { .. }) => None,
        }
    }
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Repetition {
    backend: Name,
    pub(crate) environment: Name,
    pub(crate) task: ProcessReference,
    request: Uuid,
    moves: BTreeMap<Address, Address>,
    pub(crate) last: TaskRun,
    output: Option<String>,
}

impl fmt::Display for Repetition {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, task, last: TaskRun { target, at, exit, .. }, output, .. } = self;
        write!(out, "{task} started in {environment}")?;
        target.iter().try_for_each(|target| write!(out, " on {target}"))?;
        match exit {
            Some(Exit { status, .. }) => write!(out, " at {at} and {}", ExitStatus::Exited(*status)),
            None => write!(out, " at {at}, and nobody knows how it ended"),
        }?;
        exit.iter().flat_map(|exit| &exit.cause).try_for_each(|cause| write!(out, ", as {cause}"))?;
        writeln!(out)?;
        match output.as_deref() {
            None => writeln!(out, "Its output is gone with its container, or its machine does not answer"),
            Some("") => writeln!(out, "It printed nothing"),
            Some(output) => writeln!(out, "{output}"),
        }?;
        writeln!(out, "What it did stays. Another run starts from the beginning.")
    }
}

enum Next {
    Reuse(TaskRun),
    Follow(TaskRun),
    Start(Purpose),
    Rest,
}

impl Next {
    fn new(due: Option<Purpose>, sent: Option<TaskRun>, last: Option<TaskRun>) -> (Option<TaskRun>, Self) {
        let Some(purpose) = due else { return (sent.filter(TaskRun::is_open), Self::Rest) };
        let is_due = |run: &TaskRun| run.purpose == purpose;
        match (sent, last) {
            (Some(run), _) | (_, Some(run)) if is_due(&run) && run.has_succeeded() => (None, Self::Reuse(run)),
            (Some(run), _) if is_due(&run) => (None, Self::Follow(run)),
            (earlier, _) => (earlier.filter(TaskRun::is_open), Self::Start(purpose)),
        }
    }
}

pub(crate) struct Task<'run> {
    pub runtime: &'run dyn Runtime,
    pub app: &'run App,
    pub trigger: &'run Trigger,
    pub last: Option<TaskRun>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn data_shares<'held, P>(dependencies: &Dependencies, instances: &'held [Instance<P>], task: &Address) -> Vec<(&'held Instance<P>, &'held Share)> {
    let needed = dependencies.connections().filter_map(|(consumer, source)| (consumer.contains(task) && source.kind() != Kind::Cache).then_some(source)).collect::<BTreeSet<_>>();
    let shares = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    shares.filter(|(_, share)| share.sources().any(|source| needed.contains(source))).collect()
}

pub(crate) async fn data_identity<'held, P: 'held>(
    state: &Snapshot,
    shares: Vec<(&'held Instance<P>, &'held Share)>,
    server: impl Fn(&'held Instance<P>) -> Result<Option<&'held ProjectClient>, DeploymentError>,
) -> Result<Fingerprint, DeploymentError> {
    let identities = join_all(shares.into_iter().map(async |(instance, share)| {
        let held = state.services.stored(instance.name())?.instance;
        let volume = state.writer(instance.name()).ok().and_then(|server| state.member_volume(server)).and_then(VolumeEntry::created);
        let (made, volume) = match server(instance)?.filter(|_| matches!(share.kind, ShareKind::Database { .. })) {
            Some(docker) => {
                let Identity { system, oid } = identity(docker, &docker.project.container_name(instance.name()), share.object()).await?;
                (serde_json::to_value((system, oid)), None)
            }
            None => match held.credentials.data.get(&share.native_name) {
                Some(data) => (serde_json::to_value(data), volume),
                None => (serde_json::to_value(held.shares.get(&share.native_name)), volume),
            },
        };
        Ok((made?, volume))
    }));
    Ok(Fingerprint::of(&identities.await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?)?)
}

impl Task<'_> {
    pub(crate) async fn run<'engine, 'version>(
        self,
        attempts: impl Fn(&TaskRun) -> Result<&'engine dyn Attempts, DeploymentError>,
        purpose: impl Future<Output = Result<Purpose, DeploymentError>>,
        prepare: impl Future<Output = Result<Version<'version>, DeploymentError>>,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Self { runtime, app, trigger, last } = self;
        let sent = step.request.receipt_of::<workloads::Process>().cloned();
        let due = match trigger {
            Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => None,
            Trigger::Release => Some(purpose.await?),
            Trigger::Seed(key) => app.address(key).filter(|database| sent.as_ref().and_then(Attempt::seed) == Some(database)).map(Purpose::Seed),
        };
        let (earlier, next) = Next::new(due, sent.as_ref().and_then(Attempt::started).cloned(), last);
        if let Some(run) = earlier {
            finish_earlier(attempts(&run)?, run, step).await?;
        }
        match next {
            Next::Reuse(run) => Ok(finished(run)),
            Next::Follow(run) => resume(attempts(&run)?, run, step).await,
            Next::Start(purpose) => {
                let version = prepare.await?;
                step.admit().await?;
                let id = runtime.prepare(&version).await?;
                let run = TaskRun { purpose, target: runtime.target(), id, at: Timestamp::now(), timeout: version.run.timeout, exit: None };
                step.submit(Attempt::Started(run.clone())).await?;
                follow(runtime.attempts(), run, step).await
            }
            Next::Rest => Ok(step.current().cloned().unwrap_or_default()),
        }
    }
}

// --- [SEEDS]

fn seeds(app: &App) -> impl Iterator<Item = (Address, Address)> {
    app.processes().filter_map(move |(name, process)| {
        let Trigger::Seed(key) = &process.run else { return None };
        Some((Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() }), app.address(key)?))
    })
}

impl Claimed<'_, Context<'_>> {
    pub(crate) async fn intend_seeds(&self, created: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        let state = self.state();
        let awaiting = Awaited::of(&state).addresses(&state).into_iter().chain(state.awaited().iter().cloned()).collect::<BTreeSet<_>>();
        let due = self.document.apps.iter().flat_map(seeds).filter(|(_, database)| created.contains(database) && !awaiting.contains(database)).collect::<Vec<_>>();
        if due.is_empty() {
            return Ok(());
        }
        let intending = self.claim.update(|state| {
            due.into_iter().try_for_each(|(seed, database)| {
                let intended = state.records.entry(seed.clone()).or_default().intend(&seed, Request {
                    release: self.claim.begun(),
                    receipt: Some(Attempt::Due(database).into()),
                    ..Request::new(Action::Run, Work::None)
                });
                intended.map(drop).map_err(DeploymentError::from)
            })
        });
        intending.await
    }

    pub(crate) async fn await_data(&self, owners: BTreeSet<Address>) -> Result<(), DeploymentError> {
        let abandoned = self.claim.update(|state| Ok::<_, DeploymentError>(state.await_copy(owners))).await?;
        self.intend_seeds(&abandoned.iter().collect()).await
    }
}

// --- [RESULTS]

pub(crate) async fn resume(attempts: &dyn Attempts, run: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    if run.exit.is_some() {
        return report(attempts, &step.change.address, &run).await;
    }
    match attempts.progress(&run.id).await? {
        Progress::Waiting | Progress::Running => _ = step.remaining()?,
        Progress::Ended(_) => (),
    }
    follow(attempts, run, step).await
}

async fn follow(attempts: &dyn Attempts, run: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let admitting = Box::pin(async { Ok::<_, DeploymentError>(step.admit().await.map(|_| Dispatch::Start)?) });
    let outcome = attempts.supervise(&run.id, run.timeout.map(Duration::from), admitting).await?;
    let run = concluded(run, outcome, step).await?;
    report(attempts, &step.change.address, &run).await
}

async fn finish_earlier(attempts: &dyn Attempts, earlier: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
    let outcome = match attempts.supervise(&earlier.id, earlier.timeout.map(Duration::from), Box::pin(ready(Ok(Dispatch::Retire)))).await? {
        Outcome::Refused { is_gone: false, .. } => return Ok(()),
        Outcome::Retired | Outcome::Refused { is_gone: true, .. } => return Ok(step.submit(Attempt::Retired(earlier.purpose)).await?),
        outcome @ (Outcome::Exited { .. } | Outcome::Missing) => outcome,
    };
    let earlier = concluded(earlier, outcome, step).await?;
    let address = &step.change.address;
    match report(attempts, address, &earlier).await {
        Err(error) => {
            tracing::warn!(%address, error = %Report::new(error), "the task of the earlier release failed");
            attempts.discard(&earlier.id).await?;
        }
        Ok(_) => tracing::info!(%address, "the task of the earlier release finished"),
    }
    Ok(())
}

async fn concluded(run: TaskRun, outcome: Outcome, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<TaskRun, DeploymentError> {
    let address = &step.change.address;
    let (failure, is_gone) = match outcome {
        Outcome::Exited { exit: Exit { status, cause }, timed_out } => {
            let cause = if timed_out && status != 0 { Some("it passed its `timeout`".to_owned()) } else { cause };
            let run = TaskRun { exit: Some(Exit { status, cause }), ..run };
            step.submit(Attempt::Started(run.clone())).await?;
            return Ok(run);
        }
        Outcome::Refused { reason, is_gone } => (refused(address, format!("could not start: {reason}")), is_gone),
        Outcome::Retired => (refused(address, "did not start within its `timeout`"), true),
        Outcome::Missing => (refused(address, "was started, and nothing is left of it. Its effects are unknown. `repeat` runs it again"), false),
    };
    if is_gone {
        step.submit(Attempt::Retired(run.purpose)).await?;
    }
    Err(failure)
}

fn finished(run: TaskRun) -> Outputs<Infrastructure> { Outputs::of::<workloads::Process>(ProcessOutputs::Task(run)) }

async fn report(attempts: &dyn Attempts, address: &Address, run: &TaskRun) -> Result<Outputs<Infrastructure>, DeploymentError> {
    if run.has_succeeded() {
        attempts.discard(&run.id).await?;
        return Ok(finished(run.clone()));
    }
    let output = attempts.output(&run.id, 10).await.unwrap_or_default();
    let (name, text) = output.map_or_else(|| (run.id.clone(), String::new()), |Output { name, text }| (name, text));
    let (status, cause) = run.exit.as_ref().map_or((0, None), |Exit { status, cause }| (*status, cause.as_ref()));
    let diagnostic = cause.into_iter().chain([&text]).filter(|line| !line.is_empty()).join("\n");
    Err(DockerError::exited(&name)(CommandError { command: address.to_string(), status: ExitStatus::Exited(status), diagnostic }).into())
}

// --- [REPETITION]

impl Operator<'_> {
    pub(crate) async fn repetition(&self, task: ProcessReference) -> Result<Repetition, DeploymentError> {
        self.run
            .bounded(async || {
                let state = self.state().await?;
                let (request, last, output) = self.unfinished(&state, &task).await?;
                Ok(Repetition { backend: self.document.backend.clone(), environment: self.name().clone(), task, request: request.id, moves: state.moving, last, output })
            })
            .await
    }

    async fn unfinished<'state>(&self, state: &'state Snapshot, task: &ProcessReference) -> Result<(&'state Request<Infrastructure>, TaskRun, Option<String>), DeploymentError> {
        let address = Address::from(task);
        let is_task = self.document.apps.find(task.app.name()).and_then(|app| app.process(&task.process)).is_some_and(|process| process.run.is_task() && !process.run.is_deferred());
        is_task.ok_or_else(|| refused(&address, "is no task of the definition"))?;
        let idle = || refused(&address, "has no failed or lost run to repeat. `apply` runs a task that is due, and waits for one that runs");
        let request = state.record(&address).and_then(Record::open).ok_or_else(idle)?;
        let last = Attempt::of(request).and_then(Attempt::started).cloned().ok_or_else(idle)?;
        let observing = async {
            let attempts: Box<dyn Attempts> = match last.target.as_ref().and_then(ComputeTarget::try_as_cluster_ref) {
                Some(cluster) => Box::new(self.namespace(cluster, state).await?),
                None => Box::new((**self).docker(last.machine().map(Id::name), state).await?.docker),
            };
            let progress = attempts.progress(&last.id).await?;
            Ok::<_, DeploymentError>((progress, attempts.output(&last.id, 100).await?.map(|output| output.text)))
        };
        let (progress, output) = match observing.await {
            Err(error) if last.exit.is_some() => {
                tracing::warn!(%address, error = %Report::new(error), "could not read what the task printed");
                (Progress::Ended(Outcome::Missing), None)
            }
            observed => observed.map_err(|error| error.at(address.clone()))?,
        };
        let last = match (progress, &last.exit) {
            (Progress::Ended(Outcome::Exited { exit, .. }), None) => TaskRun { exit: Some(exit), ..last },
            (_, Some(_)) | (Progress::Ended(Outcome::Refused { .. } | Outcome::Retired | Outcome::Missing), None) => last,
            (Progress::Waiting | Progress::Running, None) => return Err(idle()),
        };
        (!last.has_succeeded()).ok_or_else(idle)?;
        Ok((request, last, output))
    }
}

impl Repetition {
    pub(crate) fn without_output(self) -> Self { Self { output: None, ..self } }

    pub(crate) async fn apply(self, operator: &Operator<'_>) -> Result<Applied, DeploymentError> {
        let Self { backend, environment, task, request, moves, last, .. } = self;
        operator.require_own(&backend, &environment)?;
        let address = Address::from(&task);
        let changed = || DeploymentError::Stale { environment: environment.clone(), reason: format!("{address} or its last run changed after review") };
        let scope = Scope::write([Address::from(&task.app)]).reading([environment_address(), Segment::Backup.into()]);
        let closing = operator.reviewed(scope, format!("repeat {task} {environment}"), async |review| {
            let state = review.state();
            state.unreviewed_move(&moves).is_none().ok_or_else(changed)?;
            let dependencies = target::placement(operator.document, operator.environment, &state.native())?.dependencies;
            let waiting = writers::waiting(&state, &dependencies);
            (!waiting.contains_key(&Address::from(&task.app))).ok_or_else(|| refused(&address, "waits for data restoration"))?;
            let (open, current, _) = operator.run.bounded(async || operator.unfinished(&state, &task).await).await?;
            (open.id == request && current == last).ok_or_else(changed)?;
            review.accept().await?.claim.run_again(&address, open, Some(&operator.document.apps)).await
        });
        closing.await?;
        Box::pin(operator.apply(&BTreeSet::from([task.app]))).await
    }
}

// --- [INTERRUPTIONS]

impl Claim {
    pub(crate) async fn settle_interrupted(&self, docker: &Docker, apps: Option<&[App]>) -> Result<(), DeploymentError> {
        let (state, attempts): (_, &dyn Attempts) = (self.state(), docker);
        let is_included = |app: &Name| apps.is_none_or(|apps| apps.iter().any(|held| held.id.name() == app));
        let tasks = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::App(app), Segment::Process(_)] if is_included(app)));
        for (address, request) in tasks.filter_map(|(address, record)| Some((address, record.open()?))) {
            let Some(run) = Attempt::of(request).and_then(Attempt::started) else {
                self.run_again(address, request, apps).await?;
                continue;
            };
            let progress = match apps {
                _ if run.has_succeeded() => continue,
                None => Progress::Ended(attempts.supervise(&run.id, Some(Duration::ZERO), Box::pin(ready(Ok(Dispatch::Retire)))).await?),
                Some(_) => attempts.progress(&run.id).await?,
            };
            match progress {
                Progress::Waiting | Progress::Running => (),
                Progress::Ended(Outcome::Exited { exit: Exit { status: 0, .. }, .. }) =>
                    self.keep(address, request, Some(Attempt::Started(TaskRun { exit: Some(Exit { status: 0, cause: None }), ..run.clone() }))).await?,
                Progress::Ended(_) => self.run_again(address, request, apps).await?,
            }
        }
        Ok(())
    }

    pub(crate) async fn run_again(&self, address: &Address, request: &Request<Infrastructure>, apps: Option<&[App]>) -> Result<(), DeploymentError> {
        let is_declared = |database: &Address| apps.is_none_or(|apps| apps.iter().flat_map(seeds).any(|(seed, created)| seed == *address && created == *database));
        let owed = Attempt::of(request).and_then(Attempt::seed).filter(|database| is_declared(database));
        self.keep(address, request, owed.cloned().map(Attempt::Due)).await
    }

    async fn keep(&self, address: &Address, request: &Request<Infrastructure>, next: Option<Attempt>) -> Result<(), DeploymentError> {
        let keeping = self.record(address, |record| match next {
            Some(next) => record.intend(address, Request { release: self.begun(), receipt: Some(next.into()), ..Request::new(request.action, request.work.clone()) }).map(drop),
            None => {
                record.reject("its run is over, and the next one starts from the beginning".to_owned());
                Ok(())
            }
        });
        keeping.await?.map_err(Into::into)
    }
}
