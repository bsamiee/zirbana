use std::error::Report;

use jiff::Timestamp;
use zirbana_docker::{Docker, DockerError};

use crate::DeploymentError;
use crate::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::state::Claim;

// --- [TYPES] ---------------------------------------------------------------------------

enum Evidence {
    Removed,
    Pending(&'static str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SETTLEMENT]

pub(super) async fn settle(claim: &Claim, docker: Option<&Docker>, id: &OperationId) -> Result<Result<OperationOutcome, String>, DeploymentError> {
    let (receipt, outcome) = match evidence(docker, id).await {
        Err(error) => return Ok(Err(Report::new(error).to_string())),
        Ok(Evidence::Pending(reason)) => return Ok(Err(reason.to_owned())),
        Ok(Evidence::Removed) => (NativeReceipt::Removed, OperationOutcome::Applied),
    };
    claim
        .update(|state| {
            state.journal_mut().receive(id, receipt)?;
            state.journal_mut().finish(id, outcome.clone(), Timestamp::now())
        })
        .await?;
    Ok(Ok(outcome))
}

pub(super) const fn recorded(id: &OperationId, entry: &Operation) -> Option<OperationOutcome> {
    match (&id.target, id.action, entry.receipts().last()) {
        (_, OperationAction::Retire, Some(NativeReceipt::Removed))
        | (OperationTarget::Artifact { .. }, OperationAction::Build, Some(NativeReceipt::Artifact { .. }))
        | (OperationTarget::ArtifactReplica { .. }, OperationAction::Adopt, Some(NativeReceipt::Artifact { .. }))
        | (OperationTarget::Process { .. }, OperationAction::Apply | OperationAction::Retain, Some(NativeReceipt::Process { .. }))
        | (OperationTarget::App(_), OperationAction::Apply, Some(NativeReceipt::Workloads { .. }))
        | (OperationTarget::Backup { .. }, OperationAction::Backup, Some(NativeReceipt::Backup { .. }))
        | (OperationTarget::Machine(_), OperationAction::Apply, Some(NativeReceipt::Machine { .. })) => Some(OperationOutcome::Applied),
        _ => None,
    }
}

async fn evidence(docker: Option<&Docker>, id: &OperationId) -> Result<Evidence, DockerError> {
    match (&id.target, id.action) {
        (OperationTarget::Artifact { .. }, OperationAction::Build) => Ok(Evidence::Pending("resume the release build to acquire the immutable image")),
        (OperationTarget::ArtifactReplica { .. }, OperationAction::Adopt) => Ok(Evidence::Pending("resume artifact acquisition on its recorded host to establish the native image identity")),
        (OperationTarget::Container { engine, identity, .. } | OperationTarget::Network { engine, identity, .. }, OperationAction::Retire) => retirement(docker, engine, identity, &id.target).await,
        (OperationTarget::Release, _) => Ok(Evidence::Pending("the release has no recorded completion receipt")),
        (OperationTarget::App(_), _) => Ok(Evidence::Pending("run `apply` to finish the release of this app")),
        (OperationTarget::Process { .. }, _) => Ok(Evidence::Pending("resume process reconciliation for this release to record the selected native container")),
        (OperationTarget::Backup { .. }, _) => Ok(Evidence::Pending("resume backup from its recorded request to confirm or complete the archive")),
        (OperationTarget::Preview { .. }, _) => Ok(Evidence::Pending("resume the named preview operation to establish its result")),
        _ => Ok(Evidence::Pending("resume the recorded action through the operation that owns it")),
    }
}

// --- [EVIDENCE]

async fn retirement(docker: Option<&Docker>, engine: &str, identity: &str, target: &OperationTarget) -> Result<Evidence, DockerError> {
    let Some(docker) = docker else { return Ok(Evidence::Pending("the retirement target's Docker host is unavailable")) };
    match docker.api().info().await?.id.as_deref() {
        Some(observed) if observed == engine => {
            let missing = match target {
                OperationTarget::Container { .. } => docker.container(identity).await?.is_none(),
                OperationTarget::Network { .. } => docker.network(identity).await?.is_none(),
                _ => return Ok(Evidence::Pending("the recorded retirement target is unavailable")),
            };
            Ok(if missing { Evidence::Removed } else { Evidence::Pending("the native resource remains present. Resume its retirement to remove it") })
        }
        _ => Ok(Evidence::Pending("the Docker daemon differs from the recorded retirement target")),
    }
}
