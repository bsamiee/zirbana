use core::borrow::Borrow;
use core::time::Duration;

use bollard::models::{ContainerState, ContainerStateStatusEnum, DeviceRequest};
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Process, Ready};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::{is_running, labels, name_of};
use zirbana_docker::{Conflict, ConflictOwner, Daemon, Docker, DockerError, Label, Project};
use zirbana_provisioning::execution::Outputs;

use super::configuration::Configuration;
use super::container::{Mode, ProcessContainer, ProcessSettings};
use super::image::Runnable;
use crate::DeploymentError;
use crate::journal::{NativeReceipt, Operation, OperationId, OperationOutcome};
use crate::ownership::labelled;
use crate::state::Claim;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Dispatched {
    pub reference: ProcessReference,
    pub name: String,
    pub id: String,
    state: ContainerState,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn run<I: Borrow<Runnable>>(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    app: &App,
    (name, process): (&Name, &Process),
    prepare: impl Future<Output = Result<(I, Configuration), DeploymentError>>,
    (device, machine): (Option<&DeviceRequest>, Option<&Id<{ Kind::Machine }>>),
    operation: &OperationId,
    claim: &Claim,
) -> Result<(), DeploymentError> {
    let failed = |reason| DeploymentError::Unsupported { target: app.id.name().clone(), reason };
    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
    let recorded = claim.state();
    let held = recorded.journal().get(operation);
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
        let cause = observed.as_ref().and_then(|container| Exit::from(container.state.as_ref()?).cause);
        return settle((docker, &reference, label, id), Exit { status: *status, cause }, (claim, operation)).await;
    }
    let (image, configuration) = prepare.await?;
    let request = match held {
        Some(entry) => entry.request(),
        None => claim.intend(operation, Timestamp::now(), machine.cloned()).await?,
    };
    let prior = prior.map(|(id, _)| id);
    let dispatched = dispatch((docker, daemon, project), app, (name, process, device), (image.borrow(), &configuration), (request, prior)).await?;
    claim.receive(operation, NativeReceipt::Task { container: dispatched.id.clone(), exit: None }).await?;
    let exit = dispatched.exit(docker).await?;
    settle((docker, &reference, &dispatched.name, &dispatched.id), exit, (claim, operation)).await
}

pub(crate) async fn dispatch(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    app: &App,
    (name, process, device): (&Name, &Process, Option<&DeviceRequest>),
    (image, configuration): (&Runnable, &Configuration),
    (request, prior): (Uuid, Option<String>),
) -> Result<Dispatched, DeploymentError> {
    let failed = |reason| DeploymentError::Unsupported { target: app.id.name().clone(), reason };
    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
    let settings = ProcessSettings::new(app, (name, process))?;
    let ProcessContainer { mut spec, .. } = ProcessContainer::new((project, daemon), app, (name, process, settings), (Mode::Task(device), None, 1), image, configuration)?;
    let unique = format!("{}.{}", spec.name, request.simple());
    spec.name.clone_from(&unique);
    spec.identity.clone_from(&unique);
    let missing = || DockerError::Missing { subject: unique.clone() };
    let observed = docker.container(prior.as_deref().unwrap_or(&unique)).await?;
    let (id, state) = match observed {
        Some(found) if project.owns(labels(&found)) && labelled(labels(&found), Label::Name) == Some(&unique) && spec.differences(&found)?.is_empty() =>
            (found.id.ok_or_else(missing)?, found.state.ok_or_else(missing)?),
        Some(found) => return Err(DockerError::from(Conflict { name: unique, owner: ConflictOwner::Container(found.id) }).into()),
        None if prior.is_some() => return Err(failed(format!("{reference} was dispatched, and its container is gone. Its effects are unknown"))),
        None => (docker.create(&spec).await?, ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() }),
    };
    Ok(Dispatched { reference, name: unique, id, state })
}

