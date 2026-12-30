use core::borrow::Borrow;
use core::{fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::supervision::Dispatch;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::docker::{Identity, identity};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::Fingerprint;
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::configuration::Configuration;
use super::image::Runnable;
use super::runtime::{Attempts, Outcome, Output, Progress, Runtime, Version};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::releases::Applied;
use crate::state::volumes::VolumeEntry;
use crate::state::work::workloads::{self, Attempt, Command, Exit, ProcessOutputs, Purpose, TaskRun};
use crate::state::work::{Infrastructure, Resource, Settled, Work};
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
    pub(crate) fn of(request: &Request<Infrastructure>) -> Option<&Self> { workloads::Process::receipt(request.receipt.as_ref()?) }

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
    Start { purpose: Purpose, earlier: Option<TaskRun> },
    Rest { earlier: Option<TaskRun> },
}

impl Next {
    fn new(due: Option<Purpose>, sent: Option<TaskRun>, last: Option<TaskRun>) -> Self {
        let Some(purpose) = due else { return Self::Rest { earlier: sent.filter(TaskRun::is_open) } };
        let is_due = |run: &TaskRun| run.purpose == purpose;
        match (sent, last) {
            (Some(run), _) | (_, Some(run)) if is_due(&run) && run.has_succeeded() => Self::Reuse(run),
            (Some(run), _) if is_due(&run) => Self::Follow(run),
            (earlier, _) => Self::Start { earlier: earlier.filter(TaskRun::is_open), purpose },
        }
    }
}

