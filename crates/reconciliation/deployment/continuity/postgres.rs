use core::time::Duration;
use std::io;
use std::net::Ipv4Addr;
use std::time::Instant;

use bollard::body_try_stream;
use bollard::models::ExecConfig;
use bollard::query_parameters::{CreateImageOptions, DownloadFromContainerOptions, InspectImageOptions, UploadToContainerOptions};
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::io::{AsyncWriteExt, copy};
use tokio_util::io::{ReaderStream, StreamReader};
use zirbana_docker::archive::written;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::Project;
use zirbana_docker::rollout::gone;
use zirbana_document::secret::Generated;
use zirbana_document::catalog::postgres::{PORT, USER};
use zirbana_plan::error::PlanError;
use zirbana_shares::postgres::MAINTENANCE;
use zirbana_shares::postgres::recovery::{INVENTORY, Restored, Snapshot};
use zirbana_ssh::connection::Connection;
use zirbana_state::record::{Instance, draw};

use super::{BackupError, Database, remaining};
use crate::shares::{container, postgres_admin, postgres_port};
use crate::structure::{HelperMode, with_helper, with_restoration};
use crate::error::{DeploymentError, DriverError};
use crate::continuity::Recovery;

const DIRECTORY: &str = "/tmp/zirbana-postgres-snapshot";
const DUMP: &str = "/tmp/zirbana-postgres-snapshot/database.dump";
const EVIDENCE: &str = "/tmp/zirbana-postgres-snapshot/inventory";
const ROLES: &str = "/tmp/zirbana-postgres-snapshot/roles.sql";
const QUERY: &str = "/tmp/zirbana-postgres-inventory.sql";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Metadata {
    captured: Timestamp,
    source_system: u64,
    image: String,
}

impl Metadata {
    pub(super) fn portable(&self) -> Result<(), BackupError> {
        self.image.parse::<Reference>().is_ok_and(|reference| reference.digest().is_some()).then_some(()).ok_or_else(|| BackupError::Image(self.image.clone()))
    }
}

pub(crate) async fn capture(
    docker: &Docker,
    project: &Project,
    database: &Database,
    record: &Instance,
    remote: Option<&Connection>,
    deadline: Option<Instant>,
) -> Result<(Metadata, NamedTempFile), DeploymentError> {
    let port = postgres_port(record, &database.instance, PORT)?;
    let forward = futures::future::OptionFuture::from(remote.map(|connection| connection.listen((Ipv4Addr::LOCALHOST, port.get()).into()))).await.transpose()?;
    let port = forward.as_ref().map(zirbana_ssh::forward::LocalForward::port).unwrap_or(port);
    let file = NamedTempFile::new()?;
    let expected = record.system_identifier.ok_or_else(|| PlanError::Unrecorded { instance: database.instance.clone() })?;
    let administrator = postgres_admin(record, &database.instance)?;
    let container = container(project, &database.instance, None)?;
    let docker_image = docker.inspect_container(&container, None).await.map_err(DriverError::from)?.image.ok_or(BackupError::Image(container))?;
    let image = docker.inspect_image(&docker_image, None::<InspectImageOptions>).await.map_err(DriverError::from)?;
    let image = image.repo_digests.into_iter().flatten().find(|value| value.parse::<Reference>().is_ok_and(|reference| reference.digest().is_some())).unwrap_or(docker_image);
    let captured = with_helper(docker, project, &database.instance, HelperMode::Client, remaining(deadline), async |helper| {
        let client = Client { docker, helper, host: database.instance.as_ref(), password: administrator };
        let name = database.name.as_str();
        client.run(name, ["mkdir", "-m", "700", DIRECTORY]).await?;
        written(docker, helper, QUERY, USER, INVENTORY.as_bytes()).await?;
        let captured = Snapshot::read(port, administrator, name, async |snapshot| {
            (snapshot.system == expected).then_some(()).ok_or_else(|| io::Error::other(format!("{} belongs to PostgreSQL cluster {}, expected {expected}", database, snapshot.system)))?;
            client.run(name, ["pg_dump", "--format=custom", "--snapshot", snapshot.identity, "--file", DUMP]).await?;
            client.psql(name, ["-v", &format!("snapshot={}", snapshot.identity), "-o", EVIDENCE, "-f", QUERY]).await?;
            client
                .psql(
                    name,
                    [
                        "-o",
                        ROLES,
                        "-c",
                        "SELECT pg_catalog.format('CREATE ROLE %I NOLOGIN;', rolname)
                 FROM pg_catalog.pg_roles
                 WHERE rolname <> current_user AND NOT pg_catalog.starts_with(rolname, 'pg_')
                 ORDER BY rolname",
                    ],
                )
                .await?;
            Ok::<_, DriverError>(snapshot.captured)
        })
        .await?;
        let options = DownloadFromContainerOptions { path: DIRECTORY.to_owned() };
        let mut input = StreamReader::new(docker.download_from_container(helper, Some(options)).map_err(io::Error::other));
        let mut target = tokio::fs::File::from_std(file.reopen()?);
        copy(&mut input, &mut target).await?;
        target.flush().await?;
        Ok(captured)
    })
    .await;
    let closed = futures::future::OptionFuture::from(forward.map(|forward| forward.close())).await.transpose();
    let captured = captured?;
    closed?;
    Ok((Metadata { captured, source_system: expected, image }, file))
}

