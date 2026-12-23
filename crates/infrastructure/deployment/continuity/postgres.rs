use core::net::{Ipv4Addr, SocketAddr};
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
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::catalog::postgres::PORT;
use zirbana_postgres::backup::{self, DIRECTORY, Snapshot};
use zirbana_postgres::configuration::SettingsError;
use zirbana_postgres::{Endpoints, PostgresError};
use zirbana_ssh::forwarding::Forward;
use zirbana_state::record::{Instance, draw};

use super::{BackupError, Database, remaining};
use crate::continuity::Recovery;
use crate::services::postgres::tools::{HelperMode, WORKING_DIRECTORY, with_helper, with_restoration};
use crate::shares::{container, postgres_admin, postgres_port};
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

pub(crate) async fn capture(
    docker: &Docker,
    project: &Project,
    database: &Database,
    record: &Instance,
    remote: Option<&zirbana_ssh::Client>,
    deadline: Option<Instant>,
) -> Result<(Metadata, NamedTempFile), DeploymentError> {
    let remote_port = postgres_port(record, &database.instance, PORT)?;
    let expected = record.system_identifier.ok_or_else(|| PlanError::Unrecorded { instance: database.instance.clone() })?;
    let administrator = postgres_admin(record, &database.instance)?;
    let container = container(project, &database.instance, None)?;
    let docker_image = docker.api().inspect_container(&container, None).await.map_err(DriverError::from)?.image.ok_or(BackupError::Image(container))?;
    let image = docker.api().inspect_image(&docker_image, None::<InspectImageOptions>).await.map_err(DriverError::from)?;
    let image = image.repo_digests.into_iter().flatten().find(|value| portable_reference(value).is_ok()).unwrap_or(docker_image);
    let file = NamedTempFile::new()?;
    let forward =
        futures::future::OptionFuture::from(remote.map(|connection| connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, remote_port.get())).into())))
            .await
            .transpose()?;
    let port = forward.as_ref().map_or(remote_port, Forward::port);
    let captured = with_helper(docker, project, &database.instance, HelperMode::Client(remaining(deadline)), async |helper| {
        let name = database.name.as_str();
        let session = helper.administrator(database.instance.as_ref(), name, administrator);
        let captured = Snapshot::hold(Endpoints { server: port, password: administrator, .. }, name, async |snapshot| {
            let mismatch = || SettingsError::ClusterMismatch { server: database.instance.to_string(), expected, found: snapshot.system };
            (snapshot.system == expected).then_some(()).ok_or_else(|| PostgresError::from(mismatch()))?;
            snapshot.dump(session).await?;
            Ok::<_, DriverError>(snapshot.captured)
        })
        .await?;
        let mut target = tokio::fs::File::from_std(file.reopen()?);
        docker.download_archive(helper.id, &format!("{WORKING_DIRECTORY}/{DIRECTORY}"), &mut target).await?;
        target.flush().await?;
        Ok(captured)
    })
    .await;
    let closed = futures::future::OptionFuture::from(forward.map(Forward::close)).await.transpose().map_err(DeploymentError::from);
    let captured = DeploymentError::cleaned(captured.map_err(DeploymentError::from), closed.map(drop))?;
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
            let resolved = crate::plan::pulls([&reference], auth, NonZero::<usize>::MIN).await?.remove(&reference).ok_or_else(|| DockerError::Missing { subject: image.clone() })?;
            docker.acquire(&resolved, Some(&platform)).await?
        }
    };
    let password = draw(Generated::Password, &mut UnwrapErr(SysRng));
    with_restoration(docker, acquired.id.as_ref(), &password, remaining(deadline), async |helper| {
        let file = tokio::fs::File::from_std(file.reopen()?);
        docker.upload_archive(helper.id, WORKING_DIRECTORY, file).await?;
        let restored = backup::restore(helper.administrator("127.0.0.1", "postgres", &password), &database.name).await?;
        Ok(Recovery { instance: database.instance.clone(), database: database.name.clone(), captured: metadata.captured, source_system: metadata.source_system, restored })
    })
    .await
    .map_err(DeploymentError::from)
}
