use core::num::NonZero;

use oci_spec::distribution::Reference;
use secrecy::SecretString;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use zirbana_docker::Docker;
use zirbana_postgres::backup::{Snapshot, VerifiedRestore};
use zirbana_postgres::docker::rehearse;

use super::BackupError;
use crate::DeploymentError;
use crate::application::image::registry_client;
use crate::ownership::NAMESPACE;
use crate::services::ServiceTarget;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn portable(snapshot: &Snapshot) -> Result<Reference, BackupError> {
    snapshot.image.parse::<Reference>().ok().filter(|reference| reference.digest().is_some()).ok_or_else(|| BackupError::Image(snapshot.image.clone()))
}

pub(super) async fn capture(target: ServiceTarget<'_>, database: &str) -> Result<(Snapshot, NamedTempFile), DeploymentError> {
    let file = NamedTempFile::new()?;
    let mut archive = tokio::fs::File::from_std(file.reopen()?);
    let snapshot = Box::pin(target.postgres()?.dump(database, &mut archive)).await?;
    archive.flush().await?;
    Ok((snapshot, file))
}

pub(super) async fn restore(docker: &Docker, snapshot: &Snapshot, file: &NamedTempFile, auth: Option<&SecretString>) -> Result<VerifiedRestore, DeploymentError> {
    let platform = docker.daemon().await?.platform;
    let image = match docker.image(&snapshot.image, Some(&platform)).await? {
        Some(found) => found,
        None => {
            let resolved = registry_client(auth)?.inspect(&portable(snapshot)?, None, NonZero::<usize>::MIN).await?;
            docker.acquire(&resolved.image, Some(&platform)).await?
        }
    };
    Ok(Box::pin(rehearse(docker, &NAMESPACE, image.id.as_ref(), snapshot, tokio::fs::File::from_std(file.reopen()?))).await?)
}