pub(crate) async fn restore(docker: &Docker, database: &Database, metadata: &Metadata, file: &NamedTempFile, lifespan: Duration) -> Result<Recovery, DriverError> {
    let image = &metadata.image;
    match gone(docker.inspect_image(image, None::<InspectImageOptions>).await)? {
        Some(_) => (),
        None => {
            metadata.portable().map_err(io::Error::other)?;
            let request = CreateImageOptions { from_image: Some(image.clone()), ..CreateImageOptions::default() };
            docker.create_image(Some(request), None, None).try_for_each(async |_| Ok(())).await?;
        }
    }
    let password = draw(Generated::Password, &mut UnwrapErr(SysRng));
    with_restoration(docker, image, &password, lifespan, async |helper| {
        let file = tokio::fs::File::from_std(file.reopen()?);
        let target = UploadToContainerOptions { path: "/tmp".to_owned(), no_overwrite_dir_non_dir: Some("true".to_owned()), ..UploadToContainerOptions::default() };
        docker.upload_to_container(helper, Some(target), body_try_stream(ReaderStream::new(file))).await?;
        let host = Ipv4Addr::LOCALHOST.to_string();
        let client = Client { docker, helper, host: &host, password: &password };
        let name = database.name.as_str();
        written(docker, helper, QUERY, USER, INVENTORY.as_bytes()).await?;
        client.psql("postgres", ["-f", ROLES]).await?;
        client.run("postgres", ["pg_restore", "--dbname=postgres", "--create", "--no-owner", "--no-privileges", "--no-tablespaces", "--exit-on-error", DUMP]).await?;
        client.run(name, ["pg_amcheck", "--database", name, "--install-missing", "--heapallindexed", "--checkunique"]).await?;
        let restored = client.psql(name, ["-f", QUERY]).await?;
        let evidence = zirbana_docker::archive::read(docker, helper, EVIDENCE).await?.ok_or_else(|| io::Error::other("the PostgreSQL archive has no snapshot inventory"))?;
        Ok(Recovery {
            instance: database.instance.clone(),
            database: database.name.clone(),
            captured: metadata.captured,
            source_system: metadata.source_system,
            restored: Restored::compare(&evidence, &restored).map_err(io::Error::other)?,
        })
    })
    .await
}

struct Client<'helper> {
    docker: &'helper Docker,
    helper: &'helper str,
    host: &'helper str,
    password: &'helper SecretString,
}

impl Client<'_> {
    async fn psql<'argument>(&self, database: &str, arguments: impl IntoIterator<Item = &'argument str>) -> Result<Vec<u8>, DriverError> {
        self.run(database, ["psql", "-XqAt", "-v", "ON_ERROR_STOP=1"].into_iter().chain(arguments)).await
    }

    async fn run<'argument>(&self, database: &str, command: impl IntoIterator<Item = &'argument str>) -> Result<Vec<u8>, DriverError> {
        let options = MAINTENANCE.iter().format_with(" ", |(name, value), output| output(&format_args!("-c {name}={value}")));
        let env = [
            format!("PGHOST={}", self.host),
            format!("PGPORT={PORT}"),
            format!("PGDATABASE={database}"),
            "PGUSER=postgres".to_owned(),
            format!("PGPASSWORD={}", self.password.expose_secret()),
            format!("PGOPTIONS={options}"),
        ];
        let config = ExecConfig { cmd: Some(command.into_iter().map(str::to_owned).collect()), env: Some(env.into()), ..ExecConfig::default() };
        Ok(self.docker.output(self.helper, config).await?)
    }
}