pub(crate) struct Task<'run> {
    pub runtime: Runtime<'run>,
    pub app: &'run App,
    pub name: &'run Name,
    pub process: &'run Process,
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
    project: &Project,
    shares: Vec<(&'held Instance<P>, &'held Share)>,
    server: impl Fn(&'held Instance<P>) -> Result<Option<&'held Docker>, DeploymentError>,
) -> Result<Fingerprint, DeploymentError> {
    let identities = join_all(shares.into_iter().map(async |(instance, share)| {
        let held = state.services.stored(instance.name())?.instance;
        let volume = state.writer(instance.name()).ok().and_then(|server| state.member_volume(server)).and_then(VolumeEntry::created);
        let (made, volume) = match server(instance)?.filter(|_| matches!(share.kind, ShareKind::Database { .. })) {
            Some(docker) => {
                let Identity { system, oid } = identity(docker, &project.container_name(instance.name()), share.object()).await?;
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
    pub(crate) async fn run<'engine, I: Borrow<Runnable>>(
        self,
        attempts: impl Fn(&TaskRun) -> Result<Attempts<'engine>, DeploymentError>,
        purpose: impl Future<Output = Result<Purpose, DeploymentError>>,
        prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let sent = step.receipt().and_then(workloads::Process::receipt).cloned();
        let due = match &self.process.run {
            Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => None,
            Trigger::Release => Some(purpose.await?),
            Trigger::Seed(key) => self.app.address(key).filter(|database| sent.as_ref().and_then(Attempt::seed) == Some(database)).map(Purpose::Seed),
        };
        match Next::new(due, sent.as_ref().and_then(Attempt::started).cloned(), self.last.clone()) {
            Next::Reuse(run) => Ok(finished(run)),
            Next::Follow(run) => resume(attempts(&run)?, run, step).await,
            Next::Rest { earlier: None } => Ok(step.current().cloned().unwrap_or_default()),
            Next::Rest { earlier: Some(run) } => {
                finish_earlier(attempts(&run)?, run, step).await?;
                Ok(step.current().cloned().unwrap_or_default())
            }
            Next::Start { purpose, earlier: None } => self.start(purpose, prepare, step).await,
            Next::Start { purpose, earlier: Some(run) } => {
                finish_earlier(attempts(&run)?, run, step).await?;
                self.start(purpose, prepare, step).await
            }
        }
    }

    async fn start<I: Borrow<Runnable>>(
        self,
        purpose: Purpose,
        prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Self { runtime, app, name, process, .. } = self;
        let (image, configuration) = prepare.await?;
        let version = Version { app, name, process, image: image.borrow(), configuration: &configuration, published: None, routes: &[] };
        step.admit().await?;
        let id = runtime.prepare(&version).await?;
        let run = TaskRun { purpose, target: runtime.target(), id, at: Timestamp::now(), timeout: process.timeout, exit: None };
        step.submit(Attempt::Started(run.clone())).await?;
        follow(runtime.attempts(), run, step).await
    }
}

// --- [SEEDS]

fn seeds(app: &App) -> impl Iterator<Item = (Address, Address)> {
    app.processes().filter_map(move |(name, process)| {
        let Trigger::Seed(key) = &process.run else { return None };
        Some((Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() }), app.address(key)?))
    })
}

pub(crate) async fn intend_seeds(document: &Document, created: &BTreeSet<&Address>, claim: &Claim) -> Result<(), DeploymentError> {
    let state = claim.state();
    let awaiting = crate::continuity::lost_machine::Awaited::of(&state).addresses(&state).into_iter().chain(state.awaited().iter().cloned()).collect::<BTreeSet<_>>();
    let due = document.apps.iter().flat_map(seeds).filter(|(_, database)| created.contains(database) && !awaiting.contains(database));
    let due = due.collect::<Vec<_>>();
    let intending = (!due.is_empty()).then(|| {
        claim.update(|state| {
            due.into_iter().try_for_each(|(seed, database)| {
                state.records.entry(seed.clone()).or_default().intend(&seed, Action::Run, Work::None, Some(Attempt::Due(database).into()), claim.begun()).map(drop).map_err(DeploymentError::from)
            })
        })
    });
    OptionFuture::from(intending).await.unwrap_or(Ok(()))
}

pub(crate) async fn await_data(document: &Document, claim: &Claim, owners: BTreeSet<Address>) -> Result<(), DeploymentError> {
    let abandoned = claim.update(|state| Ok::<_, DeploymentError>(state.await_copy(owners))).await?;
    intend_seeds(document, &abandoned.iter().collect(), claim).await
}

// --- [RESULTS]

pub(crate) async fn resume(attempts: Attempts<'_>, run: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    if run.exit.is_some() {
        return report(attempts, &step.change.address, &run).await;
    }
    match attempts.progress(&run.id).await? {
        Progress::Waiting | Progress::Running => _ = step.remaining()?,
        Progress::Exited(_) | Progress::Missing => (),
    }
    follow(attempts, run, step).await
}

async fn follow(attempts: Attempts<'_>, run: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let outcome = attempts.supervise(&run.id, run.timeout.map(Duration::from), async || Ok(step.admit().await.map(|_| Dispatch::Start)?)).await?;
    let run = concluded(run, outcome, step).await?;
    report(attempts, &step.change.address, &run).await
}

async fn finish_earlier(attempts: Attempts<'_>, earlier: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
    let outcome = match attempts.supervise(&earlier.id, earlier.timeout.map(Duration::from), async || Ok(Dispatch::Retire)).await? {
        Outcome::Refused { .. } if !matches!(earlier.target, Some(ComputeTarget::Cluster(_))) => return Ok(()),
        Outcome::Retired | Outcome::Refused { .. } => return Ok(step.submit(Attempt::Retired(earlier.purpose)).await?),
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
    let exit = match outcome {
        Outcome::Exited { exit: Exit { status, .. }, timed_out: true } if status != 0 => Exit { status, cause: Some("it passed its `timeout`".to_owned()) },
        Outcome::Exited { exit, .. } => exit,
        Outcome::Refused { reason } => {
            let retiring = matches!(run.target, Some(ComputeTarget::Cluster(_))).then(|| step.submit(Attempt::Retired(run.purpose)));
            OptionFuture::from(retiring).await.transpose()?;
            return Err(refused(address, format!("could not start: {reason}")));
        }
        Outcome::Retired => {
            let failure = refused(address, "did not start within its `timeout`");
            step.submit(Attempt::Retired(run.purpose)).await?;
            return Err(failure);
        }
        Outcome::Missing => return Err(refused(address, "was started, and nothing is left of it. Its effects are unknown. `repeat` runs it again")),
    };
    let run = TaskRun { exit: Some(exit), ..run };
    step.submit(Attempt::Started(run.clone())).await?;
    Ok(run)
}

fn finished(run: TaskRun) -> Outputs<Infrastructure> { workloads::Process::complete(ProcessOutputs::Task(run), Command::default()) }

async fn report(attempts: Attempts<'_>, address: &Address, run: &TaskRun) -> Result<Outputs<Infrastructure>, DeploymentError> {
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

pub(crate) async fn repetition(run: &Run, document: &Document, environment: &Name, host: &Host, task: ProcessReference) -> Result<Repetition, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(crate::definition::target::environment(document, environment)?), host);
    run.bounded(async || {
        let state = operator.state().await?;
        let (request, last, output) = Repetition::observe(&operator, &state, &task, true).await?;
        Ok(Repetition { backend: document.backend.clone(), environment: environment.clone(), task, request: request.id, moves: state.moving, last, output })
    })
    .await
}

impl Repetition {
    pub(crate) fn without_output(self) -> Self { Self { output: None, ..self } }

    async fn observe<'state>(
        operator: &Operator<'_>,
        state: &'state Snapshot,
        task: &ProcessReference,
        logs: bool,
    ) -> Result<(&'state Request<Infrastructure>, TaskRun, Option<String>), DeploymentError> {
        let address = Address::from(task);
        let is_task = operator.document.app(task.app.name()).is_some_and(|app| app.processes().any(|(name, process)| *name == task.process && process.run.is_task() && !process.run.is_deferred()));
        is_task.ok_or_else(|| refused(&address, "is no task of the definition"))?;
        let idle = || refused(&address, "has no failed or lost run to repeat. `apply` runs a task that is due, and waits for one that runs");
        let request = state.record(&address).and_then(Record::open).ok_or_else(idle)?;
        let last = Attempt::of(request).and_then(Attempt::started).cloned().ok_or_else(idle)?;
        let read = async |attempts: Attempts<'_>| {
            let progress = attempts.progress(&last.id).await?;
            let output = OptionFuture::from(logs.then(|| attempts.output(&last.id, 100))).await.transpose()?.flatten();
            Ok::<_, DeploymentError>((progress, output.map(|output| output.text)))
        };
        let observing = async {
            match last.target.as_ref().and_then(ComputeTarget::try_as_cluster_ref).zip(operator.environment) {
                Some((cluster, environment)) => read(Attempts::Cluster(&operator.connections(environment).namespace_on(cluster, state, None).await?)).await,
                None => read(Attempts::Machine(&operator.docker(last.machine().map(Id::name), state).await?)).await,
            }
        };
        let (progress, output) = match observing.await {
            Err(error) if last.exit.is_some() => {
                tracing::warn!(%address, error = %Report::new(error), "could not read what the task printed");
                (Progress::Missing, None)
            }
            observed => observed.map_err(|error| error.at(address.clone()))?,
        };
        let last = match (progress, &last.exit) {
            (_, Some(_)) | (Progress::Missing, None) => last,
            (Progress::Exited(exit), None) => TaskRun { exit: Some(exit), ..last },
            (Progress::Waiting | Progress::Running, None) => return Err(idle()),
        };
        (!last.has_succeeded()).ok_or_else(idle)?;
        Ok((request, last, output))
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        let Self { backend, environment: name, task, request, moves, last, .. } = self;
        let address = Address::from(&task);
        let changed = || DeploymentError::Stale { environment: name.clone(), reason: format!("{address} or its last run changed after review") };
        (backend == document.backend).ok_or_else(changed)?;
        let named = crate::definition::target::environment(document, &name)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let scope = zirbana_state::Scope::write([Address::from(&task.app)]).reading([environment_address(), Segment::Backup.into()]);
        let closing = operator.reviewed(run, scope, format!("repeat {task} {name}"), async |review| {
            let state = review.state();
            state.unreviewed_move(&moves).is_none().ok_or_else(changed)?;
            let dependencies = crate::definition::target::placement(document, named, &state.native())?.dependencies;
            let waiting = crate::continuity::replacement::writers(&state, &dependencies);
            (!waiting.contains_key(&Address::from(&task.app))).ok_or_else(|| refused(&address, "waits for data restoration"))?;
            let (open, held, _) = run.bounded(async || Self::observe(&operator, &state, &task, false).await).await?;
            (open.id == request && held == last).ok_or_else(changed)?;
            run_again(review.accept().await?, &address, open, Some(&Attempt::Started(held)), Some(&document.apps)).await
        });
        closing.await?;
        Box::pin(crate::releases::apply(run, document, (&name, &BTreeSet::from([task.app])), host)).await
    }
}

