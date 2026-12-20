use core::num::NonZero;
use std::io;
use core::net::{Ipv4Addr, SocketAddr};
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
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::project::Project;
use zirbana_document::secret::Generated;
use zirbana_document::catalog::postgres::PORT;
use zirbana_image::acquisition::observe_image;
use zirbana_image::ImageError;
use zirbana_plan::PlanError;
use zirbana_shares::error::ShareFailure;
use zirbana_shares::postgres::recovery::{INVENTORY, Restored, Snapshot};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::forward::Forward;
use zirbana_state::record::{Instance, draw};

use super::{BackupError, Database, remaining};
use crate::shares::{container, postgres_admin, postgres_port};
use crate::structure::{HelperMode, with_helper, with_restoration};
use crate::{DeploymentError, DriverError};
use crate::continuity::Recovery;

const DIRECTORY: &str = "/tmp/zirbana-postgres-snapshot";
const DUMP: &str = "/tmp/zirbana-postgres-snapshot/database.dump";
const EVIDENCE: &str = "/tmp/zirbana-postgres-snapshot/inventory";
const ROLES: &str = "/tmp/zirbana-postgres-snapshot/roles.sql";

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
    remote: Option<&Connection>,
    deadline: Option<Instant>,
) -> Result<(Metadata, NamedTempFile), DeploymentError> {
    let remote_port = postgres_port(record, &database.instance, PORT)?;
    let expected = record.system_identifier.ok_or_else(|| PlanError::Unrecorded { instance: database.instance.clone() })?;
    let administrator = postgres_admin(record, &database.instance)?;
    let container = container(project, &database.instance, None)?;
    let docker_image = docker.inspect_container(&container, None).await.map_err(DriverError::from)?.image.ok_or(BackupError::Image(container))?;
    let image = docker.inspect_image(&docker_image, None::<InspectImageOptions>).await.map_err(DriverError::from)?;
    let image = image.repo_digests.into_iter().flatten().find(|value| portable_reference(value).is_ok()).unwrap_or(docker_image);
    let file = NamedTempFile::new()?;
    let forward = futures::future::OptionFuture::from(remote.map(|connection| connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, remote_port.get())).into()))).await.transpose()?;
    let port = forward.as_ref().map_or(remote_port, Forward::port);
    let captured = with_helper(docker, project, &database.instance, HelperMode::Client, remaining(deadline), async |helper| {
        let name = database.name.as_str();
        let client = helper.postgres(database.instance.as_ref(), name, administrator);
        client.run("mkdir", &["-m", "700", DIRECTORY]).await?;
        let captured = Snapshot::read(port, administrator, name, async |snapshot| {
            (snapshot.system == expected).then_some(()).ok_or_else(|| ShareFailure::ClusterMismatch { server: database.instance.to_string(), expected, found: snapshot.system })?;
            client.run("pg_dump", &["--format=custom", "--snapshot", snapshot.identity, "--file", DUMP]).await?;
            client.psql(INVENTORY.as_bytes(), &["-v", &format!("snapshot={}", snapshot.identity), "-o", EVIDENCE]).await?;
            client
                .psql(
                    b"SELECT pg_catalog.format('CREATE ROLE %I NOLOGIN;', rolname)
                 FROM pg_catalog.pg_roles
                 WHERE rolname <> current_user AND NOT pg_catalog.starts_with(rolname, 'pg_')
                 ORDER BY rolname",
                    &["-o", ROLES],
                )
                .await?;
            Ok::<_, DriverError>(snapshot.captured)
        })
        .await?;
        let mut target = tokio::fs::File::from_std(file.reopen()?);
        docker.download_archive(helper.id, DIRECTORY, &mut target).await?;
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
    let platform = observe_daemon(docker).await?.platform;
    let acquired = match observe_image(docker, image, Some(&platform)).await? {
        Some(found) => found,
        None => {
            let reference = portable_reference(image)?;
            let resolved = crate::plan::pulls([&reference], auth, NonZero::<usize>::MIN)
                .await?
                .remove(&reference)
                .ok_or_else(|| ImageError::Unanswered { subject: image.clone() })?;
            resolved.acquire_for(docker, &platform).await?
        }
    };
    let password = draw(Generated::Password, &mut UnwrapErr(SysRng));
    with_restoration(docker, acquired.id.as_ref(), &password, remaining(deadline), async |helper| {
        let file = tokio::fs::File::from_std(file.reopen()?);
        docker.upload_archive(helper.id, "/tmp", file).await?;
        let evidence = zirbana_docker::archive::read(docker, helper.id, EVIDENCE).await?.ok_or_else(|| io::Error::other("the PostgreSQL archive has no snapshot inventory"))?;
        let host = Ipv4Addr::LOCALHOST.to_string();
        let maintenance = helper.postgres(&host, "postgres", &password);
        maintenance.psql(&[], &["-f", ROLES]).await?;
        maintenance.run("pg_restore", &["--dbname=postgres", "--create", "--no-owner", "--no-privileges", "--no-tablespaces", "--exit-on-error", DUMP]).await?;
        let client = helper.postgres(&host, &database.name, &password);
        let catalog = client.psql(INVENTORY.as_bytes(), &[]).await?;
        match Restored::compare(&evidence, &catalog) {
            Ok(restored) => {
                client.run("pg_amcheck", &["--install-missing", "--heapallindexed", "--checkunique"]).await?;
                Ok(Ok(Recovery {
                    instance: database.instance.clone(),
                    database: database.name.clone(),
                    captured: metadata.captured,
                    source_system: metadata.source_system,
                    restored,
                }))
            }
            Err(failures) => Ok(Err(failures)),
        }
    })
    .await?
    .map_err(DeploymentError::from)
}
