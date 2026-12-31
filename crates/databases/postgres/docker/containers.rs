use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::SecretString;
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, containers::exec::Limits};

use super::{Configuration, Container, pooler, standbys, tls, tls::ServerTls};
use crate::installation::{ADMINISTRATOR, PORT};
use crate::{configuration, errors::PostgresError, pgbouncer::OPEN_FILES, pgbouncer::PoolerLimits, roles::Login};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIG: &str = "/etc/postgresql.conf";

pub(super) const VOLUME: &str = "/var/lib/postgresql";

pub(super) const DATA_DIRECTORY: &str = "/var/lib/postgresql/19/docker";

pub(super) const PASSWORD_FILE: &str = "/etc/postgres-password";

pub(super) const ADMINISTRATOR_FILE: &str = "/etc/postgres-administrator";

pub(super) const READY: Duration = Duration::from_mins(1);

pub(super) const STOPPING: Duration = Duration::from_mins(10);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Storage {
    #[default]
    Durable,
    Unsynced,
    Memory,
}

impl Storage {
    pub(super) const fn settings(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Durable => &[],
            Self::Unsynced => &[("fsync", "off"), ("full_page_writes", "off"), ("max_connections", "500")],
            Self::Memory => &[("fsync", "off"), ("full_page_writes", "off"), ("max_connections", "500"), ("synchronous_commit", "off")],
        }
    }

    const fn initialization(self) -> Option<&'static str> {
        match self {
            Self::Durable => None,
            Self::Unsynced | Self::Memory => Some("POSTGRES_INITDB_ARGS=--no-sync"),
        }
    }

    pub(super) fn mount(self, volume: Option<String>) -> Option<Vec<Mount>> {
        let mount = |typ, source| vec![Mount { target: Some(VOLUME.to_owned()), typ: Some(typ), source, ..Mount::default() }];
        match self {
            Self::Durable => volume.map(|volume| mount(MountType::VOLUME, Some(volume))),
            Self::Unsynced => None,
            Self::Memory => Some(mount(MountType::TMPFS, None)),
        }
    }

    fn lifetime(self) -> HostConfig {
        match self {
            Self::Durable => HostConfig::default(),
            Self::Unsynced => HostConfig { restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }), ..HostConfig::default() },
            Self::Memory => HostConfig { auto_remove: Some(true), ..HostConfig::default() },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn upload(path: &str, contents: impl Into<Vec<u8>>) -> Upload { Upload { path: path.to_owned(), owner: FileOwner::Ids(999, 999), bytes: contents.into().into(), .. } }

pub(super) fn settings(data_directory: &str, parameters: &BTreeMap<String, String>) -> Vec<u8> {
    configuration::render(&[&format!("{data_directory}/postgresql.conf"), standbys::SETTINGS, tls::SETTINGS], parameters, &[standbys::LIMITS])
}

pub fn readiness(port: NonZero<u16>, user: &str) -> NEVec<String> {
    nev!["pg_isready".to_owned(), "--host=127.0.0.1".to_owned(), format!("--port={port}"), format!("--username={user}"), "--quiet".to_owned()]
}

pub(super) fn server(data_directory: &str, parameters: &BTreeMap<String, String>, tls: Option<&ServerTls>, overrides: &[(&str, &str)]) -> (Vec<String>, [Upload; 4]) {
    let settled = [("listen_addresses", "*"), ("config_file", CONFIG), ("hba_file", tls::RULES)];
    let options = settled.iter().chain(overrides).flat_map(|(setting, value)| ["-c".to_owned(), format!("{setting}={value}")]);
    let command = iter::once("postgres".to_owned()).chain(options).collect();
    let [encryption, certificate, rules] = tls::server(tls, data_directory);
    (command, [Upload { on_change: UploadChange::Keep, ..upload(CONFIG, settings(data_directory, parameters)) }, encryption, certificate, rules])
}

