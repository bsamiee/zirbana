use core::{fmt, future::ready, mem, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::{Docker, ProjectClient};
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::docker::{Identity, identity};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::runs::{Dispatch, Exit, Outcome};
use zirbana_state::Scope;
use zirbana_state::records::Fingerprint;

use super::{Attempts, Runtime, Version};
use crate::DeploymentError;
use crate::continuity::lost_machine::Awaited;
use crate::continuity::writers;
use crate::errors::refused;
use crate::operator::{Claimed, Context, Operator};
use crate::releases::Applied;
use crate::state::work::workloads::{self, Attempt, Purpose, TaskRun};
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Repetition {
    backend: Name,
    pub(crate) environment: Name,
    pub(crate) task: ProcessReference,
    request: Uuid,
    moves: BTreeMap<Address, Address>,
    pub last: TaskRun,
    pub output: Option<String>,
}

impl Repetition {
    pub(crate) fn without_output(self) -> Self { Self { output: None, ..self } }

    pub(crate) async fn apply(self, operator: &Operator<'_>) -> Result<Applied, DeploymentError> {
        let Self { backend, environment, task, request, moves, last, .. } = self;
        operator.require_own(&backend, &environment)?;
        let address = Address::from(&task);
        let changed = || DeploymentError::stale(&environment, format!("{address} or its last run changed after review"));
        let scope = Scope::write([Address::from(&task.app)]).reading([environment_address(), Segment::Backup.into()]);
        let closing = operator.reviewed(scope, format!("repeat {task} {environment}"), async |review| {
            let state = review.state();
            state.unreviewed_move(&moves).is_none().ok_or_else(changed)?;
            let dependencies = state.intent(operator)?.dependencies;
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

impl fmt::Display for Repetition {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, task, last: TaskRun { target, at, exit, .. }, output, .. } = self;
        write!(out, "{task} started in {environment}")?;
        target.iter().try_for_each(|target| write!(out, " on {target}"))?;
        match exit {
            Some(exit) => write!(out, " at {at} and {exit}"),
            None => write!(out, " at {at}, and nobody knows how it ended"),
        }?;
        writeln!(out)?;
        match output.as_deref() {
            None => writeln!(out, "Its output is gone with its container, or its machine does not answer"),
            Some("") => writeln!(out, "It printed nothing"),
            Some(output) => writeln!(out, "{output}"),
        }?;
        writeln!(out, "What it did stays. Another run starts from the beginning.")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RUNS]

impl TaskRun {
    pub(crate) fn latest(record: &Record<Infrastructure>) -> Option<Self> {
        let started = match &record.latest {
            Some(request) => Attempt::of(request)?.try_as_started_ref(),
            None => record.outputs_of::<workloads::Process>()?.as_ref(),
        };
        started.cloned()
    }

    pub(crate) fn machine(&self) -> Option<&Id<{ Kind::Machine }>> { self.target.as_ref()?.try_as_machine_ref() }
    pub(crate) fn has_succeeded(&self) -> bool { self.exit.as_ref().is_some_and(Exit::is_success) }
}

impl Attempt {
    pub(crate) fn of(request: &Request<Infrastructure>) -> Option<&Self> { request.receipt_of::<workloads::Process>() }
}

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
        let volume = state.writer(instance.name()).ok().and_then(|server| state.member_volume(server)).and_then(|volume| volume.created());
        let (made, volume) = match server(instance)?.filter(|_| matches!(share.kind, ShareKind::Database { .. })) {
            Some(docker) => {
                let Identity { system, oid } = identity(docker, &docker.project.container_name(instance.name()), share.object()).await?;
                (serde_json::to_value((system, oid)), None)
            }
            None => (serde_json::to_value(held.logins.get(&share.native_name).map(|login| login.data)), volume),
        };
        Ok((made?, volume))
    }));
    Ok(Fingerprint::of(&identities.await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?)?)
}

