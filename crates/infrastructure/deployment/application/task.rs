use core::borrow::Borrow;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;

use bollard::errors::Error;
use bollard::models::{ContainerState, ContainerStateStatusEnum, DeviceRequest};
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Process, Ready, Trigger};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::exec::{Exit, ExitCause, Limits};
use zirbana_docker::containers::labels;
use zirbana_docker::{Conflict, ConflictOwner, Docker, DockerError, Label, Project};
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::docker::{Identity, identity};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_state::records::Fingerprint;

use super::AppHost;
use super::configuration::Configuration;
use super::container::{Mode, ProcessContainer, Workload};
use super::image::Runnable;
use crate::DeploymentError;
use crate::ownership::labelled;
use crate::record::Record;
use crate::state::{Claim, Snapshot};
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
pub(crate) struct Attempt {
    pub(crate) purpose: Purpose,
    pub(crate) machine: Option<Id<{ Kind::Machine }>>,
    pub(crate) name: Option<String>,
    pub(crate) container: Option<String>,
    pub(crate) exit: Option<i64>,
    pub(crate) ran: Option<String>,
}

impl Attempt {
    pub(crate) const fn new(purpose: Purpose, machine: Option<Id<{ Kind::Machine }>>) -> Self { Self { purpose, machine, name: None, container: None, exit: None, ran: None } }

    pub(crate) fn latest(record: &zirbana_provisioning::record::Record<Address>) -> Option<Self> {
        let sent = record.open().and_then(|request| request.receipt.as_ref());
        Self::deserialize(sent.or_else(|| record.outputs()?.values.get(ATTEMPT))?).ok()
    }

    pub(crate) fn last_run(record: &zirbana_provisioning::record::Record<Address>) -> Option<String> {
        let sent = record.latest.as_ref().and_then(|request| request.receipt.as_ref());
        let held = sent.or_else(|| record.outputs()?.values.get(ATTEMPT)).and_then(|held| Self::deserialize(held).ok())?;
        held.ran.filter(|_| matches!(held.purpose, Purpose::Release { .. }))
    }

    fn finished(outputs: Option<&Outputs>) -> Result<Option<Self>, serde_path_to_error::Error<serde_json::Error>> {
        outputs.and_then(|outputs| outputs.values.get(ATTEMPT)).map(serde_path_to_error::deserialize).transpose()
    }

    fn renewed(self) -> Self { Self { ran: self.ran, ..Self::new(self.purpose, self.machine) } }
}

pub(crate) struct Task<'run> {
    pub host: AppHost<'run>,
    pub app: &'run App,
    pub name: &'run Name,
    pub process: &'run Process,
    pub machine: Option<Id<{ Kind::Machine }>>,
    pub device: Option<DeviceRequest>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn is_due<'data>(
    state: &Snapshot,
    task: &ProcessReference,
    trigger: &Trigger,
    data: impl IntoIterator<Item = &'data Address>,
    contents: Option<Fingerprint>,
) -> Result<bool, DeploymentError> {
    let standing = |address: &Address| state.record(address).and_then(|record| record.standing.as_ref());
    match (trigger, contents) {
        (Trigger::Continuous, _) | (Trigger::Release, None) => Ok(false),
        (Trigger::Seed(key), _) => Ok(standing(&Address::from(&task.app).child(Segment::Database(key.clone()))).is_none()),
        (Trigger::Release, Some(contents)) => {
            let finished = Attempt::finished(state.record(&task.into()).and_then(|record| record.outputs()))?;
            Ok(!finished.is_some_and(|finished| matches!(finished.purpose, Purpose::Release { contents: held, .. } if held == contents)) || data.into_iter().any(|held| standing(held).is_none()))
        }
    }
}

pub(crate) fn data<'held, P: 'held>(dependencies: &Dependencies, instances: impl IntoIterator<Item = &'held Instance<P>>, app: &Id<{ Kind::App }>) -> Vec<(&'held Instance<P>, &'held Share)> {
    let owner = Address::from(app);
    let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == owner && link.to.kind() != Kind::Cache).map(|link| &link.to).collect::<BTreeSet<_>>();
    let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    shares.filter(|(_, share)| needed.contains(&share.owner)).collect()
}