pub(crate) async fn settle_interrupted(docker: &Docker, claim: &Claim, apps: Option<&[App]>, is_over: bool) -> Result<(), DeploymentError> {
    let (state, attempts) = (claim.state(), Attempts::Machine(docker));
    let is_included = |app: &Name| apps.is_none_or(|apps| apps.iter().any(|held| held.id.name() == app));
    let tasks = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::App(app), Segment::Process(_)] if is_included(app)));
    for (address, request) in tasks.filter_map(|(address, record)| Some((address, record.open()?))) {
        let attempt = Attempt::of(request);
        let left = match attempt {
            Some(Attempt::Started(run)) if run.has_succeeded() => continue,
            Some(Attempt::Started(run)) if is_over => (ended(attempts.supervise(&run.id, Some(Duration::ZERO), async || Ok(Dispatch::Retire)).await?), Some(run)),
            Some(Attempt::Started(run)) => (attempts.progress(&run.id).await?, Some(run)),
            Some(Attempt::Due(_) | Attempt::Retired(_)) | None => (Progress::Missing, None),
        };
        match left {
            (Progress::Exited(exit @ Exit { status: 0, .. }), Some(run)) =>
                keep(claim, address, request, Some(Attempt::Started(TaskRun { exit: Some(Exit { cause: None, ..exit }), ..run.clone() }))).await?,
            (Progress::Waiting | Progress::Running, _) => (),
            (Progress::Exited(_) | Progress::Missing, _) => run_again(claim, address, request, attempt, apps).await?,
        }
    }
    Ok(())
}