impl Claim {
    pub(crate) async fn run_task<'run>(
        &self,
        app: &App,
        runtime: impl AsyncFn(Option<&ComputeTarget>) -> Result<Box<dyn Runtime + 'run>, DeploymentError>,
        purpose: impl Future<Output = Result<Purpose, DeploymentError>>,
        version: impl AsyncFnOnce(&dyn Runtime) -> Result<Version, DeploymentError>,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let sent = Attempt::of(&step.request).cloned();
        let due = match seeds(app).find(|(seed, _)| *seed == step.change.address) {
            Some((_, database)) => Some(Purpose::Seed(database)).filter(|seed| sent.as_ref().is_some_and(|sent| sent.purpose() == seed)),
            None => Some(purpose.await?),
        };
        let is_due = |run: &TaskRun| due.as_ref() == Some(&run.purpose);
        let (started, last) = (sent.and_then(Attempt::try_as_started), self.state().last_runs.get(&step.change.address).cloned());
        if let Some(run) = started.iter().chain(&last).find(|run| is_due(run) && run.has_succeeded()) {
            return Ok(Outputs::of::<workloads::Process>(Some(run.clone())));
        }
        match started {
            Some(run) if is_due(&run) => return resume(runtime(run.target.as_ref()).await?.attempts(), run, step).await,
            Some(run) if run.exit.is_none() => finish_earlier(runtime(run.target.as_ref()).await?.attempts(), run, step).await?,
            Some(_) | None => (),
        }
        let Some(purpose) = due else { return Ok(step.record.outputs().cloned().unwrap_or_default()) };
        let runtime = runtime(None).await?;
        let version = version(&*runtime).await?;
        step.admit().await?;
        let id = runtime.create(&version, None).await?;
        let run = TaskRun { purpose, target: runtime.target(), id, at: Timestamp::now(), timeout: version.run.timeout, exit: None };
        step.submit(Attempt::Started(run.clone())).await?;
        follow(runtime.attempts(), run, step).await
    }
}

// --- [SEEDS]

impl Claimed<'_, Context<'_>> {
    pub(crate) async fn intend_seeds(&self, created: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        if created.is_empty() {
            return Ok(());
        }
        self.claim.try_update(|state| state.intend_seeds(self.document, self.claim.begun(), |database| created.contains(database))).await
    }

    pub(crate) async fn await_data(&self, owners: BTreeSet<Address>) -> Result<(), DeploymentError> {
        let awaiting = self.claim.try_update(|state| {
            let former = mem::replace(&mut state.awaited, owners);
            state.intend_seeds(self.document, self.claim.begun(), |owner| former.contains(owner))
        });
        awaiting.await
    }
}

impl Snapshot {
    fn intend_seeds(&mut self, document: &Document, release: Option<Uuid>, is_created: impl Fn(&Address) -> bool) -> Result<(), DeploymentError> {
        let lost = Awaited::of(self).addresses(self);
        let due = document.apps.iter().flat_map(seeds).filter(|(_, database)| is_created(database) && !lost.contains(database) && !self.awaited.contains(database)).collect::<Vec<_>>();
        due.into_iter().try_for_each(|(seed, database)| {
            let request = Request { release, receipt: Some(Attempt::Due(Purpose::Seed(database)).into()), ..Request::new(Action::Run, Work::None) };
            self.records.entry(seed.clone()).or_default().intend(&seed, request).map(drop).map_err(DeploymentError::from)
        })
    }
}

fn seeds(app: &App) -> impl Iterator<Item = (Address, Address)> {
    app.processes().filter_map(move |(name, process)| {
        let Trigger::Seed(key) = &process.run else { return None };
        Some((Address::from(&ProcessReference { app: app.id.clone(), process: name.clone() }), app.address(key)?))
    })
}

// --- [RESULTS]

pub(crate) async fn resume(attempts: &dyn Attempts, run: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    if run.exit.is_some() {
        return report(attempts, &step.change.address, &run).await;
    }
    if attempts.outcome(&run.id).await?.is_none() {
        step.remaining()?;
    }
    follow(attempts, run, step).await
}

async fn follow(attempts: &dyn Attempts, run: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    match ended(attempts, run, Dispatch::Start, step).await? {
        Ok(run) => report(attempts, &step.change.address, &run).await,
        Err(unstarted) => Err(refused(&step.change.address, unstarted)),
    }
}

async fn finish_earlier(attempts: &dyn Attempts, earlier: TaskRun, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
    let Ok(earlier) = ended(attempts, earlier, Dispatch::Retire, step).await? else { return Ok(()) };
    let address = &step.change.address;
    match report(attempts, address, &earlier).await {
        Err(error) => {
            tracing::warn!(%address, %error, "the task of the earlier release failed");
            attempts.discard(&earlier.id).await?;
        }
        Ok(_) => tracing::info!(%address, "the task of the earlier release finished"),
    }
    Ok(())
}

