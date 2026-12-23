use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana::app::process::Ready;
use zirbana::reference::Owner;
use zirbana::resource::postgres::{Limits, SchemaRisk, Setting};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Docker};
use zirbana_placement::catalog::{Member, major};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::configuration::{SettingChanges, SettingsFile};
use zirbana_postgres::connection::{ADMINISTRATOR, MAINTENANCE_SETTINGS};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::definition::DeclaredSchema;
use zirbana_postgres::schema::hazards::HazardKind;
use zirbana_postgres::tools::ToolSession;
use zirbana_postgres::{DatabaseSpec, Endpoints};

use self::tools::PostgresTools;
use super::queues::QueueRequest;
use crate::DriverError;
use crate::containers::{read_file, write_file};
use crate::services::definitions::ServiceDefinition;
use crate::services::definitions::postgres::{USER, VOLUME};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod tools;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CONFIG: &str = "/etc/zirbana.conf";

const SETTINGS_FILE: SettingsFile<'static> = SettingsFile { revision_setting: "zirbana.revision" };

const SOCKETS: &str = "/var/run/postgresql";

const SERVER_SETTINGS: [(&str, &str); MAINTENANCE_SETTINGS.len() + 1] = {
    let mut settings = [("session_preload_libraries", ""); MAINTENANCE_SETTINGS.len() + 1];
    let (inherited, _) = settings.split_at_mut(MAINTENANCE_SETTINGS.len());
    inherited.copy_from_slice(MAINTENANCE_SETTINGS);
    settings
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DatabaseRequest<'request> {
    pub owner: &'request Owner,
    pub spelling: &'request str,
    pub roles: RoleNames,
    pub extensions: BTreeMap<String, Option<String>>,
    pub settings: BTreeMap<String, String>,
    pub files: Option<&'request BTreeMap<PathBuf, Vec<u8>>>,
    pub allowed_hazards: BTreeSet<HazardKind>,
    pub lock_timeout: Option<Duration>,
    pub replicas: usize,
    pub limits: Limits,
    pub queues: QueueRequest<'request>,
}

impl<'request> DatabaseRequest<'request> {
    #[must_use]
    pub fn new(
        owner: &'request Owner,
        spelling: &'request str,
        declared_extensions: &BTreeSet<zirbana::resource::postgres::Extension>,
        declared_settings: &BTreeMap<String, Setting>,
        schema: Option<(&'request BTreeMap<PathBuf, Vec<u8>>, &BTreeSet<SchemaRisk>)>,
        replicas: usize,
    ) -> Self {
        let allowed_hazards = schema.iter().flat_map(|(_, allowed)| *allowed).copied().map(hazard_kind).collect();
        Self {
            owner,
            spelling,
            roles: role_names(spelling),
            extensions: extensions(declared_extensions),
            settings: settings(declared_settings),
            files: schema.map(|(files, _)| files),
            allowed_hazards,
            lock_timeout: None,
            replicas,
            limits: Limits { .. },
            queues: QueueRequest::NONE,
        }
    }

    pub(crate) fn spec(&self) -> DatabaseSpec<'_> {
        let Limits { reserved_connections, temp_file_percent } = self.limits;
        let schema = self.files.map(|files| DeclaredSchema { files, allowed_hazards: &self.allowed_hazards, .. });
        let schema = schema.map(|declared| DeclaredSchema { lock_timeout: self.lock_timeout.unwrap_or(declared.lock_timeout), ..declared });
        DatabaseSpec { name: self.spelling, roles: &self.roles, extensions: &self.extensions, settings: &self.settings, schema, replicas: self.replicas, reserved_connections, temp_file_percent }
    }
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
    source: DriverError,
    rollback: DriverError,
}