pub(crate) async fn data_identity<'share>(
    record: &Record,
    project: &Project,
    shares: impl IntoIterator<Item = (&'share Name, &'share Share, Option<&'share Docker>)>,
) -> Result<Fingerprint, DeploymentError> {
    let identities = join_all(shares.into_iter().map(async |(instance, share, docker)| {
        let held = record.stored(instance)?.instance;
        let serving = docker.filter(|_| matches!(share.kind, ShareKind::Database { .. })).map(async |server| identity(server, &project.container_name(instance), share.object()).await);
        let database = OptionFuture::from(serving).await.transpose()?;
        Ok((held.shares.get(&share.native_name).map(serde_json::to_value).transpose()?, held.volume_created_at, database.map(|Identity { system, oid }| (system, oid))))
    }));
    Ok(Fingerprint::of(&identities.await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?)?)
}

impl Task<'_> {
    pub(crate) async fn run<I: Borrow<Runnable>>(
        self,
        purpose: impl Future<Output = Result<Purpose, DeploymentError>>,
        prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
        step: &mut Step<'_, Address, DeploymentError>,
    ) -> Result<Outputs, DeploymentError> {
        let due = match &self.process.run {
            Trigger::Continuous => return Ok(Outputs::default()),
            Trigger::Release => released(self.host.docker, purpose.await?, self.machine.clone(), step).await?,
            Trigger::Seed(_) => match step.receipt::<Attempt>()? {
                Some(due) => Either::Right(Attempt { machine: self.machine.clone(), ..due }),
                None => Either::Left(step.standing().cloned().unwrap_or_default()),
            },
        };
        match due {
            Either::Left(outputs) => Ok(outputs),
            Either::Right(attempt) => self.attempt(attempt, prepare, step).await,
        }
    }

    async fn attempt<I: Borrow<Runnable>>(
        self,
        mut attempt: Attempt,
        prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
        step: &mut Step<'_, Address, DeploymentError>,
    ) -> Result<Outputs, DeploymentError> {
        let (address, AppHost { docker, project, .. }) = (&step.change.address.clone(), self.host);
        if let Some(status) = attempt.exit {
            return ended(docker, address, &attempt, Exit { status, cause: None }).await;
        }
        let (image, configuration) = prepare.await?;
        let workload = Workload { app: self.app, name: self.name, process: self.process, mode: Mode::Task(self.device.as_ref()), image: image.borrow(), configuration: &configuration };
        let ProcessContainer { mut spec, .. } = workload.container(self.host, None, 1)?;
        let unique = attempt.name.get_or_insert_with(|| format!("{}.{}", spec.name, Uuid::new_v4().simple())).clone();
        spec.name.clone_from(&unique);
        spec.identity.clone_from(&unique);
        step.submit(&attempt).await?;
        let limit = self.process.timeout.map(Duration::from);
        let missing = || DockerError::Missing { subject: unique.clone() };
        let created = ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() };
        let (id, state) = match docker.container(attempt.container.as_deref().unwrap_or(&unique)).await? {
            Some(found) if !project.owns(labels(&found)) || labelled(labels(&found), Label::Name) != Some(&unique) =>
                return Err(DockerError::from(Conflict { name: unique, owner: ConflictOwner::Container(found.id) }).into()),
            Some(found) if found.state.as_ref().and_then(|state| state.status) == created.status && !spec.compare(&found)?.differences.is_empty() => {
                docker.remove(&unique).await?;
                (docker.create(&spec).await?, created)
            }
            Some(found) => (found.id.ok_or_else(missing)?, found.state.ok_or_else(missing)?),
            None if attempt.container.is_some() => return Err(lost(address)),
            None => (docker.create(&spec).await?, created),
        };
        (attempt.container, attempt.ran) = (Some(id.clone()), Some(unique));
        step.submit(&attempt).await?;
        let exit = match state.status {
            Some(ContainerStateStatusEnum::EXITED) => Exit::from(&state),
            Some(ContainerStateStatusEnum::CREATED) => {
                docker.launch(&id).await?;
                finished(docker, &id, limit).await?
            }
            Some(ContainerStateStatusEnum::RUNNING) => {
                let ran = state.started_at.and_then(|began| began.parse().ok()).map_or(Duration::ZERO, |began| Timestamp::now().duration_since(began).unsigned_abs());
                finished(docker, &id, limit.map(|limit| limit.saturating_sub(ran))).await?
            }
            status => return Err(refused(address, format!("has an unresolved native status {status:?}"))),
        };
        settle(docker, attempt, exit, step).await
    }
}

