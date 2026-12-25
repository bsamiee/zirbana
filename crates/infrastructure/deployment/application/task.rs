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
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::AppHost;
use super::configuration::Configuration;
use super::container::{Mode, ProcessContainer, Workload};
use super::image::Runnable;
use crate::DeploymentError;
use crate::ownership::labelled;
use crate::record::Record;
use crate::state::Claim;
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
    pub(crate) exit: Option<u32>,
    pub(crate) cause: Option<String>,
}

impl Attempt {
    pub(crate) const fn new(purpose: Purpose, machine: Option<Id<{ Kind::Machine }>>) -> Self { Self { purpose, machine, name: None, container: None, exit: None, cause: None } }

    pub(crate) fn latest(record: &zirbana_provisioning::record::Record<Address>) -> Option<Self> {
        let held = match &record.latest {
            Some(request) => request.receipt.as_ref(),
            None => record.outputs()?.values.get(ATTEMPT),
        };
        Self::deserialize(held?).ok()
    }

    pub(crate) fn release_run(record: &zirbana_provisioning::record::Record<Address>) -> Option<Self> {
        Self::latest(record).filter(|attempt| attempt.container.is_some() && matches!(attempt.purpose, Purpose::Release { .. }))
    }

    pub(crate) fn has_finished(&self, contents: Fingerprint) -> bool { self.exit == Some(0) && matches!(self.purpose, Purpose::Release { contents: held, .. } if held == contents) }

    fn after(self, Exit { status, cause }: Exit) -> Self { Self { exit: Some(status), cause: cause.map(|cause| cause.to_string()), ..self } }

    fn renewed(self) -> Self { Self::new(self.purpose, self.machine) }
}

pub(crate) struct Task<'run> {
    pub host: AppHost<'run>,
    pub app: &'run App,
    pub name: &'run Name,
    pub process: &'run Process,
    pub machine: Option<Id<{ Kind::Machine }>>,
    pub device: Option<DeviceRequest>,
    pub last: Option<Attempt>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn data_shares<'held, P: 'held>(dependencies: &Dependencies, instances: impl IntoIterator<Item = &'held Instance<P>>, app: &Id<{ Kind::App }>) -> Vec<(&'held Instance<P>, &'held Share)> {
    let owner = Address::from(app);
    let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == owner && link.to.kind() != Kind::Cache).map(|link| &link.to).collect::<BTreeSet<_>>();
    let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    shares.filter(|(_, share)| needed.contains(&share.owner)).collect()
}

pub(crate) async fn data_identity<'held, P: 'held>(
    record: &Record,
    project: &Project,
    shares: Vec<(&'held Instance<P>, &'held Share)>,
    server: impl Fn(&'held Instance<P>) -> Result<Option<&'held Docker>, DeploymentError>,
) -> Result<Fingerprint, DeploymentError> {
    let identities = join_all(shares.into_iter().map(async |(instance, share)| {
        let held = record.stored(instance.name())?.instance;
        let made = match server(instance)?.filter(|_| matches!(share.kind, ShareKind::Database { .. })) {
            Some(docker) => {
                let Identity { system, oid } = identity(docker, &project.container_name(instance.name()), share.object()).await?;
                serde_json::to_value((system, oid))
            }
            None => serde_json::to_value(held.shares.get(&share.native_name)),
        };
        Ok((made?, held.volume_created_at))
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
            Trigger::Release => self.released(purpose.await?, step).await?,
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

    async fn released(&self, purpose: Purpose, step: &Step<'_, Address, DeploymentError>) -> Result<Either<Outputs, Attempt>, DeploymentError> {
        let sent = step.receipt::<Attempt>()?.filter(|sent| sent.container.is_some() || sent.purpose == purpose && sent.machine == self.machine);
        match (sent, &self.last) {
            (Some(sent), _) if sent.purpose == purpose => Ok(Either::Right(sent)),
            (None, Some(last)) if last.exit == Some(0) && last.purpose == purpose => Ok(Either::Left(Outputs::default().with(ATTEMPT, last)?)),
            (earlier, _) => {
                OptionFuture::from(earlier.as_ref().map(|earlier| finish_earlier(self.host.docker, &step.change.address, earlier))).await.transpose()?;
                Ok(Either::Right(Attempt::new(purpose, self.machine.clone())))
            }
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
            return ended(docker, address, &attempt, status).await;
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
        attempt.container = Some(id.clone());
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
        return ended(docker, address, &attempt, status).await;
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
    let status = exit.status;
    match ended(docker, address, &attempt.clone().after(exit), status).await {
        Err(error) => tracing::warn!(%address, error = %Report::new(error), "the task of the earlier release failed"),
        Ok(_) => tracing::info!(%address, "the task of the earlier release finished"),
    }
    Ok(())
}

async fn settle(docker: &Docker, attempt: Attempt, exit: Exit, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let status = exit.status;
    let attempt = attempt.after(exit);
    step.submit(&attempt).await?;
    ended(docker, &step.change.address, &attempt, status).await
}

async fn ended(docker: &Docker, address: &Address, attempt: &Attempt, status: u32) -> Result<Outputs, DeploymentError> {
    let id = attempt.container.as_deref().unwrap_or_default();
    if status == 0 && attempt.cause.is_none() {
        docker.stop_and_remove(id).await?;
        return Ok(Outputs::default().with(ATTEMPT, attempt)?);
    }
    let logs = docker.tail_logs(id, 10, Limits { within: Duration::from(Ready::within()) / 16, bytes: 8192 }).await.unwrap_or_default();
    let diagnostic = attempt.cause.iter().chain([&logs]).filter(|line| !line.is_empty()).join("\n");
    Err(DockerError::exited(attempt.name.as_deref().unwrap_or(id))(CommandError { command: address.to_string(), status: ExitStatus::Exited(status), diagnostic }).into())
}

fn lost(address: &Address) -> DeploymentError { refused(address, "was started, and its container is gone. Its effects are unknown") }