fn ended(outcome: Outcome) -> Progress {
    match outcome {
        Outcome::Exited { exit, .. } => Progress::Exited(exit),
        Outcome::Refused { .. } | Outcome::Retired | Outcome::Missing => Progress::Missing,
    }
}

pub(crate) async fn run_again(claim: &Claim, address: &Address, request: &Request<Infrastructure>, attempt: Option<&Attempt>, apps: Option<&[App]>) -> Result<(), DeploymentError> {
    let is_declared = |database: &Address| apps.is_none_or(|apps| apps.iter().flat_map(seeds).any(|(seed, held)| seed == *address && held == *database));
    let owed = attempt.and_then(Attempt::seed).filter(|database| is_declared(database));
    keep(claim, address, request, owed.cloned().map(Attempt::Due)).await
}

async fn keep(claim: &Claim, address: &Address, request: &Request<Infrastructure>, next: Option<Attempt>) -> Result<(), DeploymentError> {
    let keeping = claim.record(address, |record| match next {
        Some(next) => record.intend(address, request.action, request.work.clone(), Some(next.into()), claim.begun()).map(drop),
        None => {
            record.reject("its run is over, and the next one starts from the beginning".to_owned());
            Ok(())
        }
    });
    keeping.await?.map_err(Into::into)
}
