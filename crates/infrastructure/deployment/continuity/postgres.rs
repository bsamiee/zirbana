use oci_spec::distribution::Reference;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use zirbana_docker::{Docker, DockerError};
use zirbana_postgres::backup::{Snapshot, VerifiedRestore};
use zirbana_postgres::docker::rehearse;
use zirbana_registry::{AuthConfig, Client};

use crate::DeploymentError;
use crate::ownership::NAMESPACE;
use crate::services::ServiceTarget;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn portable(snapshot: &Snapshot) -> Result<Reference, DeploymentError> {
    snapshot
        .image
        .parse::<Reference>()
        .ok()
        .filter(|reference| reference.digest().is_some())
        .ok_or_else(|| DockerError::Missing { subject: format!("a portable repository digest of `{}`", snapshot.image) }.into())
}

pub(super) async fn capture(target: ServiceTarget<'_>, database: &str) -> Result<(Snapshot, NamedTempFile), DeploymentError> {
    let file = NamedTempFile::new()?;
    let mut archive = tokio::fs::File::from_std(file.reopen()?);
    let snapshot = Box::pin(target.postgres()?.dump(database, &mut archive)).await?;
    archive.flush().await?;
    Ok((snapshot, file))
}

pub(super) async fn restore(docker: &Docker, snapshot: &Snapshot, file: &NamedTempFile, credentials: AuthConfig) -> Result<VerifiedRestore, DeploymentError> {
    let platform = docker.daemon().await?.platform;
    let image = match docker.image(&snapshot.image, Some(&platform)).await? {
        Some(found) => found,
        None => {
            let resolved = Client::new(credentials)?.inspect(&portable(snapshot)?).await?;
            docker.acquire(&resolved.image, Some(&platform)).await?
        }
    };
    Ok(Box::pin(rehearse(docker, &NAMESPACE, image.id.as_ref(), snapshot, tokio::fs::File::from_std(file.reopen()?))).await?)
}
