use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ExecConfig};
use nonempty_collections::NEVec;
use sqlx::PgConnection;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::{id_of, is_running, labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Plan, Resource};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_registry::PinnedImage;

use self::containers::{CONFIG, LIMITS, READY, SETTINGS_FILE, VOLUME, settings, upload};
use self::helpers::query;
use crate::configuration::{SettingChanges, memory_settings};
use crate::errors::PostgresError;
use crate::pgbouncer::PoolerLimits;
use crate::server::Server;
use crate::statistics::Sample;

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

const CHECK: &str = r#"staged=$(mktemp) && trap 'rm -f "$staged"' EXIT && cat >"$staged" && postgres -C config_file --config-file="$staged""#;

const EARLIER_SESSIONS: &str = "SELECT array(SELECT pid FROM pg_stat_activity WHERE backend_type = 'client backend' AND backend_start < pg_conf_load_time())";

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
    fn planned(&self) -> Option<u64> {
        let bytes = self.memory?;
        let step = bytes.ilog2().saturating_sub(3);
        Some(bytes.get() >> step << step)
    }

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

#[derive(Debug)]
struct Running {
    changes: SettingChanges,
    earlier: Vec<i32>,
}

impl Running {
    fn restarts(&self) -> bool { !self.changes.restart.is_empty() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

impl Container<'_> {
    pub(crate) const OPEN_FILES: u64 = 1 << 16;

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

    pub(crate) async fn free_bytes(&self) -> Result<Option<u64>, PostgresError> {
        let command = ["df", "--output=avail", "--block-size=1", VOLUME].map(str::to_owned).into();
        let answer = self.docker.output(&self.unit(), ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
        Ok(String::from_utf8_lossy(&answer).lines().last().and_then(|bytes| bytes.trim().parse().ok()))
    }

    async fn check(&self, settings: &[u8]) -> Result<(), PostgresError> {
        let config = ExecConfig { cmd: Some(["sh", "-c", CHECK].map(str::to_owned).into()), ..ExecConfig::default() };
        let checked = self.docker.capture(&self.unit(), config, Some(settings), Limits { .. }).await?;
        (checked.status == 0).ok_or_else(|| PostgresError::refused("server", format_args!("cannot start with these settings: {}", String::from_utf8_lossy(&checked.stderr).trim_end())))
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
        let unit = Resource::Container(containers.first().name.clone());
        let held = self.running(containers.first(), configuration, &observed).await?;
        observed.pending_restart.extend(held.iter().filter(|(_, running)| running.restarts()).map(|(id, _)| id.clone()));
        let plan = Plan::new(project, &[], &[containers], &observed)?;
        let applied = docker.apply_plan(project, plan, self.concurrency).await?;
        match held {
            Some((id, running)) if applied.get(&unit) == Some(&id) => self.settle(configuration, running).await,
            _ => self.reload(configuration).await,
        }
    }
}

// --- [SETTINGS]

impl Server<'_> {
    pub async fn setting_changes(&self, configuration: &Configuration<'_>) -> Result<SettingChanges, PostgresError> { Ok(self.read(configuration).await?.changes) }

    pub async fn needs_restart(&self, spec: &ContainerSpec, configuration: &Configuration<'_>, observed: &Observation) -> Result<Option<String>, PostgresError> {
        Ok(self.running(spec, configuration, observed).await?.filter(|(_, running)| running.restarts()).map(|(id, _)| id))
    }

    pub async fn reload(&self, configuration: &Configuration<'_>) -> Result<(), PostgresError> { self.settle(configuration, self.read(configuration).await?).await }

    async fn read(&self, configuration: &Configuration<'_>) -> Result<Running, PostgresError> {
        let desired = configuration.parameters();
        let reading = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let changes = SETTINGS_FILE.plan(&mut *connection, &desired, self.system).await?;
            Ok(Running { changes, earlier: earlier_sessions(connection).await? })
        });
        reading.await
    }

    async fn running(&self, spec: &ContainerSpec, configuration: &Configuration<'_>, observed: &Observation) -> Result<Option<(String, Running)>, PostgresError> {
        let live = |held: &&ContainerInspectResponse| name_of(held) == Some(&spec.name) && is_running(held) && spec.project.owns(labels(held));
        let held = observed.containers.iter().find(live).filter(|held| self.system.is_some() || spec.differences(held).is_ok_and(|differences| differences.is_empty()));
        let Some(held) = held else { return Ok(None) };
        let (id, running) = (id_of(held)?.to_owned(), self.read(configuration).await?);
        if running.restarts() {
            self.container()?.check(&settings(&configuration.parameters())).await?;
        }
        Ok(Some((id, running)))
    }

    async fn settle(&self, configuration: &Configuration<'_>, Running { changes, earlier }: Running) -> Result<(), PostgresError> {
        let is_applied = changes.loaded && changes.reload.is_empty();
        let earlier = if is_applied { earlier } else { self.install(&settings(&configuration.parameters())).await? };
        match earlier.as_slice() {
            [] => Ok(()),
            earlier => self.endpoints.retire_sessions(earlier, self.drain).await.map(drop),
        }
    }

    async fn install(&self, wanted: &[u8]) -> Result<Vec<i32>, PostgresError> {
        let container = self.container()?;
        let (docker, unit) = (container.docker, container.unit());
        let reading = async { Ok::<_, PostgresError>(docker.read_file(&unit, CONFIG, FILE_LIMIT).await?) };
        let ((), held) = tokio::try_join!(container.check(wanted), reading)?;
        let previous = held.ok_or_else(|| DockerError::Missing { subject: format!("{CONFIG} of container {unit}") })?;
        let load = async |content: &[u8]| {
            docker.replace_file(&container.project.namespace, &unit, upload(CONFIG, content)).await?;
            let loading = self.endpoints.with_session(self.endpoints.database, async |connection| {
                SETTINGS_FILE.reload(&mut *connection, READY).await?;
                earlier_sessions(connection).await
            });
            loading.await
        };
        match load(wanted).await {
            Err(source) if previous != wanted => PostgresError::cleaned(Err(source), load(&previous).await.map(drop)),
            settled => settled,
        }
    }
}

async fn earlier_sessions(connection: &mut PgConnection) -> Result<Vec<i32>, PostgresError> { Ok(sqlx::query_scalar(EARLIER_SESSIONS).fetch_one(connection).await?) }

// --- [OBSERVATION]

pub async fn sample<T: Sample>(docker: &Docker, container: &str) -> Result<T, PostgresError> { T::from_json(&query(docker, container, "postgres", T::QUERY).await?) }

pub async fn identity(docker: &Docker, container: &str, database: &str) -> Result<Identity, PostgresError> {
    let answer =
        query(docker, container, database, "SELECT json_build_object('system', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()");
    PostgresError::decode("psql", &answer.await?)
}
