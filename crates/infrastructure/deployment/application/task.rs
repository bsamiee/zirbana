use core::borrow::Borrow;
use core::time::Duration;

use bollard::models::{ContainerState, ContainerStateStatusEnum, DeviceRequest};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::app::App;
use zirbana::app::process::{Once, Process, Ready};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::{Conflict, ConflictOwner, Daemon, Docker, DockerError, Label, Project};
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationId, OperationOutcome};

use super::configuration::Configuration;
use super::container::{Mode, ProcessContainer, ProcessSettings, gpu_request};
use super::image::Runnable;
use crate::DeploymentError;
use crate::ownership::labelled;
use crate::record::Deployed;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn run<I: Borrow<Runnable>>(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    app: &App,
    (name, process): (&Name, &Process),
    prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
    (device, machine): (Option<&DeviceRequest>, Option<&Id<{ Kind::Machine }>>),
    operation: &OperationId,
    claim: &mut Claim<'_, Deployed>,
) -> Result<(), DeploymentError> {
    let failed = |reason| DeploymentError::AppOption { app: app.id.name().clone(), reason };
    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
    let held = claim.state().journal().get(operation);
    held.is_none_or(|entry| entry.machine() == machine).ok_or_else(|| failed(format!("{operation} was recorded on a different machine")))?;
    let prior = held.and_then(|entry| {
        entry.receipts().iter().rev().find_map(|receipt| match receipt {
            NativeReceipt::Task { container, exit } => Some((container.clone(), *exit)),
            _ => None,
        })
    });
    match held.and_then(|entry| entry.outcome()) {
        Some(OperationOutcome::Applied) => {
            if let Some((container, Some(0))) = &prior {
                docker.stop_and_remove(container).await?;
            }
            return Ok(());
        }
        Some(OperationOutcome::Rejected { reason }) => return Err(failed(reason.clone())),
        None => (),
    }
    if let Some((id, Some(status))) = &prior {
        let observed = docker.container(id).await?;
        let label = observed.as_ref().and_then(name_of).unwrap_or(id);
        let message = observed.as_ref().and_then(|container| exit_reason(container.state.as_ref()?));
        return settle((docker, &reference, label, id), Exit { status: *status, message }, (claim, operation)).await;
    }
    let (image, configuration) = prepare.await?;
    let request = match held {
        Some(entry) => entry.request(),
        None => claim.intend(operation, Timestamp::now(), machine.cloned()).await?,
    };
    let local = process.gpus.filter(|_| machine.is_none()).map(gpu_request);
    let mode = Mode::Task(device.or(local.as_ref()));
    let ProcessContainer { mut spec, .. } = ProcessContainer::new((project, daemon), app, (name, process, ProcessSettings::new(app, (name, process))?), (mode, None), image.borrow(), &configuration)?;
    let unique = format!("{}.{}", spec.name, request.simple());
    spec.name.clone_from(&unique);
    spec.identity.clone_from(&unique);
    let missing = || DockerError::Missing { subject: unique.clone() };
    let observed = docker.container(prior.as_ref().map_or(unique.as_str(), |(id, _)| id.as_str())).await?;
    let (id, state) = match observed {
        Some(found) if project.owns(labels(&found)) && labelled(labels(&found), Label::Name) == Some(&unique) && spec.differences(&found)?.is_empty() =>
            (found.id.ok_or_else(missing)?, found.state.ok_or_else(missing)?),
        Some(found) => return Err(DockerError::from(Conflict { name: unique, owner: ConflictOwner::Container(found.id) }).into()),
        None if prior.is_some() && matches!(process.once, Once::Seed { .. }) =>
            return Err(failed(format!("{reference} was started, and its container is gone. Whether it changed the new database is unknown"))),
        None => (docker.create(&spec).await?, ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() }),
    };
    claim.receive(operation, NativeReceipt::Task { container: id.clone(), exit: None }).await?;
    let exit = match state.status {
        Some(ContainerStateStatusEnum::EXITED) => Exit { status: state.exit_code.ok_or_else(missing)?, message: exit_reason(&state) },
        Some(ContainerStateStatusEnum::CREATED) => {
            docker.api().start_container(&id, None).await.map_err(DockerError::from)?;
            docker.wait_exit(&id, None).await?
        }
        Some(ContainerStateStatusEnum::RUNNING) => docker.wait_exit(&id, None).await?,
        status => return Err(failed(format!("{reference} has an unresolved native status {status:?}"))),
    };
    settle((docker, &reference, &unique, &id), exit, (claim, operation)).await
}

async fn settle(
    container @ (docker, reference, _, id): (&Docker, &ProcessReference, &str, &str),
    exit: Exit,
    (claim, operation): (&mut Claim<'_, Deployed>, &OperationId),
) -> Result<(), DeploymentError> {
    let status = exit.status;
    let evidence = NativeReceipt::Task { container: id.to_owned(), exit: Some(status) };
    match exit_message(docker, id, exit).await {
        None if status == 0 => {
            claim.complete(operation, evidence, Timestamp::now()).await?;
            Ok(docker.stop_and_remove(id).await?)
        }
        message => {
            let reason = format!("{reference} exited with status {status}{}", message.iter().format_with("", |message, out| out(&format_args!(" ({message})"))));
            claim
                .update(|state| {
                    state.journal_mut().receive(operation, evidence)?;
                    state.journal_mut().finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now())
                })
                .await?;
            Err(exited(container, status, message.unwrap_or_default()).await.into())
        }
    }
}

// --- [EXITS]

pub(super) fn exit_reason(state: &ContainerState) -> Option<String> {
    (state.oom_killed == Some(true)).then(|| "Docker killed the process after it ran out of memory".to_owned()).or_else(|| state.error.clone().filter(|error| !error.is_empty()))
}

pub(super) async fn exit_message(docker: &Docker, id: &str, Exit { status, message }: Exit) -> Option<String> {
    match (status, message.filter(|message| !message.is_empty())) {
        (0, message) | (_, message @ Some(_)) => message,
        (_, None) => docker.container(id).await.ok().flatten().and_then(|container| exit_reason(container.state.as_ref()?)),
    }
}

pub(super) async fn exited((docker, reference, name, id): (&Docker, &ProcessReference, &str, &str), status: i64, reason: String) -> DockerError {
    let logs = docker.tail_logs(id, 10, 4096, Duration::from(Ready::within()) / 16).await.unwrap_or_default();
    let stderr = [reason.as_str(), logs.trim()].into_iter().filter(|line| !line.is_empty()).join("\n");
    DockerError::Exited { container: name.to_owned(), command: reference.to_string(), status, stderr }
}