impl Dispatched {
    pub(crate) async fn exit(&self, docker: &Docker) -> Result<Exit, DeploymentError> {
        let Self { reference, id, state, .. } = self;
        match state.status {
            Some(ContainerStateStatusEnum::EXITED) => Ok(state.into()),
            Some(ContainerStateStatusEnum::CREATED) => {
                docker.api().start_container(id, None).await.map_err(DockerError::from)?;
                Ok(docker.wait_exit(id, None).await?)
            }
            Some(ContainerStateStatusEnum::RUNNING) => Ok(docker.wait_exit(id, None).await?),
            status => Err(DeploymentError::Unsupported { target: reference.app.name().clone(), reason: format!("{reference} has an unresolved native status {status:?}") }),
        }
    }
}

pub(crate) async fn settle_interrupted(docker: &Docker, claim: &Claim, app: Option<&Name>, waits: bool) -> Result<(), DeploymentError> {
    let state = claim.state();
    let of_app = |address: &Address| matches!(address.segments(), [Segment::App(held), Segment::Process(_)] if app.is_none_or(|app| app == held));
    let interrupted = state.records.iter().filter(|(address, _)| of_app(address)).filter_map(|(address, record)| Some((address, record.open()?.receipt.as_ref()?.as_str()?)));
    for (address, container) in interrupted {
        let outcome = match docker.container(container).await? {
            None => Err("its container is gone".to_owned()),
            Some(held) if is_running(&held) && !waits => Err("its session ended first".to_owned()),
            Some(_) => match docker.wait_exit(container, None).await? {
                Exit { status: 0, cause: None } => Ok(Outputs::default()),
                Exit { status, .. } => Err(format!("it exited with status {status}")),
            },
        };
        let settling = claim.update(|draft| Ok::<_, DeploymentError>(draft.records.get_mut(address).map(|record| record.settle(outcome))));
        settling.await?;
    }
    Ok(())
}

pub(crate) async fn finish_earlier(docker: &Docker, reference: &ProcessReference, (id, held): (&OperationId, &Operation), claim: &Claim) -> Result<(), DeploymentError> {
    let dispatched = held.receipts().iter().rev().find_map(|receipt| if let NativeReceipt::Task { container, .. } = receipt { Some(container) } else { None });
    let Some(container) = dispatched else { return Ok(()) };
    let observed = docker.container(container).await?.ok_or_else(|| {
        let reason = format!("{id} was dispatched, and its container is gone. Its effects are unknown, and `state repair` records that");
        DeploymentError::Unsupported { target: reference.app.name().clone(), reason }
    })?;
    let exit = docker.wait_exit(container, None).await?;
    let settled = settle((docker, reference, name_of(&observed).unwrap_or(container), container), exit, (claim, id)).await;
    DeploymentError::contained(settled)?.unwrap_or_else(|error| tracing::warn!(%id, %error, "the replaced release's task failed"));
    Ok(())
}

async fn settle(container @ (docker, reference, _, id): (&Docker, &ProcessReference, &str, &str), exit: Exit, (claim, operation): (&Claim, &OperationId)) -> Result<(), DeploymentError> {
    let evidence = NativeReceipt::Task { container: id.to_owned(), exit: Some(exit.status) };
    match &exit {
        Exit { status: 0, cause: None } => {
            claim.complete(operation, evidence, Timestamp::now()).await?;
            Ok(docker.stop_and_remove(id).await?)
        }
        Exit { status, cause } => {
            let reason = format!("{reference} exited with status {status}{}", cause.iter().format_with("", |cause, out| out(&format_args!(" ({cause})"))));
            claim
                .update(|state| {
                    state.journal_mut().receive(operation, evidence)?;
                    state.journal_mut().finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now())
                })
                .await?;
            Err(exited(container, exit).await.into())
        }
    }
}

pub(crate) async fn exited((docker, reference, name, id): (&Docker, &ProcessReference, &str, &str), Exit { status, cause }: Exit) -> DockerError {
    let logs = docker.tail_logs(id, 10, 4096, Duration::from(Ready::within()) / 16).await.unwrap_or_default();
    let stderr = cause.map(|cause| cause.to_string()).into_iter().chain([logs]).filter(|line| !line.is_empty()).join("\n");
    DockerError::Exited { container: name.to_owned(), command: reference.to_string(), status, stderr }
}
