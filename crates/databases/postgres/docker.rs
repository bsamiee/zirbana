use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ExecConfig};
use nonempty_collections::NEVec;
use zirbana_docker::containers::{id_of, is_running, labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_registry::PinnedImage;

use self::containers::{CONFIG, LIMITS, READY, SETTINGS_FILE, upload};
use self::helpers::query;
use crate::configuration::{SettingChanges, memory_settings};
use crate::errors::PostgresError;
use crate::pgbouncer::PoolerLimits;
use crate::server::Server;
use crate::statistics::ServerSample;

// --- [MODULES] -------------------------------------------------------------------------

mod backup;
mod containers;
mod fixtures;
mod helpers;

pub use self::backup::rehearse;
pub use self::containers::readiness;
pub use self::fixtures::{Fixture, FixtureDatabase, Isolation};

// --- [VALUES] --------------------------------------------------------------------------

const FILE_LIMIT: usize = 16 << 20;

const KEPT: [&str; 11] = [
    SETTINGS_FILE.revision_setting,
    "config_file",
    "data_directory",
    "hba_file",
    "ident_file",
    "include",
    "include_dir",
    "include_if_exists",
    "listen_addresses",
    "port",
    "unix_socket_directories",
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ports {
    pub server: NonZero<u16>,
    pub pooler: NonZero<u16>,
}

#[derive(Debug, Clone, Copy)]
pub struct Container<'server> {
    pub docker: &'server Docker,
    pub project: &'server Project,
    pub name: &'server str,
}

#[derive(Debug, Clone, Copy)]
pub struct Configuration<'server> {
    pub image: &'server PinnedImage,
    pub settings: &'server BTreeMap<String, String> = const { &BTreeMap::new() },
    pub memory: Option<NonZero<u64>> = None,
}