async fn ended(attempts: &dyn Attempts, run: TaskRun, dispatch: Dispatch, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Result<TaskRun, Outcome>, DeploymentError> {
    let admitting = Box::pin(async { Ok::<_, DeploymentError>(step.admit().await.map(|_| dispatch)?) });
    match attempts.supervise(&run.id, run.timeout.map(Duration::from), admitting).await? {
        Outcome::Exited { exit, .. } => {
            let run = TaskRun { exit: Some(exit), ..run };
            step.submit(Attempt::Started(run.clone())).await?;
            Ok(Ok(run))
        }
        unknown @ Outcome::Unknown => Err(refused(&step.change.address, format!("{unknown}. `repeat` runs it again"))),
        unstarted @ (Outcome::Refused(_) | Outcome::Retired) => {
            step.submit(Attempt::Due(run.purpose)).await?;
            Ok(Err(unstarted))
        }
    }
}

async fn report(attempts: &dyn Attempts, address: &Address, run: &TaskRun) -> Result<Outputs<Infrastructure>, DeploymentError> {
    if run.has_succeeded() {
        attempts.discard(&run.id).await?;
        return Ok(Outputs::of::<workloads::Process>(Some(run.clone())));
    }
    let printed = attempts.output(&run.id, 20).await.unwrap_or_default();
    Err(refused(address, run.exit.iter().map(ToString::to_string).chain(printed).filter(|line| !line.is_empty()).join("\n")))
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
        let is_task = self.document.process(task).is_some_and(|process| process.run.is_preparation());
        is_task.ok_or_else(|| refused(&address, "is no task of the definition"))?;
        let idle = || refused(&address, "has no failed or lost run to repeat. `apply` runs a task that is due, and waits for one that runs");
        let request = state.open(&address).ok_or_else(idle)?;
        let last = Attempt::of(request).and_then(Attempt::try_as_started_ref).cloned().ok_or_else(idle)?;
        let observing = async {
            let attempts: Box<dyn Attempts> = match last.target.as_ref().and_then(ComputeTarget::try_as_cluster_ref) {
                Some(cluster) => Box::new(self.namespace(cluster, state).await?),
                None => Box::new((**self).docker(last.machine().map(Id::name), state).await?.docker),
            };
            Ok::<_, DeploymentError>((attempts.outcome(&last.id).await?, attempts.output(&last.id, 100).await?))
        };
        let (outcome, output) = match observing.await {
            Err(error) if last.exit.is_some() => {
                tracing::warn!(%address, %error, "could not read what the task printed");
                (None, None)
            }
            observed => observed.map_err(|error| error.at(address.clone()))?,
        };
        let last = match (&last.exit, outcome) {
            (None, None) => return Err(idle()),
            (None, Some(Outcome::Exited { exit, .. })) => TaskRun { exit: Some(exit), ..last },
            (Some(_), _) | (None, Some(Outcome::Refused(_) | Outcome::Retired | Outcome::Unknown)) => last,
        };
        (!last.has_succeeded()).ok_or_else(idle)?;
        Ok((request, last, output))
    }
}

// --- [INTERRUPTIONS]

impl Claim {
    pub(crate) async fn settle_interrupted(&self, docker: &Docker, apps: Option<&[App]>) -> Result<(), DeploymentError> {
        let (state, attempts): (_, &dyn Attempts) = (self.state(), docker);
        let is_included = |app: &Name| apps.is_none_or(|apps| apps.iter().any(|held| held.id.name() == app));
        let tasks = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::App(app), Segment::Process(_)] if is_included(app)));
        for (address, request) in tasks.filter_map(|(address, record)| Some((address, record.open()?))) {
            let started = Attempt::of(request).and_then(Attempt::try_as_started_ref);
            let outcome = match (started, apps) {
                (Some(run), _) if run.has_succeeded() => continue,
                (Some(run), None) => Some(attempts.supervise(&run.id, Some(Duration::ZERO), Box::pin(ready(Ok(Dispatch::Retire)))).await?),
                (Some(run), Some(_)) => attempts.outcome(&run.id).await?,
                (None, _) => Some(Outcome::Retired),
            };
            match (started, outcome) {
                (Some(run), Some(Outcome::Exited { exit, .. })) if exit.is_success() => self.keep(address, request, Some(Attempt::Started(TaskRun { exit: Some(exit), ..run.clone() }))).await?,
                (_, Some(_)) => self.run_again(address, request, apps).await?,
                (_, None) => (),
            }
        }
        Ok(())
    }

    pub(crate) async fn run_again(&self, address: &Address, request: &Request<Infrastructure>, apps: Option<&[App]>) -> Result<(), DeploymentError> {
        let is_declared = |database: &Address| apps.is_none_or(|apps| apps.iter().flat_map(seeds).any(|(seed, created)| seed == *address && created == *database));
        let owed = Attempt::of(request).map(Attempt::purpose).filter(|purpose| purpose.try_as_seed_ref().is_some_and(is_declared));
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
