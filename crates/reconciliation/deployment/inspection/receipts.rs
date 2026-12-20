use core::num::NonZero;
use std::error::Report;

use bollard::models::ContainerStateStatusEnum;
use jiff::Timestamp;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::DockerError;
use zirbana_docker::project::{Label, Project, belongs, labelled};
use zirbana_docker::rollout::{gone, inspect_container};
use zirbana_document::identity::{Id, Kind, ProcessReference};
use zirbana_document::names::Name;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};

use crate::DeploymentError;
use crate::application::process::process_name;

enum Evidence {
    Removed,
    Exited { container: String, code: i64, message: Option<String> },
    Pending(&'static str),
}

// --- [SETTLEMENT] ----------------------------------------------------------------------

pub(super) async fn settle(
    project: &Project,
    claim: &mut Claim<'_>,
    docker: Option<&Docker>,
    id: &OperationId,
    entry: &Operation,
) -> Result<Result<OperationOutcome, String>, DeploymentError> {
    let (receipt, outcome) = match evidence(project, claim.state(), docker, id, entry).await {
        Err(error) => return Ok(Err(Report::new(error).to_string())),
        Ok(Evidence::Pending(reason)) => return Ok(Err(reason.to_owned())),
        Ok(Evidence::Removed) => (NativeReceipt::Removed, OperationOutcome::Applied),
        Ok(Evidence::Exited { container, code, message }) => (NativeReceipt::Task { container, exit: Some(code) }, exit_outcome(code, message.as_deref())),
    };
    claim.update(|state| {
        state.journal_mut().receive(id, receipt)?;
        state.journal_mut().finish(id, outcome.clone(), Timestamp::now())
    }).await?;
    Ok(Ok(outcome))
}

pub(super) fn recorded(state: &Snapshot, id: &OperationId, entry: &Operation) -> Option<OperationOutcome> {
    match (&id.target, id.action, entry.receipts().last()) {
        (_, OperationAction::Retire, Some(NativeReceipt::Removed))
        | (OperationTarget::Artifact { .. }, OperationAction::Build, Some(NativeReceipt::Artifact { .. }))
        | (OperationTarget::ArtifactReplica { .. }, OperationAction::Adopt, Some(NativeReceipt::Artifact { .. }))
        | (OperationTarget::Process { .. }, OperationAction::Apply | OperationAction::Retain, Some(NativeReceipt::Process { .. }))
        | (OperationTarget::Backup { .. }, OperationAction::Backup, Some(NativeReceipt::Backup { .. }))
        | (OperationTarget::Machine(_), OperationAction::Apply | OperationAction::PowerOff | OperationAction::PowerOn | OperationAction::Resize, Some(NativeReceipt::Machine { action: None, .. })) =>
            Some(OperationOutcome::Applied),
        (OperationTarget::Task { .. } | OperationTarget::Seed { .. }, OperationAction::Run, Some(NativeReceipt::Task { exit: Some(code), .. })) if *code != 0 => Some(exit_outcome(*code, None)),
        (OperationTarget::Machine(machine), OperationAction::Adopt, Some(NativeReceipt::Machine { identity, action: None })) => {
            let name = machine.name();
            let retained = match state.servers.get(name) {
                Some(allocation) => allocation.operation.as_ref() == Some(id) && allocation.immutable_id.as_ref() == Some(identity),
                None => state.hosts.get(name) == Some(identity),
            };
            retained.then_some(OperationOutcome::Applied)
        }
        _ => None,
    }
}

fn exit_outcome(code: i64, message: Option<&str>) -> OperationOutcome {
    match (code, message.filter(|message| !message.is_empty())) {
        (0, None) => OperationOutcome::Applied,
        (code, None) => OperationOutcome::Rejected { reason: format!("the native task exited with status {code}") },
        (code, Some(message)) => OperationOutcome::Rejected { reason: format!("the native task exited with status {code} ({message})") },
    }
}

async fn evidence(project: &Project, state: &Snapshot, docker: Option<&Docker>, id: &OperationId, entry: &Operation) -> Result<Evidence, DockerError> {
    match (&id.target, id.action) {
        (OperationTarget::Artifact { .. }, OperationAction::Build) => Ok(Evidence::Pending("resume the release build to acquire the immutable image")),
        (OperationTarget::ArtifactReplica { .. }, OperationAction::Adopt) => Ok(Evidence::Pending("resume artifact acquisition on its recorded host to establish the native image identity")),
        (OperationTarget::Task { app, process, replica }, OperationAction::Run) => task(project, state, docker, id, entry, (app, process, *replica)).await,
        (OperationTarget::Seed { app, process, .. }, OperationAction::Run) => task(project, state, docker, id, entry, (app, process, None)).await,
        (OperationTarget::Container { engine, identity, .. } | OperationTarget::Network { engine, identity, .. }, OperationAction::Retire) => retirement(docker, engine, identity, &id.target).await,
        (OperationTarget::Machine(_), OperationAction::Create) => Ok(Evidence::Pending("the recorded provider operation or first boot is unresolved")),
        (OperationTarget::Machine(_), OperationAction::Adopt) => Ok(Evidence::Pending("resume adoption for the recorded machine")),
        (OperationTarget::Release, _) => Ok(Evidence::Pending("the release has no recorded completion receipt")),
        (OperationTarget::Process { .. }, _) => Ok(Evidence::Pending("resume process reconciliation for this release to record the selected native container")),
        (OperationTarget::Backup { .. }, _) => Ok(Evidence::Pending("resume backup from its recorded request to confirm or complete the archive")),
        (OperationTarget::Preview { .. }, _) => Ok(Evidence::Pending("resume the named preview operation to establish its result")),
        _ => Ok(Evidence::Pending("resume the recorded action through the operation that owns it")),
    }
}

// --- [NATIVE EVIDENCE] ------------------------------------------------------------------

async fn task(
    project: &Project,
    state: &Snapshot,
    docker: Option<&Docker>,
    id: &OperationId,
    entry: &Operation,
    (app, process, replica): (&Id<{ Kind::App }>, &Name, Option<NonZero<usize>>),
) -> Result<Evidence, DockerError> {
    let Some(docker) = docker else { return Ok(Evidence::Pending("the task's recorded Docker host is unavailable")) };
    let name = format!("{}.{}", process_name(project, app.name(), process, replica), entry.request().simple());
    let expected = entry.receipts().last().and_then(|receipt| match receipt {
        NativeReceipt::Task { container, .. } => Some(container.as_str()),
        _ => None,
    });
    let Some(container) = inspect_container(docker, expected.unwrap_or(&name)).await? else {
        return Ok(Evidence::Pending("the recorded task has no visible native container"));
    };
    let labels = container.config.as_ref().and_then(|config| config.labels.as_ref());
    let reference = ProcessReference { app: app.clone(), process: process.clone() }.hostname().to_string();
    let matches_owner = belongs(labels, project) && labelled(labels, Label::Name) == Some(name.as_str()) && labelled(labels, Label::Application) == Some(reference.as_str());
    let final_image = container.image.as_deref();
    let at = entry.machine().map(Id::name);
    let is_seed = matches!(id.target, OperationTarget::Seed { .. });
    let matches_image = |image: &Operation| image.receipts().iter().any(|receipt| matches!(receipt, NativeReceipt::Artifact { digest } if Some(digest.as_ref()) == final_image));
    let matches_revision = |entries: &[(OperationId, Operation)]| {
        let mut replicas = entries.iter().filter(|(key, _)| matches!(&key.target, OperationTarget::ArtifactReplica { app: owner, at: machine, .. } if owner == app && Some(machine) == at)).peekable();
        match replicas.peek() {
            Some(_) => replicas.any(|(_, image)| matches_image(image)),
            None => entries.iter().filter(|(key, _)| matches!(&key.target, OperationTarget::Artifact { app: owner, .. } if owner == app)).any(|(_, image)| matches_image(image)),
        }
    };
    let artifact = state
        .journal()
        .releases()
        .filter(|(revision, _)| *revision == id.revision || (is_seed && revision.at >= id.revision.at))
        .any(|(_, entries)| matches_revision(entries));
    match (matches_owner, expected, container.id, artifact, container.state) {
        (true, expected, Some(container), artifact, Some(status)) if expected.map_or(artifact, |expected| expected == container) => match (status.status, status.exit_code) {
            (Some(ContainerStateStatusEnum::EXITED), Some(code)) => {
                let message = (status.oom_killed == Some(true))
                    .then(|| "Docker killed the process after it ran out of memory".to_owned())
                    .or_else(|| status.error.filter(|error| !error.is_empty()));
                Ok(Evidence::Exited { container, code, message })
            }
            _ => Ok(Evidence::Pending("the native task has no final exit status")),
        },
        _ => Ok(Evidence::Pending("the native container does not match the recorded task and artifact")),
    }
}

async fn retirement(docker: Option<&Docker>, engine: &str, identity: &str, target: &OperationTarget) -> Result<Evidence, DockerError> {
    let Some(docker) = docker else { return Ok(Evidence::Pending("the retirement target's Docker host is unavailable")) };
    match docker.info().await?.id.as_deref() {
        Some(observed) if observed == engine => {
            let missing = match target {
                OperationTarget::Container { .. } => inspect_container(docker, identity).await?.is_none(),
                OperationTarget::Network { .. } => gone(docker.inspect_network(identity, None).await)?.is_none(),
                _ => return Ok(Evidence::Pending("the recorded retirement target is unavailable")),
            };
            Ok(if missing { Evidence::Removed } else { Evidence::Pending("the native resource remains present. Resume its retirement to remove it") })
        }
        _ => Ok(Evidence::Pending("the Docker daemon differs from the recorded retirement target")),
    }
}