async fn finished(docker: &Docker, id: &str, limit: Option<Duration>) -> Result<Exit, DeploymentError> {
    let ended = match limit {
        Some(limit) => timeout(limit, docker.wait_exit(id, None)).await.ok(),
        None => Some(docker.wait_exit(id, None).await),
    };
    match ended {
        Some(exit) => Ok(exit?),
        None => {
            kill(docker, id).await?;
            let Exit { status, .. } = docker.wait_exit(id, None).await?;
            Ok(Exit { status, cause: (status != 0).then(|| ExitCause::Engine("it passed its `timeout`".to_owned())) })
        }
    }
}

async fn kill(docker: &Docker, id: &str) -> Result<(), Error> {
    match docker.api().kill_container(id, None).await {
        Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => Ok(()),
        killed => killed,
    }
}

async fn released(docker: &Docker, purpose: Purpose, machine: Option<Id<{ Kind::Machine }>>, step: &Step<'_, Address, DeploymentError>) -> Result<Either<Outputs, Attempt>, DeploymentError> {
    let sent = match step.receipt::<Attempt>()? {
        Some(sent) if sent.purpose == purpose && (sent.container.is_some() || sent.machine == machine) => return Ok(Either::Right(sent)),
        sent => sent,
    };
    OptionFuture::from(sent.as_ref().map(|earlier| finish_earlier(docker, &step.change.address, earlier))).await.transpose()?;
    let standing = Attempt::finished(step.standing())?;
    let ran = sent.and_then(|sent| sent.ran).or_else(|| standing.as_ref()?.ran.clone());
    match standing.filter(|finished| finished.purpose == purpose) {
        Some(finished) => Ok(Either::Left(Outputs::default().with(ATTEMPT, &Attempt { ran, ..finished })?)),
        None => Ok(Either::Right(Attempt { ran, ..Attempt::new(purpose, machine) })),
    }
}

pub(crate) async fn intend_seeds(document: &Document, created: &BTreeSet<&Address>, claim: &Claim) -> Result<(), DeploymentError> {
    let seeds = document.apps.iter().flat_map(|app| {
        app.processes().filter_map(move |(name, process)| {
            let Trigger::Seed(key) = &process.run else { return None };
            Some((app.address(key)?, ProcessReference { app: app.id.clone(), process: name.clone() }))
        })
    });
    let due = seeds.filter(|(database, _)| created.contains(database)).map(|(database, seed)| Ok((Address::from(&seed), serde_json::to_value(Attempt::new(Purpose::Seed(database), None))?)));
    let due = due.collect::<Result<Vec<_>, serde_json::Error>>()?;
    let intending = (!due.is_empty()).then(|| {
        claim.update(|state| {
            due.into_iter().for_each(|(seed, attempt)| _ = state.records.entry(seed).or_default().intend(Action::Run, Value::Null, attempt));
            Ok(())
        })
    });
    OptionFuture::from(intending).await.unwrap_or(Ok(()))
}

