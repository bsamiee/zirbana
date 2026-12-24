use core::borrow::Borrow;
use core::time::Duration;

use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, DeviceRequest};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Process, Ready};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::labels;
use zirbana_docker::{Conflict, ConflictOwner, Daemon, Docker, DockerError, Label, Project};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::Fingerprint;

use super::configuration::Configuration;
use super::container::{Mode, ProcessContainer, ProcessSettings, gpu_request};
use super::image::Runnable;
use crate::DeploymentError;
use crate::ownership::labelled;
use crate::storage::refused;

// --- [VALUES] --------------------------------------------------------------------------

const ATTEMPT: &str = "attempt";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{cluster}/{oid}")]
pub(crate) struct DatabaseIdentity {
    pub(crate) cluster: u64,
    pub(crate) oid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Purpose {
    Release(Fingerprint),
    Database { instance: Name, name: String, identity: Option<DatabaseIdentity> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attempt {
    pub(crate) purpose: Purpose,
    pub(crate) machine: Option<Id<{ Kind::Machine }>>,
    pub(crate) name: Option<String>,
    pub(crate) container: Option<String>,
    pub(crate) exit: Option<i64>,
}

impl Attempt {
    pub(crate) const fn new(purpose: Purpose, machine: Option<Id<{ Kind::Machine }>>) -> Self { Self { purpose, machine, name: None, container: None, exit: None } }

    pub(crate) fn latest(record: &Record<Address>) -> Option<Self> {
        let sent = record.open().and_then(|request| request.receipt.as_ref());
        Self::deserialize(sent.or_else(|| record.outputs()?.values.get(ATTEMPT))?).ok()
    }

    pub(crate) fn of(request: &Request<Address>) -> Result<Option<Self>, DeploymentError> { crate::release::evidence(request, ATTEMPT) }

    pub(crate) fn finished(step: &Step<'_, Address, DeploymentError>) -> Result<Option<Self>, DeploymentError> {
        Ok(step.standing().and_then(|outputs| outputs.values.get(ATTEMPT)).map(serde_path_to_error::deserialize).transpose()?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn run<I: Borrow<Runnable>>(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    app: &App,
    (name, process): (&Name, &Process),
    prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
    device: Option<&DeviceRequest>,
    (mut attempt, step): (Attempt, &mut Step<'_, Address, DeploymentError>),
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    if let Some(status) = attempt.exit {
        return ended(docker, address, &attempt, Exit { status, cause: None }).await;
    }
    let (image, configuration) = prepare.await?;
    let local = process.gpus.filter(|_| attempt.machine.is_none()).map(gpu_request);
    let mode = Mode::Task(device.or(local.as_ref()));
    let ProcessContainer { mut spec, .. } =
        ProcessContainer::new((project, daemon), app, (name, process, ProcessSettings::new(app, (name, process))?), (mode, None, 1), image.borrow(), &configuration)?;
    let unique = attempt.name.get_or_insert_with(|| format!("{}.{}", spec.name, Uuid::new_v4().simple())).clone();
    spec.name.clone_from(&unique);
    spec.identity.clone_from(&unique);
    step.submit(&attempt).await?;
    let missing = || DockerError::Missing { subject: unique.clone() };
    let (id, state) = match docker.container(attempt.container.as_deref().unwrap_or(&unique)).await? {
        Some(found) if project.owns(labels(&found)) && labelled(labels(&found), Label::Name) == Some(&unique) && spec.differences(&found)?.is_empty() =>
            (found.id.ok_or_else(missing)?, found.state.ok_or_else(missing)?),
        Some(found) => return Err(DockerError::from(Conflict { name: unique, owner: ConflictOwner::Container(found.id) }).into()),
        None if attempt.container.is_some() => return Err(lost(address)),
        None => (docker.create(&spec).await?, ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() }),
    };
    attempt.container = Some(id.clone());
    step.submit(&attempt).await?;
    let exit = match state.status {
        Some(ContainerStateStatusEnum::EXITED) => Exit::from(&state),
        Some(ContainerStateStatusEnum::CREATED) => {
            docker.api().start_container(&id, None).await.map_err(DockerError::from)?;
            docker.wait_exit(&id, None).await?
        }
        Some(ContainerStateStatusEnum::RUNNING) => docker.wait_exit(&id, None).await?,
        status => return Err(refused(address, format!("has an unresolved native status {status:?}"))),
    };
    settle(docker, (attempt, exit), step).await
}

pub(crate) async fn observe(docker: &Docker, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let attempt = step.receipt::<Attempt>()?.ok_or_else(|| refused(address, "has no recorded attempt"))?;
    if let Some(status) = attempt.exit {
        return ended(docker, address, &attempt, Exit { status, cause: None }).await;
    }
    let Some(id) = &attempt.container else { return Err(refused(address, "has not started. Run `apply` to continue it")) };
    let state = docker.container(id).await?.ok_or_else(|| lost(address))?.state.unwrap_or_default();
    match state.status {
        Some(ContainerStateStatusEnum::EXITED) => settle(docker, (attempt, Exit::from(&state)), step).await,
        _ => Err(refused(address, "has no final exit status yet")),
    }
}

pub(crate) async fn finish_earlier(docker: &Docker, address: &Address, attempt: &Attempt) -> Result<(), DeploymentError> {
    let Attempt { container: Some(id), exit: None, .. } = attempt else { return Ok(()) };
    docker.container(id).await?.ok_or_else(|| lost(address))?;
    let exit = docker.wait_exit(id, None).await?;
    match ended(docker, address, attempt, exit).await {
        Err(error) => tracing::warn!(%address, %error, "the task of the earlier release failed"),
        Ok(_) => tracing::info!(%address, "the task of the earlier release finished"),
    }
    Ok(())
}

async fn settle(docker: &Docker, (attempt, exit): (Attempt, Exit), step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let attempt = Attempt { exit: Some(exit.status), ..attempt };
    step.submit(&attempt).await?;
    ended(docker, &step.change.address, &attempt, exit).await
}

async fn ended(docker: &Docker, address: &Address, attempt: &Attempt, exit: Exit) -> Result<Outputs, DeploymentError> {
    let id = attempt.container.as_deref().unwrap_or_default();
    match (exit, docker.container(id).await?) {
        (Exit { status: 0, cause: None }, held) => {
            if held.is_some() {
                docker.stop_and_remove(id).await?;
            }
            Ok(Outputs::default().with(ATTEMPT, &Attempt { exit: Some(0), ..attempt.clone() })?)
        }
        (Exit { status, cause }, held) => {
            let cause = cause.or_else(|| Exit::from(held.and_then(|held: ContainerInspectResponse| held.state).as_ref()?).cause);
            Err(exited((docker, address, attempt.name.as_deref().unwrap_or(id), id), Exit { status, cause }).await.into())
        }
    }
}

fn lost(address: &Address) -> DeploymentError { refused(address, "was started, and its container is gone. Its effects are unknown") }

pub(super) async fn exited((docker, command, name, id): (&Docker, &impl ToString, &str, &str), Exit { status, cause }: Exit) -> DockerError {
    let logs = docker.tail_logs(id, 10, 4096, Duration::from(Ready::within()) / 16).await.unwrap_or_default();
    let stderr = cause.map(|cause| cause.to_string()).into_iter().chain([logs]).filter(|line| !line.is_empty()).join("\n");
    DockerError::Exited { container: name.to_owned(), command: command.to_string(), status, stderr }
}