impl Reload {
    pub(super) async fn apply(self, docker: &Docker) -> Result<(), DriverError> {
        let Self { name, id, bytes, was_loaded, password, drain } = self;
        let reconnect = async || {
            OptionFuture::from(drain.map(|port| {
                crate::shares::with_pooler(docker, port, &password, async |local, credential| Ok::<_, DriverError>(zirbana_postgres::pgbouncer::reconnect(local, credential, None).await?))
            }))
            .await
            .transpose()
            .map(drop)
        };
        let active = docker.api().inspect_container(&name, None).await?;
        let current = active.id.ok_or_else(|| io::Error::other(format!("missing PostgreSQL container identity for {name}")))?;
        let previous = read_file(docker, &current, CONFIG).await?.ok_or_else(|| io::Error::other(format!("missing {CONFIG} for {name}")))?;
        if current != id {
            let loaded = SETTINGS_FILE.is_loaded(session(&PostgresTools::running(docker, &current), &password)).await?;
            (previous == bytes && loaded).then_some(()).ok_or_else(|| io::Error::other(format!("replacement PostgreSQL container {current} does not hold the planned configuration of {name}")))?;
            return reconnect().await;
        }
        write_file(docker, &id, CONFIG, USER, &bytes).await?;
        let source = match reload(docker, &id, &password).await {
            Ok(()) => match reconnect().await {
                result @ Ok(()) => return result,
                Err(source) if !was_loaded => return Err(source),
                Err(source) => source,
            },
            Err(source) => source,
        };
        if previous == bytes {
            return Err(source);
        }
        let rollback = async {
            write_file(docker, &id, CONFIG, USER, &previous).await?;
            reload(docker, &id, &password).await
        }
        .await;
        match rollback {
            Ok(()) => Err(source),
            Err(rollback) => Err(io::Error::other(ConfigurationRollback { unit: name, source, rollback }).into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn role_names(database: &str) -> RoleNames {
    let [owner, relay, reader] = [EngineRole::Migrator, EngineRole::Mover, EngineRole::Reader].map(|role| engine_role(database, role));
    RoleNames { writer: database.to_owned(), reader, owner, additional: vec![relay] }
}

pub(crate) fn extensions(declared: &BTreeSet<zirbana::resource::postgres::Extension>) -> BTreeMap<String, Option<String>> {
    declared.iter().map(|extension| (extension.name().to_owned(), extension.version().map(str::to_owned))).collect()
}

pub(crate) fn settings(declared: &BTreeMap<String, Setting>) -> BTreeMap<String, String> { declared.iter().map(|(name, value)| (name.clone(), value.to_string())).collect() }

pub(crate) const fn hazard_kind(risk: SchemaRisk) -> HazardKind {
    match risk {
        SchemaRisk::DropSchema => HazardKind::DropSchema,
        SchemaRisk::DropTable => HazardKind::DropTable,
        SchemaRisk::DropColumn => HazardKind::DropColumn,
        SchemaRisk::DropSequence => HazardKind::DropSequence,
        SchemaRisk::DropType => HazardKind::DropType,
        SchemaRisk::AlterColumnType => HazardKind::AlterColumnType,
        SchemaRisk::RestartSequence => HazardKind::RestartSequence,
    }
}

// --- [CONFIGURATION]

const fn session<'session>(tools: &'session PostgresTools<'session>, password: &'session SecretString) -> ToolSession<'session, PostgresTools<'session>> {
    ToolSession { settings: &SERVER_SETTINGS, ..tools.administrator(SOCKETS, ADMINISTRATOR, password) }
}

pub(crate) async fn changes(docker: &Docker, id: &str, password: &SecretString, desired: &BTreeMap<String, String>, expected: Option<u64>) -> Result<SettingChanges, DriverError> {
    SETTINGS_FILE.plan(session(&PostgresTools::running(docker, id), password), desired, expected).await
}

async fn reload(docker: &Docker, id: &str, password: &SecretString) -> Result<(), DriverError> {
    SETTINGS_FILE.reload(session(&PostgresTools::running(docker, id), password), Duration::from(Ready::within())).await
}

pub(crate) fn argument() -> String { format!("config_file={CONFIG}") }

pub(crate) fn access() -> Upload {
    let (uid, gid) = USER;
    let release = major(Member::Postgres);
    let rules = format!("include {VOLUME}/{release}/docker/pg_hba.conf\nhost all all all scram-sha-256\n");
    Upload { path: "/etc/zirbana_hba.conf".to_owned(), uid, gid, bytes: rules.into_bytes().into(), .. }
}

pub(crate) fn upload(bytes: Vec<u8>) -> Upload {
    let (uid, gid) = USER;
    Upload { path: CONFIG.to_owned(), uid, gid, bytes: bytes.into(), .. }
}

pub(super) fn startup(server: &mut ServiceDefinition) {
    let hba = access();
    server.command.extend(["-c".to_owned(), argument(), "-c".to_owned(), format!("hba_file={}", hba.path)]);
    server.uploads.push(hba);
}

fn file(settings: &BTreeMap<String, String>) -> Vec<u8> {
    let release = major(Member::Postgres);
    SETTINGS_FILE.render(&format!("{VOLUME}/{release}/docker/postgresql.conf"), settings)
}

fn command(database: &str, query: &str) -> ExecConfig {
    let words = ["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", database, "-c", query];
    let options = SERVER_SETTINGS.iter().format_with(" ", |(name, value), out| out(&format_args!("-c {name}={value}")));
    ExecConfig { cmd: Some(words.map(str::to_owned).into()), env: Some(vec![format!("PGOPTIONS={options}")]), ..ExecConfig::default() }
}

pub(super) async fn database_identity(docker: &Docker, unit: &str, database: &str) -> Result<zirbana_state::journal::DatabaseIdentity, DriverError> {
    let query = "SELECT json_build_object('cluster', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()";
    let result = docker.output(unit, command(database, query)).await?;
    Ok(zirbana::decoding::read(&result).map_err(io::Error::other)?)
}

fn identity(unit: &str, expected: Option<u64>, actual: u64) -> Result<(), DriverError> {
    match expected {
        Some(previous) if previous != actual => Err(io::Error::other(format!("PostgreSQL {unit} holds cluster {actual}, expected {previous}")).into()),
        _ => Ok(()),
    }
}

pub(super) async fn system(docker: &Docker, unit: &str, expected: Option<u64>) -> Result<u64, DriverError> {
    let bytes = docker.output(unit, command("postgres", "SELECT (pg_control_system()).system_identifier")).await?;
    let actual = zirbana::decoding::read(&bytes).map_err(io::Error::other)?;
    identity(unit, expected, actual)?;
    Ok(actual)
}

pub(super) async fn configure(
    docker: &Docker,
    groups: &mut [NEVec<ContainerSpec>],
    observed: &mut Observation,
    mut servers: BTreeMap<String, (BTreeMap<String, String>, Option<u64>, Endpoints<'_>)>,
    bound: NonZero<usize>,
) -> Result<Vec<Reload>, NEVec<DriverError>> {
    let existing = observed.containers.iter().filter_map(|held| Some((held.name.as_deref()?.trim_start_matches('/'), held))).collect::<BTreeMap<_, _>>();
    let managed = groups.iter_mut().filter_map(|group| {
        let row = group.first_mut();
        let (desired, expected, pooler) = servers.remove(&row.name)?;
        let bytes = file(&desired);
        row.uploads.push(upload(bytes.clone()));
        let held = existing.get(row.name.as_str()).filter(|held| expected.is_some() || row.differences(held).is_ok_and(|differences| differences.is_empty()))?;
        Some((
            &row.name,
            held.id.as_ref()?,
            held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true)),
            desired,
            expected,
            bytes,
            pooler,
        ))
    });
    let (observations, failures): (Vec<_>, Vec<_>) = stream::iter(managed)
        .map(async |(name, id, running, desired, expected, bytes, pooler)| {
            if !running {
                return Ok((Some(id.clone()), None));
            }
            let changes = changes(docker, id, pooler.password, &desired, expected).await?;
            let restart = !changes.restart.is_empty();
            let reload = (!restart && (!changes.loaded || !changes.reload.is_empty())).then(|| {
                let drain = pooler.pooler.filter(|_| !changes.reconnect.is_empty());
                Reload { name: name.clone(), id: id.clone(), bytes, was_loaded: changes.loaded, password: pooler.password.clone(), drain }
            });
            Ok::<_, DriverError>((restart.then(|| id.clone()), reload))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
    Ok(observations
        .into_iter()
        .filter_map(|(restart, reload)| {
            observed.pending_restart.extend(restart);
            reload
        })
        .collect())
}
