use core::{iter, num::NonZero, ops::Deref};
use std::collections::BTreeMap;

use bollard::models::ExecConfig;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::nev;
use secrecy::SecretString;
use zirbana_docker::{ContainerSpec, DockerError, ProjectClient, projects::Observation, projects::plan::Desired, projects::plan::at_once};
use zirbana_docker::{containers::comparison::Difference, containers::files::FileUpdate};
use zirbana_registry::PinnedImage;

use self::containers::{CONFIG, DATA_DIRECTORY, READY, settings, upload};
use self::programs::Session;
use crate::configuration::{self, SettingChanges};
use crate::errors::PostgresError;
use crate::installation::is_reserved;
use crate::pgbackrest::Archiving;
use crate::replication::Membership;
use crate::server::{SILENCE, Server, liveness, poll};
use crate::statistics::Sample;

// --- [MODULES] -------------------------------------------------------------------------

mod administration;
mod archiving;
mod capture;
mod containers;
mod loading;
mod logins;
mod manifest;
mod pooler;
mod preparation;
mod programs;
mod recovery;
mod restoration;
mod router;
mod schema;
mod standbys;
mod tls;

// --- [VALUES] --------------------------------------------------------------------------

const RECONNECT: &[u8] = b"# Pooled sessions have yet to take these settings\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Container<'server> {
    pub docker: &'server ProjectClient,
    pub name: &'server str,
    pub data_directory: &'server str = DATA_DIRECTORY,
}

#[derive(Debug, Clone, Copy)]
pub struct Instance<'server> {
    server: Server<'server>,
    container: Container<'server>,
}

impl<'server> Instance<'server> {
    pub const fn container(&self) -> Container<'server> { self.container }
}

impl<'server> Deref for Instance<'server> {
    type Target = Server<'server>;

    fn deref(&self) -> &Self::Target { &self.server }
}

#[derive(Debug, Clone)]
pub struct Configuration {
    pub image: PinnedImage,
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
    pub memory: Option<NonZero<u64>> = None,
    pub storage: Storage = Storage::Durable,
    pub archiving: Option<Archiving> = None,
    pub tls: Option<ServerTls> = None,
    pub membership: Option<Membership> = None,
    pub former_administrator: Option<(String, SecretString)> = None,
}

impl Configuration {
    fn rounded_memory_bytes(&self) -> Option<u64> { self.memory.map(rounded) }

