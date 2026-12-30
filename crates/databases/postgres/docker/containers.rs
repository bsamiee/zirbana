use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, ResourcesUlimits, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, containers::exec::Limits};

use super::{Configuration, Container, standbys, tls, tls::ServerTls};
use crate::installation::{ADMINISTRATOR, POOLER, POOLER_PORT, PORT};
use crate::{configuration, errors::PostgresError, pgbouncer::PoolerLimits};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIG: &str = "/etc/postgresql.conf";

pub(super) const VOLUME: &str = "/var/lib/postgresql";

pub(super) const DATA_DIRECTORY: &str = "/var/lib/postgresql/19/docker";

pub(super) const LIMITS: &str = "/etc/pgbouncer/limits.ini";

const INI: &str = "/etc/pgbouncer/pgbouncer.ini";

const USERS: &str = "/etc/pgbouncer/userlist.txt";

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
    configuration::render(&[&format!("{data_directory}/postgresql.conf"), standbys::SETTINGS, tls::SETTINGS], parameters)
}

#[must_use]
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
        let read = async |unit: &str, path: &str| self.docker.read_file(&self.project.namespace, unit, path, Limits { .. }).await;
        if self.docker.container(&pooler).await?.is_some_and(|held| self.project.owns(held.labels()))
            && let Some(file) = read(&pooler, USERS).await?
        {
            let entry = str::from_utf8(&file).ok().and_then(|text| text.lines().next());
            let fields = entry.and_then(|line| line.strip_prefix('"')?.strip_suffix('"')?.split_once("\" \""));
            return Ok(fields.map(|(name, password)| (name.replace("\"\"", "\""), password.replace("\"\"", "\"").into())));
        }
        let primary = self.primary_name();
        let (role, password) = tokio::join!(read(&primary, ADMINISTRATOR_FILE), read(&primary, PASSWORD_FILE));
        Ok(role?.zip(password?).and_then(|(role_bytes, password_bytes)| Some((String::from_utf8(role_bytes).ok()?, String::from_utf8(password_bytes).ok()?.into()))))
    }

    pub(super) fn specs(
        &self,
        (administrator, former): ((&str, &SecretString), Option<(&str, &SecretString)>),
        configuration: &Configuration,
        (server_port, pooler_port): (NonZero<u16>, Option<NonZero<u16>>),
        owner: &str,
    ) -> Result<NEVec<ContainerSpec>, PostgresError> {
        let Self { project, name, data_directory, .. } = *self;
        let spec = |alias: &str, ports: (NonZero<u16>, Option<NonZero<u16>>), uploads: Vec<Upload>, body: ContainerCreateBody| {
            let (HostConfig { auto_remove, restart_policy, .. }, host) = (configuration.storage.lifetime(), body.host_config.unwrap_or_default());
            let host = HostConfig { auto_remove, restart_policy: host.restart_policy.clone().or(restart_policy), init: Some(true), ..host };
            let service = ContainerSpec::service(project, alias, configuration.image.clone(), &[ports], ContainerCreateBody { host_config: Some(host), ..body });
            ContainerSpec { probe: Probe { check: Some(Check::Command(readiness(ports.0, ADMINISTRATOR))), within: READY, .. }, uploads, ..service }
        };
        let (command, uploads) = server(data_directory, &configuration.parameters()?, configuration.tls.as_ref(), &[]);
        let environment = [format!("PGDATA={data_directory}"), format!("POSTGRES_PASSWORD_FILE={PASSWORD_FILE}")].into_iter().chain(configuration.storage.initialization().map(str::to_owned));
        let archiving = configuration.archiving.as_ref().map(|archiving| archiving.uploads(data_directory)).transpose()?;
        let uploads = uploads.into_iter().chain(super::administration::bootstrap(administrator, former, owner)).chain(archiving.into_iter().flatten()).collect();
        let host = HostConfig {
            mounts: configuration.storage.mount(Some(self.primary_name())),
            restart_policy: configuration.membership.as_ref().map(|_| RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }),
            shm_size: i64::try_from(configuration.rounded_memory_bytes().unwrap_or(1 << 30)).ok(),
            ..HostConfig::default()
        };
        let primary = spec(name, (PORT, Some(server_port)), uploads, ContainerCreateBody {
            cmd: Some(command),
            env: Some(environment.collect()),
            stop_timeout: i64::try_from(STOPPING.as_secs()).ok(),
            host_config: Some(host),
            ..ContainerCreateBody::default()
        });
        let primary = ContainerSpec { started: configuration.membership.is_none(), ..primary };
        let descriptors = i64::try_from(Container::OPEN_FILES).ok();
        let limits = PoolerLimits { clients: Container::OPEN_FILES / 2, ..PoolerLimits::default() };
        let files = self.pooler_files(administrator, former).into_iter().chain([upload(LIMITS, limits.to_string())]).chain(tls::pooler(configuration.tls.as_ref(), ["all"])).collect();
        let pooler = spec(&format!("{name}-{POOLER}"), (POOLER_PORT, pooler_port), files, ContainerCreateBody {
            cmd: Some(["pgbouncer", INI].map(str::to_owned).into()),
            user: Some("postgres".to_owned()),
            stop_signal: Some("SIGINT".to_owned()),
            stop_timeout: Some(90),
            host_config: Some(HostConfig { ulimits: Some(vec![ResourcesUlimits { name: Some("nofile".to_owned()), soft: descriptors, hard: descriptors }]), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        });
        Ok(nev![primary, pooler])
    }

    pub(super) fn pooler_files(&self, active: (&str, &SecretString), previous: Option<(&str, &SecretString)>) -> [Upload; 2] {
        let (primary, administrator) = (self.name, active.0);
        let admins = iter::once(active).chain(previous).map(|(name, _)| name).format(",");
        let ini = format!(
            "[databases]
* = host={primary} port={PORT} auth_user={administrator}

[pgbouncer]
listen_addr = *
%include {}
auth_file = {USERS}
auth_dbname = {ADMINISTRATOR}
admin_users = {admins}
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
track_extra_parameters = statement_timeout, lock_timeout, transaction_timeout, idle_in_transaction_session_timeout, jit
server_login_retry = 1
tcp_keepidle = 5
tcp_keepintvl = 2
tcp_keepcnt = 3
tcp_user_timeout = 10000
dns_max_ttl = 1
dns_nxdomain_ttl = 1
%include {LIMITS}
",
            tls::POOLER_SETTINGS
        );
        let quoted = |text: &str| text.replace('"', "\"\"");
        let users = iter::once(active).chain(previous).format_with("", |(name, secret), write| write(&format_args!("\"{}\" \"{}\"\n", quoted(name), quoted(secret.expose_secret())))).to_string();
        [upload(USERS, users), upload(INI, ini)].map(|file| Upload { on_change: UploadChange::Keep, ..file })
    }
}