pub(crate) async fn observe(docker: &Docker, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let attempt = step.receipt::<Attempt>()?.ok_or_else(|| refused(address, "has no recorded attempt"))?;
    if let Some(status) = attempt.exit {
        return ended(docker, address, &attempt, Exit { status, cause: None }).await;
    }
    let id = attempt.container.as_deref().ok_or_else(|| lost(address))?;
    let state = docker.container(id).await?.ok_or_else(|| lost(address))?.state.unwrap_or_default();
    match state.status {
        Some(ContainerStateStatusEnum::EXITED) => settle(docker, attempt, Exit::from(&state), step).await,
        _ => Err(refused(address, "has no final exit status yet")),
    }
}

pub(crate) async fn settle_interrupted(docker: &Docker, claim: &Claim, app: Option<&Name>, is_over: bool) -> Result<(), DeploymentError> {
    let state = claim.state();
    let of_app = |address: &Address| matches!(address.segments(), [Segment::App(held), Segment::Process(_)] if app.is_none_or(|app| app == held));
    let open = state.records.iter().filter(|(address, _)| of_app(address)).filter_map(|(address, record)| Some((address, record.open()?, Attempt::latest(record)?)));
    for (address, request, attempt) in open.filter(|(.., attempt)| attempt.exit != Some(0)) {
        let Some(container) = &attempt.container else { continue };
        OptionFuture::from(is_over.then(|| kill(docker, container))).await.transpose()?;
        let held = docker.container(container).await?.and_then(|held| held.state);
        let settled = match held.as_ref().map(|held| (held.status, Exit::from(held))) {
            Some((Some(ContainerStateStatusEnum::EXITED), Exit { status: 0, cause: None })) => Attempt { exit: Some(0), ..attempt },
            Some((Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::RUNNING), _)) if !is_over => continue,
            _ => attempt.renewed(),
        };
        let receipt = serde_json::to_value(settled)?;
        let settling = claim.record(address, |record| record.intend(request.action, request.work.clone(), receipt));
        settling.await?;
    }
    Ok(())
}

async fn finish_earlier(docker: &Docker, address: &Address, attempt: &Attempt) -> Result<(), DeploymentError> {
    let Attempt { container: Some(id), exit: None, .. } = attempt else { return Ok(()) };
    docker.container(id).await?.ok_or_else(|| lost(address))?;
    let exit = docker.wait_exit(id, None).await?;
    match ended(docker, address, attempt, exit).await {
        Err(error) => tracing::warn!(%address, error = %Report::new(error), "the task of the earlier release failed"),
        Ok(_) => tracing::info!(%address, "the task of the earlier release finished"),
    }
    Ok(())
}

async fn settle(docker: &Docker, attempt: Attempt, exit: Exit, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let attempt = Attempt { exit: Some(exit.status), ..attempt };
    step.submit(&attempt).await?;
    ended(docker, &step.change.address, &attempt, exit).await
}

async fn ended(docker: &Docker, address: &Address, attempt: &Attempt, exit: Exit) -> Result<Outputs, DeploymentError> {
    let id = attempt.container.as_deref().unwrap_or_default();
    let held = docker.container(id).await?;
    if exit == (Exit { status: 0, cause: None }) {
        OptionFuture::from(held.map(|_| docker.stop_and_remove(id))).await.transpose()?;
        return Ok(Outputs::default().with(ATTEMPT, &Attempt { exit: Some(0), ..attempt.clone() })?);
    }
    let cause = exit.cause.or_else(|| Exit::from(held?.state.as_ref()?).cause);
    let logs = docker.tail_logs(id, 10, Limits { within: Duration::from(Ready::within()) / 16, bytes: 8192 }).await.unwrap_or_default();
    let stderr = cause.map(|cause| cause.to_string()).into_iter().chain([logs]).filter(|line| !line.is_empty()).join("\n");
    Err(DockerError::Exited { container: attempt.name.as_deref().unwrap_or(id).to_owned(), command: address.to_string(), status: exit.status, stderr }.into())
}

fn lost(address: &Address) -> DeploymentError { refused(address, "was started, and its container is gone. Its effects are unknown") }
