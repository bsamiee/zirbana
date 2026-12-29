use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ExecConfig};
use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use zirbana_docker::containers::{id_of, is_running, labels, name_of};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project, projects::Observation, projects::plan::Plan};
use zirbana_docker::{containers::comparison::Difference, containers::exec::Limits, containers::files::FileUpdate};
use zirbana_registry::PinnedImage;

use self::containers::{CONFIG, DATA, LIMITS, READY, settings, upload};
use self::programs::Session;
use crate::configuration::{self, SettingChanges};
use crate::installation::{POOLER, is_reserved};
use crate::server::{Hosting, Server, poll};
use crate::statistics::Sample;
use crate::{connection::Connection, errors::Cause, errors::PostgresError};

// --- [MODULES] -------------------------------------------------------------------------

mod administration;
mod backup;
mod containers;
mod copies;
mod programs;
mod schema;

// --- [VALUES] --------------------------------------------------------------------------

const RECONNECT: &[u8] = b"# Pooled sessions have yet to take these settings\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Container<'server> {
    pub docker: &'server Docker,
    pub project: &'server Project,
    pub name: &'server str,
}

#[derive(Debug, Clone)]
pub struct Configuration {
    pub image: PinnedImage,
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
    pub memory: Option<NonZero<u64>> = None,
    pub storage: Storage = Storage::Durable,
}

impl Configuration {
    fn rounded_memory_bytes(&self) -> Option<u64> {
        let bytes = self.memory?;
        let step = bytes.ilog2().saturating_sub(3);
        Some(bytes.get() >> step << step)
    }

