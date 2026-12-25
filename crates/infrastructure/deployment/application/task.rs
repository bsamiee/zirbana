use core::borrow::Borrow;
use core::fmt;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;

use bollard::errors::Error;
use bollard::models::{ContainerState, ContainerStateStatusEnum, DeviceRequest};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Process, Ready, Trigger};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::exec::{Exit, ExitCause, Limits};
use zirbana_docker::containers::name_of;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::docker::{Identity, identity};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;
use zirbana_state::records::Fingerprint;
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::AppHost;
use super::configuration::Configuration;
use super::container::{Mode, ProcessContainer, Workload};
use super::image::Runnable;
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::Target;
use crate::rollout::Applied;
use crate::state::{Claim, Snapshot, environment};
use crate::storage::refused;

// --- [VALUES] --------------------------------------------------------------------------

const ATTEMPT: &str = "attempt";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Purpose {
    Release { contents: Fingerprint, data: Fingerprint },
    Seed(Address),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskRun {
    pub(crate) purpose: Purpose,
    pub(crate) machine: Option<Id<{ Kind::Machine }>>,
    pub(crate) container: String,
    pub(crate) at: Timestamp,
    pub(crate) timeout: Option<quantities::Duration>,
    pub(crate) exit: Option<u32>,
    pub(crate) cause: Option<String>,
}

impl TaskRun {
    pub(crate) fn latest(record: &zirbana_provisioning::record::Record<Address>) -> Option<Self> {
        let Some(request) = &record.latest else { return Self::deserialize(record.outputs()?.values.get(ATTEMPT)?).ok() };
        if let Attempt::Started(run) = Attempt::read(request).ok()?? { Some(run) } else { None }
    }

    fn ended(self, Exit { status, cause }: Exit) -> Self { Self { exit: Some(status), cause: cause.map(|cause| cause.to_string()), ..self } }

    const fn has_succeeded(&self) -> bool { matches!(self, Self { exit: Some(0), cause: None, .. }) }

    pub(crate) fn has_finished(&self, contents: Fingerprint) -> bool { self.has_succeeded() && matches!(self.purpose, Purpose::Release { contents: held, .. } if held == contents) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Attempt {
    Due(Address),
    Started(TaskRun),
}

impl Attempt {
    pub(crate) fn read(request: &Request<Address>) -> Result<Option<Self>, serde_path_to_error::Error<serde_json::Error>> { request.receipt.as_ref().map(serde_path_to_error::deserialize).transpose() }

    const fn seed(&self) -> Option<&Address> {
        match self {
            Self::Due(database) | Self::Started(TaskRun { purpose: Purpose::Seed(database), .. }) => Some(database),
            Self::Started(TaskRun { purpose: Purpose::Release { .. }, .. }) => None,
        }
    }
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repetition {
    pub(crate) environment: Name,
    pub(crate) task: ProcessReference,
    pub(crate) last: TaskRun,
    pub(crate) output: Option<String>,
}

impl fmt::Display for Repetition {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, task, last: TaskRun { machine, at, exit, cause, .. }, output } = self;
        write!(out, "{task} started in {environment}")?;
        machine.iter().try_for_each(|machine| write!(out, " on {machine}"))?;
        match exit {
            Some(status) => write!(out, " at {at} and {}", ExitStatus::Exited(*status)),
            None => write!(out, " at {at}, and nobody knows how it ended"),
        }?;
        cause.iter().try_for_each(|cause| write!(out, ", as {cause}"))?;
        writeln!(out)?;
        match output.as_deref() {
            None => writeln!(out, "Its output is gone with its container, or its machine does not answer"),
            Some("") => writeln!(out, "It printed nothing"),
            Some(output) => writeln!(out, "{output}"),
        }?;
        writeln!(out, "What it did stays. Another run starts from the beginning.")
    }
}

pub(crate) struct Task<'run> {
    pub host: AppHost<'run>,
    pub app: &'run App,
    pub name: &'run Name,
    pub process: &'run Process,
    pub machine: Option<Id<{ Kind::Machine }>>,
    pub device: Option<DeviceRequest>,
    pub last: Option<TaskRun>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn data_shares<'held, P: 'held>(dependencies: &Dependencies, instances: impl IntoIterator<Item = &'held Instance<P>>, app: &Id<{ Kind::App }>) -> Vec<(&'held Instance<P>, &'held Share)> {
    let owner = Address::from(app);
    let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == owner && link.to.kind() != Kind::Cache).map(|link| &link.to).collect::<BTreeSet<_>>();
    let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    shares.filter(|(_, share)| needed.contains(&share.owner)).collect()
}

pub(crate) async fn data_identity<'held, P: 'held>(
    state: &Snapshot,
    project: &Project,
    shares: Vec<(&'held Instance<P>, &'held Share)>,
    server: impl Fn(&'held Instance<P>) -> Result<Option<&'held Docker>, DeploymentError>,
) -> Result<Fingerprint, DeploymentError> {
    let identities = join_all(shares.into_iter().map(async |(instance, share)| {
        let held = state.services.stored(instance.name())?.instance;
        let made = match server(instance)?.filter(|_| matches!(share.kind, ShareKind::Database { .. })) {
            Some(docker) => {
                let Identity { system, oid } = identity(docker, &project.container_name(instance.name()), share.object()).await?;
                serde_json::to_value((system, oid))
            }
            None => serde_json::to_value(held.shares.get(&share.native_name)),
        };
        Ok((made?, state.volumes.0.iter().filter(|(point, _)| point.owner == instance.address()).find_map(|(_, kept)| kept.created)))
    }));
    Ok(Fingerprint::of(&identities.await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?)?)
}

impl Task<'_> {
    pub(crate) async fn run<'engine, I: Borrow<Runnable>>(
        self,
        engine: impl Fn(&TaskRun) -> Result<&'engine Docker, DeploymentError>,
        purpose: impl Future<Output = Result<Purpose, DeploymentError>>,
        prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
        step: &mut Step<'_, Address, DeploymentError>,
    ) -> Result<Outputs, DeploymentError> {
        let sent = step.receipt::<Attempt>()?;
        let wanted = match &self.process.run {
            Trigger::Continuous => None,
            Trigger::Release => Some(purpose.await?),
            Trigger::Seed(key) => self.app.address(key).filter(|database| sent.as_ref().and_then(Attempt::seed) == Some(database)).map(Purpose::Seed),
        };
        let sent = if let Some(Attempt::Started(run)) = sent { Some(run) } else { None };
        let is_wanted = |run: &TaskRun| wanted.as_ref() == Some(&run.purpose);
        if let Some(finished) = sent.iter().chain(&self.last).find(|run| run.has_succeeded() && is_wanted(run)) {
            return Ok(Outputs::default().with(ATTEMPT, finished)?);
        }
        match sent {
            Some(run) if is_wanted(&run) => return resume(engine(&run)?, run, step).await,
            Some(earlier) if earlier.exit.is_none() => finish_earlier(engine(&earlier)?, earlier, step).await?,
            _ => (),
        }
        match wanted {
            Some(due) => self.start(due, prepare, step).await,
            None => Ok(step.standing().cloned().unwrap_or_default()),
        }
    }

    async fn start<I: Borrow<Runnable>>(
        self,
        purpose: Purpose,
        prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
        step: &mut Step<'_, Address, DeploymentError>,
    ) -> Result<Outputs, DeploymentError> {
        let (docker, (image, configuration)) = (self.host.docker, prepare.await?);
        let workload = Workload { app: self.app, name: self.name, process: self.process, mode: Mode::Task(self.device.as_ref()), image: image.borrow(), configuration: &configuration };
        let ProcessContainer { mut spec, .. } = workload.container(self.host, None, 1)?;
        spec.name = format!("{}.{}", spec.name, Uuid::new_v4().simple());
        spec.identity.clone_from(&spec.name);
        step.remaining()?;
        let container = docker.create(&spec).await?;
        docker.upload(&container, &spec.uploads).await?;
        let run = TaskRun { purpose, machine: self.machine, container, at: Timestamp::now(), timeout: self.process.timeout, exit: None, cause: None };
        step.submit(&Attempt::Started(run.clone())).await?;
        docker.launch(&run.container).await?;
        let limit = run.timeout.map(Duration::from);
        let run = awaited(docker, run, limit, step).await?;
        ended(docker, &step.change.address, &run).await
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
    let due = document.apps.iter().flat_map(seeds).filter(|(_, database)| created.contains(database));
    let due = due.map(|(seed, database)| Ok((seed, serde_json::to_value(Attempt::Due(database))?))).collect::<Result<Vec<_>, serde_json::Error>>()?;
    let intending = (!due.is_empty()).then(|| {
        claim.update(|state| {
            due.into_iter().for_each(|(seed, attempt)| _ = state.records.entry(seed).or_default().intend(Action::Run, Value::Null, attempt));
            Ok(())
        })
    });
    OptionFuture::from(intending).await.unwrap_or(Ok(()))
}

// --- [RESULTS]

pub(crate) async fn resume(docker: &Docker, run: TaskRun, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    if run.exit.is_some() {
        return ended(docker, address, &run).await;
    }
    let state = state(docker, address, &run).await?;
    if state.status != Some(ContainerStateStatusEnum::EXITED) {
        step.remaining()?;
    }
    if state.status == Some(ContainerStateStatusEnum::CREATED) {
        docker.launch(&run.container).await?;
    }
    let limit = left(&run, &state);
    let run = awaited(docker, run, limit, step).await?;
    ended(docker, address, &run).await
}

async fn finish_earlier(docker: &Docker, earlier: TaskRun, step: &mut Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
    let address = &step.change.address;
    let state = state(docker, address, &earlier).await?;
    if state.status == Some(ContainerStateStatusEnum::CREATED) {
        return Ok(());
    }
    let limit = left(&earlier, &state);
    let earlier = awaited(docker, earlier, limit, step).await?;
    match ended(docker, address, &earlier).await {
        Err(error) => tracing::warn!(%address, error = %Report::new(error), "the task of the earlier release failed"),
        Ok(_) => tracing::info!(%address, "the task of the earlier release finished"),
    }
    Ok(())
}

async fn state(docker: &Docker, address: &Address, run: &TaskRun) -> Result<ContainerState, DeploymentError> {
    let held = docker.container(&run.container).await?.ok_or_else(|| refused(address, "was started, and its container is gone. Its effects are unknown. `repeat` runs it again"))?;
    Ok(held.state.unwrap_or_default())
}

fn left(run: &TaskRun, state: &ContainerState) -> Option<Duration> {
    let limit = Duration::from(run.timeout?);
    match state.status {
        Some(ContainerStateStatusEnum::EXITED) => None,
        Some(ContainerStateStatusEnum::RUNNING) => {
            let began = state.started_at.as_deref().and_then(|began| began.parse::<Timestamp>().ok());
            Some(limit.saturating_sub(began.map_or_default(|began| Timestamp::now().duration_since(began).unsigned_abs())))
        }
        _ => Some(limit),
    }
}

async fn awaited(docker: &Docker, run: TaskRun, limit: Option<Duration>, step: &mut Step<'_, Address, DeploymentError>) -> Result<TaskRun, DeploymentError> {
    let ending = docker.wait_exit(&run.container, None);
    let ended = match limit {
        Some(limit) => timeout(limit, ending).await.ok(),
        None => Some(ending.await),
    };
    let exit = match ended {
        Some(exit) => exit?,
        None => {
            kill(docker, &run.container).await?;
            let Exit { status, .. } = docker.wait_exit(&run.container, None).await?;
            Exit { status, cause: (status != 0).then(|| ExitCause::Engine("it passed its `timeout`".to_owned())) }
        }
    };
    let run = run.ended(exit);
    step.submit(&Attempt::Started(run.clone())).await?;
    Ok(run)
}

async fn kill(docker: &Docker, id: &str) -> Result<(), Error> {
    match docker.api().kill_container(id, None).await {
        Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => Ok(()),
        killed => killed,
    }
}

async fn ended(docker: &Docker, address: &Address, run: &TaskRun) -> Result<Outputs, DeploymentError> {
    let id = run.container.as_str();
    if run.has_succeeded() {
        docker.stop_and_remove(id).await?;
        return Ok(Outputs::default().with(ATTEMPT, run)?);
    }
    let container = docker.container(id).await?.as_ref().and_then(name_of).unwrap_or(id).to_owned();
    let logs = printed(docker, id, 10).await.unwrap_or_default();
    let diagnostic = run.cause.iter().chain([&logs]).filter(|line| !line.is_empty()).join("\n");
    let status = ExitStatus::Exited(run.exit.unwrap_or_default());
    Err(DockerError::exited(&container)(CommandError { command: address.to_string(), status, diagnostic }).into())
}

async fn printed(docker: &Docker, id: &str, lines: usize) -> Result<String, DockerError> {
    docker.tail_logs(id, lines, Limits { within: Duration::from(Ready::within()) / 16, bytes: lines << 10 }).await
}

// --- [REPETITION]

pub(crate) async fn repetition(run: &Run, document: &Document, environment: &Name, host: &Host, task: ProcessReference) -> Result<Repetition, DeploymentError> {
    let (named, address) = (crate::plan::environment(document, environment)?, Address::from(&task));
    let is_task = document.app(task.app.name()).is_some_and(|app| app.processes().any(|(name, process)| *name == task.process && process.run.is_task()));
    is_task.ok_or_else(|| refused(&address, "is no task of the definition"))?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
    let reading = run.bounded(async || {
        let state = operator.state().await?;
        let idle = || refused(&address, "has no failed or lost run to repeat. `apply` runs a task that is due, and waits for one that runs");
        let last = state.record(&address).filter(|record| record.open().is_some()).and_then(TaskRun::latest).ok_or_else(idle)?;
        let observing = async {
            let docker = operator.docker(last.machine.as_ref().map(Id::name), &state).await?;
            let held = docker.container(&last.container).await?;
            let output = OptionFuture::from(held.as_ref().map(|_| printed(&docker, &last.container, 100))).await.transpose()?;
            Ok::<_, DeploymentError>((held.and_then(|held| held.state), output))
        };
        let (container, output) = match observing.await {
            Err(error) if last.exit.is_some() => {
                tracing::warn!(%address, error = %Report::new(error), "could not read what the task printed");
                (None, None)
            }
            observed => observed.map_err(|error| error.at(address.clone()))?,
        };
        let last = match container.filter(|container| last.exit.is_none() && container.status == Some(ContainerStateStatusEnum::EXITED)) {
            Some(container) => last.ended(Exit::from(&container)),
            None => last,
        };
        let is_over = last.exit.is_some() || output.is_none();
        (is_over && !last.has_succeeded()).ok_or_else(idle)?;
        Ok::<_, DeploymentError>((last, output))
    });
    let (last, output) = reading.await?;
    Ok(Repetition { environment: environment.clone(), task, last, output })
}

impl Repetition {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        let Self { environment: name, task, last, .. } = self;
        let address = Address::from(&task);
        let operator = Operator::open(run, document, Some(crate::plan::environment(document, &name)?), host, Scope::Access).await?;
        let scope = zirbana_state::Scope::write([Address::from(&task.app)]).reading([environment()]);
        let closing = operator.claimed(run, scope, format!("repeat {task} {name}"), async |claim| {
            let state = claim.state();
            let open = state.record(&address).and_then(zirbana_provisioning::record::Record::open);
            let attempt = open.map(Attempt::read).transpose()?.flatten();
            match (open, &attempt) {
                (Some(request), Some(Attempt::Started(held))) if held.container == last.container => run_again(claim, &address, request, attempt.as_ref(), Some(&document.apps)).await,
                _ => Err(DeploymentError::Stale { environment: name.clone(), reason: format!("{address} was repeated or released since") }),
            }
        });
        closing.await?;
        Box::pin(crate::rollout::apply(run, document, (&Target::Named(name), &BTreeSet::from([task.app])), host)).await
    }
}