impl Configuration<'_> {
    fn planned(&self) -> Option<u64> { self.memory.map(|bytes| (bytes.ilog2().saturating_sub(3), bytes.get())).map(|(step, bytes)| bytes >> step << step) }

    #[must_use]
    pub fn parameters(&self) -> BTreeMap<String, String> {
        let planned = self.planned().map(memory_settings).into_iter().flatten().map(|(name, value)| (name.to_owned(), value));
        planned.chain(self.settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub struct Identity {
    pub system: u64,
    pub oid: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

impl Container<'_> {
    pub(crate) fn unit(&self) -> String { self.project.container_name(self.name) }

    fn pooler(&self) -> String { containers::pooler(self.project, self.name) }

    pub async fn stop(&self) -> Result<(), PostgresError> {
        let pooler = self.docker.stop(&self.pooler()).await;
        PostgresError::cleaned(self.docker.stop(&self.unit()).await.map_err(PostgresError::from), pooler.map_err(PostgresError::from))
    }

    async fn image(&self) -> Result<String, DockerError> {
        let unit = self.unit();
        self.docker.container(&unit).await?.and_then(|held| held.image).ok_or_else(|| DockerError::Missing { subject: format!("image of container {unit}") })
    }

    pub(crate) async fn write_limits(&self, limits: &PoolerLimits) -> Result<(), PostgresError> {
        Ok(self.docker.replace_file(&self.project.namespace, &self.pooler(), upload(LIMITS, limits.to_string())).await?)
    }

    pub(crate) async fn open_files(&self) -> Result<u64, PostgresError> { Ok(self.measure(&self.pooler(), "ulimit -Hn").await?.unwrap_or(u64::MAX)) }

    pub(crate) async fn free_bytes(&self) -> Result<Option<u64>, PostgresError> { self.measure(&self.unit(), r#"set -- $(stat -f -c '%a %S' "$PGDATA"); echo $(($1 * $2))"#).await }

    async fn measure(&self, unit: &str, command: &str) -> Result<Option<u64>, PostgresError> {
        let config = ExecConfig { cmd: Some(["sh", "-c", command].map(str::to_owned).into()), ..ExecConfig::default() };
        Ok(String::from_utf8_lossy(&self.docker.output(unit, config).await?).trim().parse().ok())
    }
}

impl<'server> Server<'server> {
    pub(crate) fn container(&self) -> Result<Container<'server>, PostgresError> {
        self.endpoints.container.ok_or_else(|| PostgresError::refused("server", "names no container to run its programs in"))
    }

    pub fn containers(&self, configuration: &Configuration<'_>) -> Result<NEVec<ContainerSpec>, PostgresError> {
        let Container { project, name, .. } = self.container()?;
        let kept = configuration.settings.keys().find(|setting| KEPT.iter().any(|kept| setting.eq_ignore_ascii_case(kept)));
        kept.map_or(Ok(()), |setting| Err(PostgresError::refused(format_args!("setting `{setting}`"), "belongs to the service")))?;
        Ok(containers::specs((project, name, self.endpoints.password), configuration, Some((self.endpoints.server, self.endpoints.pooler))))
    }

    pub async fn run(&self, configuration: &Configuration<'_>) -> Result<(), PostgresError> {
        let Container { docker, project, .. } = self.container()?;
        docker.recover_replacements(project, |_| true).await?;
        let mut observed = docker.observe_project(project, self.concurrency).await?;
        observed.retain_others = true;
        let containers = self.containers(configuration)?;
        observed.pending_restart.extend(self.needs_restart(containers.first(), configuration, &observed).await?);
        let plan = Plan::new(project, &[], &[containers], &observed)?;
        docker.apply_plan(project, plan, self.concurrency).await?;
        self.reload(configuration).await
    }
}

// --- [SETTINGS]

impl Server<'_> {
    pub async fn setting_changes(&self, configuration: &Configuration<'_>) -> Result<SettingChanges, PostgresError> {
        let desired = configuration.parameters();
        self.endpoints.with_session(self.endpoints.database, async |connection| SETTINGS_FILE.plan(connection, &desired, self.system).await).await
    }

    pub async fn needs_restart(&self, spec: &ContainerSpec, configuration: &Configuration<'_>, observed: &Observation) -> Result<Option<String>, PostgresError> {
        let live = |held: &&ContainerInspectResponse| name_of(held) == Some(&spec.name) && is_running(held) && spec.project.owns(labels(held));
        let held = observed.containers.iter().find(live).filter(|held| self.system.is_some() || spec.differences(held).is_ok_and(|differences| differences.is_empty()));
        let Some(held) = held else { return Ok(None) };
        let id = id_of(held)?.to_owned();
        Ok((!self.setting_changes(configuration).await?.restart.is_empty()).then_some(id))
    }

    pub async fn reload(&self, configuration: &Configuration<'_>) -> Result<(), PostgresError> {
        let container = self.container()?;
        let changes = self.setting_changes(configuration).await?;
        if changes.loaded && changes.reload.is_empty() {
            return Ok(());
        }
        let (docker, unit, wanted) = (container.docker, container.unit(), SETTINGS_FILE.render(containers::INHERITED, &configuration.parameters()));
        let previous = docker.read_file(&unit, CONFIG, FILE_LIMIT).await?.ok_or_else(|| DockerError::Missing { subject: format!("{CONFIG} of container {unit}") })?;
        let load = async |content: &[u8]| {
            docker.replace_file(&container.project.namespace, &unit, upload(CONFIG, content)).await?;
            self.endpoints.with_session(self.endpoints.database, async |connection| SETTINGS_FILE.reload(connection, READY).await).await
        };
        match load(&wanted).await {
            Err(source) if previous != wanted => PostgresError::cleaned(Err(source), load(&previous).await),
            Ok(()) if !changes.reconnect.is_empty() => self.endpoints.reconnect_pooler(None, self.drain).await.map(drop),
            settled => settled,
        }
    }
}

// --- [OBSERVATION]

pub async fn sample(docker: &Docker, container: &str) -> Result<ServerSample, PostgresError> { ServerSample::from_json(&query(docker, container, "postgres", ServerSample::QUERY).await?) }

pub async fn identity(docker: &Docker, container: &str, database: &str) -> Result<Identity, PostgresError> {
    let answer =
        query(docker, container, database, "SELECT json_build_object('system', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()");
    PostgresError::decode("psql", &answer.await?)
}