    pub fn parameters(&self) -> Result<BTreeMap<String, String>, PostgresError> {
        let sized = self.rounded_memory_bytes().map(|bytes| {
            let kibibytes = bytes >> 10;
            let quarter = kibibytes / 4;
            [("shared_buffers", quarter), ("effective_cache_size", quarter * 3), ("maintenance_work_mem", (kibibytes / 16).clamp(64 << 10, 2 << 20))]
        });
        let sized = sized.into_iter().flatten().map(|(name, kibibytes)| (name.to_owned(), format!("{kibibytes}kB")));
        let silence = self.membership.as_ref().map_or(SILENCE, |membership| membership.silence);
        let peers = liveness(["tcp_keepalives_idle", "tcp_keepalives_interval", "tcp_keepalives_count", "tcp_user_timeout"], silence).map(|(name, value)| (name.to_owned(), value));
        let stored = self.storage.settings().iter().map(|&(name, value)| (name.to_owned(), value.to_owned()));
        let stated = self.settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone()));
        let compressed = iter::once(("wal_compression".to_owned(), "zstd".to_owned()));
        let parameters = compressed.chain(sized).chain(peers).chain(stored).chain(stated).collect::<BTreeMap<_, _>>();
        match parameters.keys().find(|name| is_reserved(name)) {
            Some(name) => Err(PostgresError::refused(format_args!("setting `{name}`"), "belongs to the service")),
            None => Ok(parameters.into_iter().chain(self.archiving.iter().flat_map(Archiving::settings).map(|(name, value)| (name.to_owned(), value))).collect()),
        }
    }

    fn file(&self, data_directory: &str) -> Result<Vec<u8>, PostgresError> { Ok(settings(data_directory, &self.parameters()?)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub struct Identity {
    pub system: u64,
    pub oid: u32,
}

impl<'server> Container<'server> {
    pub const fn server(self, server: Server<'server>) -> Instance<'server> { Instance { server: Server { container: Some(self), ..server }, container: self } }
}

impl Container<'_> {
    pub(crate) fn primary_name(&self) -> String { self.docker.project.container_name(self.name) }

    async fn write_configuration(&self, file: &[u8]) -> Result<(), PostgresError> { Ok(self.docker.update_files(&self.primary_name(), &FileUpdate { uploads: vec![upload(CONFIG, file)], .. }).await?) }

    async fn read_configuration(&self) -> Result<Vec<u8>, PostgresError> {
        let unit = self.primary_name();
        let file = self.docker.read_file(&unit, CONFIG).await?;
        Ok(file.ok_or_else(|| DockerError::Missing { subject: format!("{CONFIG} of container {unit}") })?)
    }

    pub(crate) async fn free_bytes(&self) -> Result<Option<u64>, PostgresError> { free_bytes(self.docker, &self.primary_name(), [self.data_directory]).await.map(|[free]| free) }

    async fn validate_configuration(&self, settings: &[u8], computed: &str) -> Result<(), PostgresError> {
        const CHECK: &str = r#"
staged=$(mktemp -d) && trap 'rm -rf "$staged"' EXIT &&
cat >"$staged/checked.conf" && ln -s "$PGDATA"/* "$staged" && rm -f "$staged/postmaster.pid" &&
postgres -C "$0" -D "$staged" --config-file="$staged/checked.conf"
"#;
        let user = ExecConfig { user: Some("postgres".to_owned()), ..ExecConfig::default() };
        let checked = self.docker.commands(&self.primary_name()).with(user).with_input(settings).run(["sh", "-c", CHECK, computed]).await?;
        checked.success("postgres").map(drop).map_err(|refused| PostgresError::refused("server", format_args!("cannot start with these settings: {}", refused.diagnostic)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn rounded(bytes: NonZero<u64>) -> u64 {
    let step = bytes.ilog2().saturating_sub(3);
    bytes.get() >> step << step
}

// --- [CONTAINERS]

impl Instance<'_> {
    pub async fn run(&self, configuration: &Configuration) -> Result<Option<Turn>, PostgresError> {
        let docker = self.container.docker;
        let member = configuration.membership.as_ref().map(|membership| ReplicatedServer::new(&self.container, membership.clone()));
        let spec = self.spec(configuration)?;
        docker.recover(|_| true).await?;
        let observed = docker.observe().await?;
        let restarting = self.needs_restart(&spec, configuration, &observed).await?.into_iter().collect();
        let plan = docker.plan(&Desired { containers: vec![nev![spec]], restarting, keeps_undeclared: true, .. }, &observed)?;
        let interrupted = plan.replacement(&self.container.primary_name()).is_some();
        OptionFuture::from(member.as_ref().filter(|_| interrupted).map(|member| member.admit_restart(docker))).await.transpose()?;
        docker.apply(plan, at_once).await.into_result()?;
        let turn = OptionFuture::from(member.as_ref().map(|member| Box::pin(member.serve(docker, self.system, READY)))).await.transpose()?;
        let is_answering = !matches!(turn, Some(Turn::Empty | Turn::Recovering { .. }));
        OptionFuture::from(is_answering.then(|| self.reload(configuration))).await.transpose()?;
        Ok(turn)
    }

    pub async fn setting_changes(&self, configuration: &Configuration) -> Result<SettingChanges, PostgresError> {
        let desired = configuration.parameters()?;
        self.with_cluster(self.administrator.database, async |connection| configuration::plan(connection, &desired).await).await
    }

    pub async fn needs_restart(&self, spec: &ContainerSpec, configuration: &Configuration, observed: &Observation) -> Result<Option<String>, PostgresError> {
        let is_ours = |held: &&zirbana_docker::containers::Container| held.name == spec.name && self.container.docker.project.owns(held.labels());
        let Some(held) = observed.containers.iter().find(is_ours) else { return Ok(None) };
        let (container, id) = (self.container, held.id.clone());
        let wanted = configuration.file(container.data_directory)?;
        if !held.is_running() {
            let stated = container.docker.read_file(&id, CONFIG).await?;
            let settled = stated.as_deref().map(|stated| stated.strip_prefix(RECONNECT).unwrap_or(stated));
            return Ok((settled != Some(wanted.as_slice())).then_some(id));
        }
        let differences = spec.compare(&container.docker.project, held)?.differences;
        let is_readable = self.system.is_some() || differences.is_empty();
        let changes = OptionFuture::from(is_readable.then(|| self.setting_changes(configuration))).await.transpose()?;
        if changes.as_ref().is_some_and(|changes| changes.restart.is_empty()) {
            return Ok(None);
        }
        let computed = if differences.contains(&Difference::IMAGE) { "config_file" } else { "shared_memory_size" };
        container.validate_configuration(&wanted, computed).await?;
        Ok(changes.map(|_| id))
    }

    pub async fn reload(&self, configuration: &Configuration) -> Result<(), PostgresError> {
        let settling = async || {
            let changes = self.setting_changes(configuration).await?;
            if changes.loaded && changes.reload.is_empty() { Ok(()) } else { self.install(&configuration.file(self.container.data_directory)?, &changes).await }
        };
        answering(settling).await
    }

    pub async fn renew_sessions(&self) -> Result<(), PostgresError> {
        let file = match self.poolers {
            [] => None,
            [_, ..] => self.container.docker.read_file(&self.container.primary_name(), CONFIG).await?,
        };
        let Some(settled) = file.as_deref().and_then(|file| file.strip_prefix(RECONNECT)) else { return Ok(()) };
        let outdated = self.with_cluster(self.administrator.database, configuration::outdated).await?;
        let retiring = join_all(self.poolers.iter().map(|pooler| pooler.retire_sessions(&outdated, self.drain))).await;
        let are_retired = retiring.into_iter().process_results(|mut retired| retired.all(|is_retired| is_retired))?;
        OptionFuture::from(are_retired.then(|| self.container.write_configuration(settled))).await.transpose().map(drop)
    }

    async fn install(&self, wanted: &[u8], changes: &SettingChanges) -> Result<(), PostgresError> {
        let container = self.container;
        let (checked, previous) = tokio::join!(container.validate_configuration(wanted, "shared_memory_size"), container.read_configuration());
        checked?;
        let previous = previous?;
        let is_due = !changes.reconnect.is_empty() || previous.starts_with(RECONNECT);
        let file = [if is_due { RECONNECT } else { b"" }, wanted].concat();
        let load = async |content: &[u8]| {
            self.with_cluster(self.administrator.database, async |connection| {
                container.write_configuration(content).await?;
                configuration::reload(connection, READY).await
            })
            .await
        };
        match load(&file).await {
            Err(source) if previous != file => PostgresError::cleaned(Err(source), load(&previous).await),
            settled => settled,
        }
    }
}

// --- [OBSERVATION]

async fn answering<T>(ask: impl AsyncFn() -> Result<T, PostgresError>) -> Result<T, PostgresError> {
    let asking = poll(READY, async || match ask().await {
        Err(lost) if lost.is_unreachable() => Ok(Err(lost)),
        answered => answered.map(Ok),
    });
    asking.await?.map_err(|lost| lost.unwrap_or_else(|| PostgresError::refused("server", format_args!("did not answer within {READY:?}"))))
}

async fn free_bytes<const PATHS: usize>(docker: &ProjectClient, container: &str, paths: [&str; PATHS]) -> Result<[Option<u64>; PATHS], PostgresError> {
    let answer = docker.commands(container).exec(["df", "--output=avail", "--block-size=1"].into_iter().chain(paths)).await?;
    Ok(String::from_utf8_lossy(&answer).lines().skip(1).map(|bytes| bytes.trim().parse().ok()).collect_array().unwrap_or([None; PATHS]))
}

pub async fn sample<T: Sample>(docker: &ProjectClient, container: &str) -> Result<T, PostgresError> { Session { commands: &docker.commands(container), .. }.read(T::QUERY.as_bytes()).await }

pub async fn identity(docker: &ProjectClient, container: &str, database: &str) -> Result<Identity, PostgresError> {
    let query = b"SELECT json_build_object('system', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()";
    Session { commands: &docker.commands(container), database, .. }.read(query).await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::archiving::ArchiveClient;
pub use self::capture::Dump;
pub use self::containers::{Storage, readiness};
pub use self::loading::{Admission, rehearse};
pub use self::manifest::ArchivedDatabase;
pub use self::pooler::{PoolerConfiguration, PoolerState};
pub use self::preparation::{Cleared, Preparation, Prepared, ServerCopy, sanitize};
pub use self::programs::OfflineServer;
pub use self::recovery::{IsolatedServer, Reached, RecoveredLogins, RecoveredServer, RecoveryEnd, Successor, SuccessorProgress, SuccessorRecord, UnarchivedWal};
pub use self::restoration::{Restoration, RestoredCopy};
pub use self::router::{MemberAddress, Router, RouterReport, Undrained};
pub use self::schema::Evaluation;
pub use self::standbys::{Commit, Divergence, Joined, Origin, Promoted, ReplicatedServer, Table, Turn, WriterLocks};
pub use self::tls::ServerTls;