    pub fn parameters(&self) -> Result<BTreeMap<String, String>, PostgresError> {
        let sized = self.rounded_memory_bytes().map(|bytes| {
            let kibibytes = bytes >> 10;
            let quarter = kibibytes / 4;
            [("shared_buffers", quarter), ("effective_cache_size", quarter * 3), ("maintenance_work_mem", (kibibytes / 16).clamp(64 << 10, 2 << 20))]
        });
        let sized = sized.into_iter().flatten().map(|(name, kibibytes)| (name.to_owned(), format!("{kibibytes}kB")));
        let stored = self.storage.settings().iter().map(|&(name, value)| (name.to_owned(), value.to_owned()));
        let stated = self.settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone()));
        let parameters = sized.chain(stored).chain(stated).collect::<BTreeMap<_, _>>();
        match parameters.keys().find(|name| is_reserved(name)) {
            Some(name) => Err(PostgresError::refused(format_args!("setting `{name}`"), "belongs to the service")),
            None => Ok(parameters),
        }
    }

    fn file(&self) -> Result<Vec<u8>, PostgresError> { Ok(settings(&self.parameters()?)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub struct Identity {
    pub system: u64,
    pub oid: u32,
}

#[derive(Debug)]
enum ConfigurationState {
    RestartRequired { id: String },
    Reloadable { id: String, changes: SettingChanges },
}

impl Container<'_> {
    pub(crate) const OPEN_FILES: u64 = 1 << 16;

    pub(crate) fn primary_name(&self) -> String { self.project.container_name(self.name) }

    fn pooler_name(&self) -> String { self.project.container_name(format_args!("{}-{POOLER}", self.name)) }

    pub(crate) async fn write_limits(&self, limits: String) -> Result<(), PostgresError> {
        Ok(self.docker.update_files(&self.project.namespace, &self.pooler_name(), &FileUpdate { uploads: vec![upload(LIMITS, limits)], .. }).await?)
    }

    async fn write_configuration(&self, file: &[u8]) -> Result<(), PostgresError> {
        Ok(self.docker.update_files(&self.project.namespace, &self.primary_name(), &FileUpdate { uploads: vec![upload(CONFIG, file)], .. }).await?)
    }

    async fn read_configuration(&self) -> Result<Vec<u8>, PostgresError> {
        let unit = self.primary_name();
        let file = self.docker.read_file(&self.project.namespace, &unit, CONFIG, Limits { .. }).await?;
        Ok(file.ok_or_else(|| DockerError::Missing { subject: format!("{CONFIG} of container {unit}") })?)
    }

    pub(crate) async fn free_bytes(&self) -> Result<Option<u64>, PostgresError> { free_bytes(self.docker, &self.primary_name()).await }

    async fn validate_configuration(&self, settings: &[u8], computed: &str) -> Result<(), PostgresError> {
        const CHECK: &str = r#"
staged=$(mktemp -d) && trap 'rm -rf "$staged"' EXIT &&
cat >"$staged/checked.conf" && ln -s "$PGDATA"/* "$staged" && rm -f "$staged/postmaster.pid" &&
postgres -C "$0" -D "$staged" --config-file="$staged/checked.conf"
"#;
        let config = ExecConfig { cmd: Some(["sh", "-c", CHECK, computed].map(str::to_owned).into()), user: Some("postgres".to_owned()), ..ExecConfig::default() };
        let checked = self.docker.capture(&self.primary_name(), config, Some(settings), Limits { .. }).await?.success(|| "postgres".to_owned());
        checked.map(drop).map_err(|refused| PostgresError::refused("server", format_args!("cannot start with these settings: {}", refused.diagnostic)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

impl<'server> Server<'server> {
    pub(crate) fn container(&self) -> Result<Container<'server>, PostgresError> {
        self.hosting.container().ok_or_else(|| PostgresError::refused("server", "names no container to run its programs in"))
    }

    pub fn containers(&self, configuration: &Configuration) -> Result<NEVec<ContainerSpec>, PostgresError> {
        let Connection { port, user, password, .. } = self.administrator;
        let former_administrator = match self.hosting {
            Hosting::Managed => None,
            Hosting::SelfHosted { former_administrator, .. } => former_administrator,
        };
        self.container()?.specs(((user, password), former_administrator), configuration, (port, self.hosting.pooler()), self.owner)
    }

    pub async fn run(&self, configuration: &Configuration) -> Result<(), PostgresError> {
        let Container { docker, project, .. } = self.container()?;
        let containers = self.containers(configuration)?;
        docker.recover_replacements(project, |_| true).await?;
        let mut observed = docker.observe_project(project, self.concurrency).await?;
        observed.retain_others = true;
        let configuration_state = self.configuration_state(containers.first(), configuration, &observed).await?;
        if let Some(ConfigurationState::RestartRequired { id }) = &configuration_state {
            observed.pending_restart.insert(id.clone());
        }
        let plan = Plan::new(project, &[], &[containers], &observed)?;
        let applied = docker.apply_plan(project, plan, self.concurrency).await?;
        match configuration_state {
            Some(ConfigurationState::Reloadable { id, changes }) if applied.values().any(|kept| *kept == id) => self.settle(configuration, changes).await,
            _ => self.reload(configuration).await,
        }
    }

    pub async fn setting_changes(&self, configuration: &Configuration) -> Result<SettingChanges, PostgresError> {
        let desired = configuration.parameters()?;
        self.with_session(self.administrator.database, async |connection| configuration::plan(connection, &desired, self.system).await).await
    }

    pub async fn needs_restart(&self, spec: &ContainerSpec, configuration: &Configuration, observed: &Observation) -> Result<Option<String>, PostgresError> {
        let Some(ConfigurationState::RestartRequired { id }) = self.configuration_state(spec, configuration, observed).await? else { return Ok(None) };
        Ok(Some(id))
    }

    pub async fn reload(&self, configuration: &Configuration) -> Result<(), PostgresError> {
        let settling = poll(READY, async || match self.settle_changes(configuration).await {
            Err(lost) if lost.query().map(Cause::from) == Some(Cause::Unreachable) => Ok(Err(lost)),
            settled => settled.map(Ok),
        });
        settling.await?.map_err(|lost| lost.unwrap_or_else(|| PostgresError::refused("server", format_args!("did not answer within {READY:?}"))))
    }

    async fn settle_changes(&self, configuration: &Configuration) -> Result<(), PostgresError> {
        let changes = self.setting_changes(configuration).await?;
        self.settle(configuration, changes).await
    }

    async fn configuration_state(&self, spec: &ContainerSpec, configuration: &Configuration, observed: &Observation) -> Result<Option<ConfigurationState>, PostgresError> {
        let is_ours = |held: &&ContainerInspectResponse| name_of(held) == Some(&spec.name) && spec.project.owns(labels(held));
        let Some(held) = observed.containers.iter().find(is_ours) else { return Ok(None) };
        let (container, id, wanted) = (self.container()?, id_of(held)?.to_owned(), configuration.file()?);
        if !is_running(held) {
            let stated = container.docker.read_file(&container.project.namespace, &id, CONFIG, Limits { .. }).await?;
            return Ok((stated != Some(wanted)).then_some(ConfigurationState::RestartRequired { id }));
        }
        let differences = spec.compare(held)?.differences;
        let is_readable = self.system.is_some() || differences.is_empty();
        match OptionFuture::from(is_readable.then(|| self.setting_changes(configuration))).await.transpose()? {
            Some(changes) if changes.restart.is_empty() => Ok(Some(ConfigurationState::Reloadable { id, changes })),
            changes => {
                let computed = if differences.contains(&Difference::IMAGE) { "config_file" } else { "shared_memory_size" };
                container.validate_configuration(&wanted, computed).await?;
                Ok(changes.map(|_| ConfigurationState::RestartRequired { id }))
            }
        }
    }

    async fn settle(&self, configuration: &Configuration, changes: SettingChanges) -> Result<(), PostgresError> {
        let (container, wanted) = (self.container()?, configuration.file()?);
        let is_applied = changes.loaded && changes.reload.is_empty();
        let outdated = if is_applied { changes.outdated } else { self.install(&wanted, &changes).await? };
        let is_due = container.read_configuration().await?.starts_with(RECONNECT);
        if is_due && self.retire_sessions(&outdated, self.drain).await? {
            container.write_configuration(&wanted).await?;
        }
        Ok(())
    }

    async fn install(&self, wanted: &[u8], changes: &SettingChanges) -> Result<Vec<i32>, PostgresError> {
        let container = self.container()?;
        let (checked, previous) = tokio::join!(container.validate_configuration(wanted, "shared_memory_size"), container.read_configuration());
        checked?;
        let previous = previous?;
        let is_due = !changes.reconnect.is_empty() || previous.starts_with(RECONNECT);
        let file = [if is_due { RECONNECT } else { b"" }, wanted].concat();
        let load = async |content: &[u8]| {
            self.with_cluster(self.administrator.database, None, async |connection| {
                container.write_configuration(content).await?;
                configuration::reload(connection, READY).await
            })
            .await
        };
        match load(&file).await {
            Err(source) if previous != file => PostgresError::cleaned(Err(source), load(&previous).await.map(drop)),
            settled => settled,
        }
    }
}

// --- [OBSERVATION]

async fn free_bytes(docker: &Docker, container: &str) -> Result<Option<u64>, PostgresError> {
    let command = ["df", "--output=avail", "--block-size=1", DATA].map(str::to_owned).into();
    let answer = docker.output(container, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
    Ok(String::from_utf8_lossy(&answer).lines().last().and_then(|bytes| bytes.trim().parse().ok()))
}

pub async fn sample<T: Sample>(docker: &Docker, container: &str) -> Result<T, PostgresError> { Session { docker, container, .. }.read(T::QUERY.as_bytes()).await }

pub async fn identity(docker: &Docker, container: &str, database: &str) -> Result<Identity, PostgresError> {
    let query = b"SELECT json_build_object('system', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()";
    Session { docker, container, database, .. }.read(query).await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::backup::{ArchiveReader, ArchivedDatabase, DatabaseCopy, Dump, archived_database, rehearse};
pub use self::containers::{Storage, readiness};
pub use self::copies::{Cleared, Preparation, Prepared, sanitize};