pub(crate) async fn settle_interrupted(docker: &Docker, claim: &Claim, apps: Option<&[App]>, is_over: bool) -> Result<(), DeploymentError> {
    let state = claim.state();
    let is_included = |app: &Name| apps.is_none_or(|apps| apps.iter().any(|held| held.id.name() == app));
    let tasks = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::App(app), Segment::Process(_)] if is_included(app)));
    for (address, request) in tasks.filter_map(|(address, record)| Some((address, record.open()?))) {
        let attempt = Attempt::read(request)?;
        if let Some(Attempt::Started(run)) = &attempt {
            if run.has_succeeded() {
                continue;
            }
            OptionFuture::from(is_over.then(|| kill(docker, &run.container))).await.transpose()?;
            let held = docker.container(&run.container).await?.and_then(|held| held.state);
            match held.map(|held| (held.status, held.exit_code)) {
                Some((Some(ContainerStateStatusEnum::EXITED), Some(0))) => {
                    keep(claim, address, request, Some(Attempt::Started(TaskRun { exit: Some(0), cause: None, ..run.clone() }))).await?;
                    continue;
                }
                Some((status, _)) if !is_over && status != Some(ContainerStateStatusEnum::EXITED) => continue,
                _ => (),
            }
        }
        run_again(claim, address, request, attempt.as_ref(), apps).await?;
    }
    Ok(())
}

pub(crate) async fn run_again(claim: &Claim, address: &Address, request: &Request<Address>, attempt: Option<&Attempt>, apps: Option<&[App]>) -> Result<(), DeploymentError> {
    let is_declared = |database: &Address| apps.is_none_or(|apps| apps.iter().flat_map(seeds).any(|(seed, held)| seed == *address && held == *database));
    let owed = attempt.and_then(Attempt::seed).filter(|database| is_declared(database));
    keep(claim, address, request, owed.cloned().map(Attempt::Due)).await
}

async fn keep(claim: &Claim, address: &Address, request: &Request<Address>, next: Option<Attempt>) -> Result<(), DeploymentError> {
    let next = next.map(serde_json::to_value).transpose()?;
    let keeping = claim.record(address, |record| match next {
        Some(receipt) => _ = record.intend(request.action, request.work.clone(), receipt),
        None => record.reject("its run is over, and the next one starts from the beginning".to_owned()),
    });
    Ok(keeping.await?)
}
