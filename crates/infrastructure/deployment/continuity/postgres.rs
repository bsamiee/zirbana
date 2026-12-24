use core::num::NonZero;
use std::time::Instant;

use bollard::query_parameters::InspectImageOptions;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use zirbana_docker::Docker;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::PORT;
use zirbana_postgres::backup::{self, DIRECTORY, Snapshot};
use zirbana_postgres::{Endpoints, PostgresError};

use super::{BackupError, Database, Recovery};
use crate::application::image::registry_client;
use crate::containers::with_loopback;
use crate::record::draw;
use crate::services::ServiceTarget;
use crate::services::postgres::tools::{HelperMode, WORKING_DIRECTORY, with_helper, with_restoration};
use crate::{DeploymentError, DriverError};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Metadata {
    captured: Timestamp,
    source_system: u64,
    image: String,
}

impl Metadata {
    pub(super) fn portable(&self) -> Result<(), BackupError> { portable_reference(&self.image).map(drop) }
}

fn portable_reference(image: &str) -> Result<Reference, BackupError> {
    image.parse::<Reference>().ok().filter(|reference| reference.digest().is_some()).ok_or_else(|| BackupError::Image(image.to_owned()))
}

pub(crate) async fn capture(target: ServiceTarget<'_>, database: &str, deadline: Option<Instant>) -> Result<(Metadata, NamedTempFile), DeploymentError> {
    let ServiceTarget { docker, stored, .. } = target;
    let expected = stored.instance.system_identifier.ok_or_else(|| PlanError::unrecorded(stored.name))?;
    let password = stored.secret(Generated::Password)?;
    let container = target.container(None)?;
    let held = docker.api().inspect_container(&container, None).await.map_err(DriverError::from)?.image.ok_or(BackupError::Image(container))?;
    let image = docker.api().inspect_image(&held, None::<InspectImageOptions>).await.map_err(DriverError::from)?;
    let image = image.repo_digests.into_iter().flatten().find(|value| portable_reference(value).is_ok()).unwrap_or(held);
    let file = NamedTempFile::new()?;
    let captured = Box::pin(with_loopback(docker, stored.port(PORT)?, async |port| {
        let dumping = with_helper(target, HelperMode::Client(deadline.map(Into::into)), async |helper| {
            let session = helper.administrator("127.0.0.1", database, password);
            let captured = Snapshot::hold(Endpoints { server: port, password, .. }, database, async |snapshot| {
                (snapshot.system == expected).ok_or_else(|| PostgresError::Refused {
                    subject: format!("server `{}`", stored.name),
                    reason: format!("is cluster {} in place of the recorded cluster {expected}", snapshot.system),
                })?;
                snapshot.dump(session).await?;
                Ok::<_, DriverError>(snapshot.captured)
            })
            .await?;
            let mut archive = tokio::fs::File::from_std(file.reopen()?);
            docker.download_archive(helper.id, &format!("{WORKING_DIRECTORY}/{DIRECTORY}"), &mut archive).await?;
            archive.flush().await?;
            Ok(captured)
        });
        Box::pin(dumping).await
    }))
    .await?;
    Ok((Metadata { captured, source_system: expected, image }, file))
}

pub(crate) async fn restore(
    docker: &Docker,
    database: &Database,
    metadata: &Metadata,
    file: &NamedTempFile,
    deadline: Option<Instant>,
    auth: Option<&SecretString>,
) -> Result<Recovery, DeploymentError> {
    let image = &metadata.image;
    let platform = docker.daemon().await?.platform;
    let acquired = match docker.image(image, Some(&platform)).await? {
        Some(found) => found,
        None => {
            let reference = portable_reference(image)?;
            let resolved = registry_client(auth)?.inspect(&reference, None, NonZero::<usize>::MIN).await?;
            docker.acquire(&resolved.image, Some(&platform)).await?
        }
    };
    let password = draw(Generated::Password, &mut UnwrapErr(SysRng));
    with_restoration(docker, acquired.id.as_ref(), &password, deadline.map(Into::into), async |helper| {
        let file = tokio::fs::File::from_std(file.reopen()?);
        docker.upload_archive(helper.id, WORKING_DIRECTORY, file).await?;
        let restored = backup::restore(helper.administrator("127.0.0.1", "postgres", &password), &database.name).await?;
        Ok(Recovery {
            instance: database.instance.clone(),
            database: database.name.clone(),
            captured: metadata.captured,
            source_system: metadata.source_system,
            archive: None,
            machine: None,
            restored,
        })
    })
    .await
    .map_err(DeploymentError::from)
}
