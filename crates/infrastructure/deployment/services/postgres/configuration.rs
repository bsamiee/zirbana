use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana::app::process::Ready;
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::{is_running, labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Docker, DockerError};
use zirbana_placement::catalog::{ServiceEngine, major};
use zirbana_postgres::configuration::{SettingChanges, SettingsFile};
use zirbana_postgres::connection::ADMINISTRATOR;
use zirbana_postgres::tools::ToolSession;
use zirbana_postgres::{Endpoints, pgbouncer};

use super::definition::{USER, VOLUME};
use super::tools::PostgresTools;
use super::{SERVER_SETTINGS, upload};
use crate::DeploymentError;
use crate::containers::{read_file, with_loopback, write_file};
use crate::services::containers::ServiceContainer;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIG: &str = "/etc/zirbana.conf";

pub(crate) const ARGUMENT: &str = "config_file=/etc/zirbana.conf";

pub(super) const HBA: &str = "/etc/zirbana_hba.conf";

const SETTINGS_FILE: SettingsFile<'static> = SettingsFile { revision_setting: "zirbana.revision" };

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Server<'record> {
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) system: Option<u64>,
    pub(crate) endpoints: Endpoints<'record>,
}

pub(crate) struct Reload {
    name: String,
    id: String,
    bytes: Vec<u8>,
    was_loaded: bool,
    password: SecretString,
    drain: Option<NonZero<u16>>,
}

#[derive(Debug, thiserror::Error)]
#[error("could not restore the PostgreSQL configuration for `{unit}`: {rollback}")]
struct ConfigurationRollback {
    unit: String,
    source: DeploymentError,
    rollback: DeploymentError,
}

impl Reload {
    pub(crate) async fn apply(self, docker: &Docker) -> Result<(), DeploymentError> {
        let Self { name, id, bytes, was_loaded, password, drain } = self;
        let missing = |what: &str| DockerError::Missing { subject: format!("{what} of container {name}") };
        let reconnect = async || {
            let draining = drain.map(|port| with_loopback(docker, port, async |local| Ok::<_, DeploymentError>(pgbouncer::reconnect(local, &password, None).await?)));
            OptionFuture::from(draining).await.transpose().map(drop)
        };
        let current = docker.container(&name).await?.and_then(|active| active.id).ok_or_else(|| missing("ID"))?;
        let previous = read_file(docker, &current, CONFIG).await?.ok_or_else(|| missing(CONFIG))?;
        if current != id {
            let loaded = SETTINGS_FILE.is_loaded(session(&PostgresTools::running(docker, &current), &password)).await?;
            (previous == bytes && loaded).ok_or_else(|| io::Error::other(format!("replacement PostgreSQL container {current} does not hold the planned configuration of {name}")))?;
            return reconnect().await;
        }
        let load = async |contents: &[u8]| {
            write_file(docker, &id, CONFIG, USER, contents).await?;
            SETTINGS_FILE.reload(session(&PostgresTools::running(docker, &id), &password), Duration::from(Ready::within())).await
        };
        let source = match load(&bytes).await {
            Ok(()) => match reconnect().await {
                Err(source) if was_loaded => source,
                settled => return settled,
            },
            Err(source) => source,
        };
        match (previous != bytes).then(|| load(&previous)) {
            None => Err(source),
            Some(restoring) => match restoring.await {
                Ok(()) => Err(source),
                Err(rollback) => Err(io::Error::other(ConfigurationRollback { unit: name, source, rollback }).into()),
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn session<'session>(tools: &'session PostgresTools<'session>, password: &'session SecretString) -> ToolSession<'session, PostgresTools<'session>> {
    ToolSession { settings: &SERVER_SETTINGS, ..tools.administrator("/var/run/postgresql", ADMINISTRATOR, password) }
}

pub(crate) async fn changes(docker: &Docker, id: &str, password: &SecretString, desired: &BTreeMap<String, String>, expected: Option<u64>) -> Result<SettingChanges, DeploymentError> {
    SETTINGS_FILE.plan(session(&PostgresTools::running(docker, id), password), desired, expected).await
}

fn inherited(file: &str) -> String { format!("{VOLUME}/{}/docker/{file}", major(ServiceEngine::Postgres)) }

pub(super) fn access() -> Upload { upload(HBA, format!("include {}\nhost all all all scram-sha-256\n", inherited("pg_hba.conf")).into_bytes()) }

pub(crate) fn startup(server: &mut ServiceContainer) {
    server.command.extend(["-c".to_owned(), ARGUMENT.to_owned(), "-c".to_owned(), format!("hba_file={HBA}")]);
    server.uploads.push(access());
}

pub(crate) async fn configure(
    docker: &Docker,
    groups: &mut [NEVec<ContainerSpec>],
    observed: &mut Observation,
    mut servers: BTreeMap<String, Server<'_>>,
    bound: NonZero<usize>,
) -> Result<Vec<Reload>, DeploymentError> {
    let existing = observed.containers.iter().filter_map(|held| Some((name_of(held)?, held))).collect::<BTreeMap<_, _>>();
    let managed = groups.iter_mut().filter_map(|group| {
        let row = group.first_mut();
        let server = servers.remove(&row.name)?;
        let bytes = SETTINGS_FILE.render(&inherited("postgresql.conf"), &server.settings);
        row.uploads.push(Upload { on_change: UploadChange::Keep, ..upload(CONFIG, bytes.clone()) });
        let held = existing.get(row.name.as_str()).filter(|held| is_running(held) && row.project.owns(labels(held)))?;
        (server.system.is_some() || row.differences(held).is_ok_and(|differences| differences.is_empty())).then_some((row.name.clone(), held.id.clone()?, server, bytes))
    });
    let (observations, failures): (Vec<_>, Vec<_>) = stream::iter(managed)
        .map(async |(name, id, Server { settings, system, endpoints }, bytes)| {
            let changes = changes(docker, &id, endpoints.password, &settings, system).await?;
            if !changes.restart.is_empty() {
                return Ok((Some(id), None));
            }
            let drain = endpoints.pooler.filter(|_| !changes.reconnect.is_empty());
            let reload = (!changes.loaded || !changes.reload.is_empty()).then(|| Reload { name, id, bytes, was_loaded: changes.loaded, password: endpoints.password.clone(), drain });
            Ok::<_, DeploymentError>((None, reload))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
    let (restarts, reloads): (Vec<_>, Vec<_>) = observations.into_iter().unzip();
    observed.pending_restart.extend(restarts.into_iter().flatten());
    Ok(reloads.into_iter().flatten().collect())
}
