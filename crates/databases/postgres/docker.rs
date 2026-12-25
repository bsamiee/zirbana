use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ExecConfig};
use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::{id_of, is_running, labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_registry::PinnedImage;

use self::containers::{CONFIG, LIMITS, READY, SETTINGS_FILE, USER, VOLUME, settings, upload};
use self::helpers::query;
use crate::configuration::SettingChanges;
use crate::errors::PostgresError;
use crate::pgbouncer::PoolerLimits;
use crate::server::Server;
use crate::statistics::Sample;

// --- [MODULES] -------------------------------------------------------------------------

mod backup;
mod comparison;
mod containers;
mod fixtures;
mod helpers;

pub use self::backup::rehearse;
pub use self::containers::readiness;
pub use self::fixtures::{Fixture, FixtureDatabase, Isolation};

// --- [VALUES] --------------------------------------------------------------------------

const CHECK: &str = r#"
staged=$(mktemp -d) && trap 'rm -rf "$staged"' EXIT &&
cat >"$staged/checked.conf" && ln -s "$PGDATA"/* "$staged" && rm -f "$staged/postmaster.pid" &&
postgres -C "$0" -D "$staged" --config-file="$staged/checked.conf"
"#;

const KEPT: [&str; 11] =
    [SETTINGS_FILE.revision_setting, "config_file", "data_directory", "hba_file", "ident_file", "include", "include_dir", "include_if_exists", "listen_addresses", "port", "unix_socket_directories"];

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

    pub fn parameters(&self) -> Result<BTreeMap<String, String>, PostgresError> {
        let sized = self.planned().map(|bytes| {
            let kibibytes = bytes >> 10;
            let quarter = kibibytes / 4;
            [("shared_buffers", quarter), ("effective_cache_size", quarter * 3), ("maintenance_work_mem", (kibibytes / 16).clamp(64 << 10, 2 << 20))]
        });
        let sized = sized.into_iter().flatten().map(|(name, kibibytes)| (name.to_owned(), format!("{kibibytes}kB")));
        let stated = self.settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone()));
        let parameters = sized.chain(stated).collect::<BTreeMap<_, _>>();
        match KEPT.into_iter().find(|&name| parameters.contains_key(name)) {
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
enum Standing {
    Restarting { id: String },
    Serving { id: String, changes: SettingChanges },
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

    async fn check(&self, settings: &[u8], computed: &str) -> Result<(), PostgresError> {
        let config = ExecConfig { cmd: Some(["sh", "-c", CHECK, computed].map(str::to_owned).into()), user: Some(USER.to_string()), ..ExecConfig::default() };
        let checked = self.docker.capture(&self.unit(), config, Some(settings), Limits { .. }).await?.success(|| "postgres".to_owned());
        checked.map(drop).map_err(|refused| PostgresError::refused("server", format_args!("cannot start with these settings: {}", refused.diagnostic)))
    }
}

impl<'server> Server<'server> {
    pub(crate) fn container(&self) -> Result<Container<'server>, PostgresError> {
        self.endpoints.container.ok_or_else(|| PostgresError::refused("server", "names no container to run its programs in"))
    }

    pub fn containers(&self, configuration: &Configuration<'_>) -> Result<NEVec<ContainerSpec>, PostgresError> {
        let Container { project, name, .. } = self.container()?;
        containers::specs((project, name, self.endpoints.password), configuration, Some((self.endpoints.server, self.endpoints.pooler)))
    }

    pub async fn run(&self, configuration: &Configuration<'_>) -> Result<(), PostgresError> {
        let Container { docker, project, .. } = self.container()?;
        let containers = self.containers(configuration)?;
        docker.recover_replacements(project, |_| true).await?;
        let mut observed = docker.observe_project(project, self.concurrency).await?;
        observed.retain_others = true;
        let standing = self.standing(containers.first(), configuration, &observed).await?;
        if let Some(Standing::Restarting { id }) = &standing {
            observed.pending_restart.insert(id.clone());
        }
        let plan = Plan::new(project, &[], &[containers], &observed)?;
        let applied = docker.apply_plan(project, plan, self.concurrency).await?;
        match standing {
            Some(Standing::Serving { id, changes }) if applied.values().any(|kept| *kept == id) => self.settle(configuration, changes).await,
            _ => self.reload(configuration).await,
        }
    }
}

// --- [SETTINGS]

impl Server<'_> {
    pub async fn setting_changes(&self, configuration: &Configuration<'_>) -> Result<SettingChanges, PostgresError> {
        let desired = configuration.parameters()?;
        self.endpoints.with_session(self.endpoints.database, async |connection| SETTINGS_FILE.plan(connection, &desired, self.system).await).await
    }

    pub async fn needs_restart(&self, spec: &ContainerSpec, configuration: &Configuration<'_>, observed: &Observation) -> Result<Option<String>, PostgresError> {
        let Some(Standing::Restarting { id }) = self.standing(spec, configuration, observed).await? else { return Ok(None) };
        Ok(Some(id))
    }

    pub async fn reload(&self, configuration: &Configuration<'_>) -> Result<(), PostgresError> { self.settle(configuration, self.setting_changes(configuration).await?).await }

    async fn standing(&self, spec: &ContainerSpec, configuration: &Configuration<'_>, observed: &Observation) -> Result<Option<Standing>, PostgresError> {
        let is_ours = |held: &&ContainerInspectResponse| name_of(held) == Some(&spec.name) && spec.project.owns(labels(held));
        let Some(held) = observed.containers.iter().find(is_ours) else { return Ok(None) };
        let (container, id, wanted) = (self.container()?, id_of(held)?.to_owned(), configuration.file()?);
        if !is_running(held) {
            let stated = container.docker.read_file(&container.project.namespace, &id, CONFIG, Limits { .. }).await?;
            return Ok((stated != Some(wanted)).then_some(Standing::Restarting { id }));
        }
        let differences = spec.compare(held)?.differences;
        let is_readable = self.system.is_some() || differences.is_empty();
        match OptionFuture::from(is_readable.then(|| self.setting_changes(configuration))).await.transpose()? {
            Some(changes) if changes.restart.is_empty() => Ok(Some(Standing::Serving { id, changes })),
            changes => {
                let computed = if differences.contains(&Difference::IMAGE) { "config_file" } else { "shared_memory_size" };
                container.check(&wanted, computed).await?;
                Ok(changes.map(|_| Standing::Restarting { id }))
            }
        }
    }

    async fn settle(&self, configuration: &Configuration<'_>, changes: SettingChanges) -> Result<(), PostgresError> {
        let is_applied = changes.loaded && changes.reload.is_empty();
        let outdated = if is_applied { changes.outdated } else { self.install(&configuration.file()?).await? };
        match outdated.as_slice() {
            [] => Ok(()),
            outdated => self.endpoints.retire_sessions(outdated, self.drain).await.map(drop),
        }
    }

    async fn install(&self, wanted: &[u8]) -> Result<Vec<i32>, PostgresError> {
        let container = self.container()?;
        let (docker, unit) = (container.docker, container.unit());
        let (checked, held) = tokio::join!(container.check(wanted, "shared_memory_size"), docker.read_file(&container.project.namespace, &unit, CONFIG, Limits { .. }));
        checked?;
        let previous = held?.ok_or_else(|| DockerError::Missing { subject: format!("{CONFIG} of container {unit}") })?;
        let load = async |content: &[u8]| {
            docker.replace_file(&container.project.namespace, &unit, upload(CONFIG, content)).await?;
            self.endpoints.with_session(self.endpoints.database, async |connection| SETTINGS_FILE.reload(connection, READY).await).await
        };
        match load(wanted).await {
            Err(source) if previous != wanted => PostgresError::cleaned(Err(source), load(&previous).await.map(drop)),
            settled => settled,
        }
    }
}

// --- [OBSERVATION]

pub async fn sample<T: Sample>(docker: &Docker, container: &str) -> Result<T, PostgresError> { PostgresError::decode("psql", &query(docker, container, "postgres", T::QUERY).await?) }

pub async fn identity(docker: &Docker, container: &str, database: &str) -> Result<Identity, PostgresError> {
    let answer =
        query(docker, container, database, "SELECT json_build_object('system', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()");
    PostgresError::decode("psql", &answer.await?)
}