impl Container<'_> {
    pub async fn administrator(&self) -> Result<Option<(String, SecretString)>, DockerError> {
        let pooler = self.pooler_name();
        let read = async |unit: &str, path: &str| self.docker.read_file(unit, path, Limits { .. }).await;
        if self.docker.container(&pooler).await?.is_some_and(|held| self.docker.project.owns(held.labels()))
            && let Some(file) = read(&pooler, pooler::LOGINS).await?
        {
            return Ok(pooler::users(&String::from_utf8_lossy(&file)).next());
        }
        let primary = self.primary_name();
        let (role, password) = tokio::join!(read(&primary, ADMINISTRATOR_FILE), read(&primary, PASSWORD_FILE));
        Ok(role?.zip(password?).and_then(|(role_bytes, password_bytes)| Some((String::from_utf8(role_bytes).ok()?, String::from_utf8(password_bytes).ok()?.into()))))
    }

    pub(super) fn specs(
        &self,
        (administrator, former): (Login<'_>, Option<Login<'_>>),
        configuration: &Configuration,
        (server_port, pooler_port): (NonZero<u16>, Option<NonZero<u16>>),
        owner: &str,
    ) -> Result<NEVec<ContainerSpec>, PostgresError> {
        let Self { docker, name, data_directory } = *self;
        let HostConfig { auto_remove, restart_policy, .. } = configuration.storage.lifetime();
        let (command, uploads) = server(data_directory, &configuration.parameters()?, configuration.tls.as_ref(), &[]);
        let environment = [format!("PGDATA={data_directory}"), format!("POSTGRES_PASSWORD_FILE={PASSWORD_FILE}")].into_iter().chain(configuration.storage.initialization().map(str::to_owned));
        let archiving = configuration.archiving.as_ref().map(|archiving| archiving.uploads(data_directory)).transpose()?;
        let uploads = uploads.into_iter().chain(super::administration::bootstrap(administrator, former, owner)).chain(archiving.into_iter().flatten()).collect();
        let host = HostConfig {
            mounts: configuration.storage.mount(Some(self.primary_name())),
            auto_remove,
            restart_policy: configuration.membership.as_ref().map(|_| RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }).or_else(|| restart_policy.clone()),
            init: Some(true),
            shm_size: i64::try_from(configuration.rounded_memory_bytes().unwrap_or(1 << 30)).ok(),
            ..HostConfig::default()
        };
        let primary = ContainerSpec::service(&docker.project, name, configuration.image.clone(), &[(PORT, Some(server_port))], ContainerCreateBody {
            cmd: Some(command),
            env: Some(environment.collect()),
            stop_timeout: i64::try_from(STOPPING.as_secs()).ok(),
            host_config: Some(host),
            ..ContainerCreateBody::default()
        });
        let probe = Probe { check: Some(Check::Command(readiness(PORT, ADMINISTRATOR))), within: READY, .. };
        let primary = ContainerSpec { started: configuration.membership.is_none(), probe, uploads, ..primary };
        let limits = PoolerLimits { clients: OPEN_FILES / 2, ..PoolerLimits::default() };
        let files = self.pooler_files(administrator, former).into_iter().chain([upload(pooler::LIMITS, limits.to_string())]);
        let lifetime = ContainerCreateBody { host_config: Some(HostConfig { auto_remove, restart_policy, ..HostConfig::default() }), ..ContainerCreateBody::default() };
        let pooler = self.pooler_spec(configuration.image.clone(), pooler_port, ADMINISTRATOR, files.chain(tls::pooler(configuration.tls.as_ref(), ["all"])), lifetime);
        Ok(nev![primary, pooler])
    }

    pub(super) fn pooler_files(&self, active: Login<'_>, former: Option<Login<'_>>) -> [Upload; 2] {
        let logins = || iter::once(active).chain(former);
        let databases = format!("* = host={} port={PORT} auth_user={}", self.name, active.user);
        let own = format!("auth_dbname = {ADMINISTRATOR}\npool_mode = transaction\nserver_login_retry = 1\n");
        [pooler::user_list(logins()), pooler::settings(databases, logins().map(|login| login.user).format(","), own)].map(|file| Upload { on_change: UploadChange::Keep, ..file })
    }
}
