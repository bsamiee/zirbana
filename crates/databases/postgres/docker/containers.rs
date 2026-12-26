use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, ResourcesUlimits};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{
    ContainerSpec, DockerError,
    containers::{exec::Limits, labels},
};

use super::{Configuration, Container};
use crate::installation::{ADMINISTRATOR, POOLER, POOLER_PORT, PORT};
use crate::pgbouncer::PoolerLimits;
use crate::{configuration, errors::PostgresError};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIG: &str = "/etc/postgresql.conf";

pub(super) const DATA: &str = "/var/lib/postgresql/19/docker";

pub(super) const LIMITS: &str = "/etc/pgbouncer/limits.ini";

const INI: &str = "/etc/pgbouncer/pgbouncer.ini";

const USERS: &str = "/etc/pgbouncer/userlist.txt";

pub(super) const PASSWORD: &str = "POSTGRES_PASSWORD";

pub(super) const PASSWORD_FILE: &str = "/etc/postgres-password";

pub(super) const ADMINISTRATOR_FILE: &str = "/etc/postgres-administrator";

pub(super) const READY: Duration = Duration::from_mins(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn upload(path: &str, contents: impl Into<Vec<u8>>) -> Upload { Upload { path: path.to_owned(), uid: 999, gid: 999, bytes: contents.into().into(), .. } }

pub(super) fn settings(parameters: &BTreeMap<String, String>) -> Vec<u8> { configuration::render(&format!("{DATA}/postgresql.conf"), parameters) }

#[must_use]
pub fn readiness(port: NonZero<u16>) -> NEVec<String> { nev!["pg_isready".to_owned(), "--host=127.0.0.1".to_owned(), format!("--port={port}"), "--quiet".to_owned()] }

pub(super) fn storage(volume: Option<String>) -> Mount {
    let typ = if volume.is_some() { MountType::VOLUME } else { MountType::TMPFS };
    Mount { target: Some("/var/lib/postgresql".to_owned()), typ: Some(typ), source: volume, ..Mount::default() }
}

pub(super) fn server(password: &SecretString, parameters: &BTreeMap<String, String>, disposable: Option<&[&str]>) -> (ContainerCreateBody, Vec<Upload>) {
    const HBA: &str = "/etc/pg_hba.conf";
    let [config_file, hba_file] = [("config_file", CONFIG), ("hba_file", HBA)].map(|(setting, path)| format!("{setting}={path}"));
    let unsynced = ["fsync=off", "synchronous_commit=off", "full_page_writes=off", "shared_buffers=128MB", "huge_pages=off"];
    let stated = ["listen_addresses=*", &config_file, &hba_file].into_iter().chain(disposable.into_iter().flat_map(|settings| unsynced.iter().chain(settings).copied()));
    let body = ContainerCreateBody {
        cmd: Some(iter::once("postgres".to_owned()).chain(stated.flat_map(|setting| ["-c".to_owned(), setting.to_owned()])).collect()),
        env: Some(iter::once(format!("{PASSWORD}={}", password.expose_secret())).chain(disposable.map(|_| "POSTGRES_INITDB_ARGS=--no-sync".to_owned())).collect()),
        stop_timeout: Some(600),
        ..ContainerCreateBody::default()
    };
    let file = Upload { on_change: UploadChange::Keep, ..upload(CONFIG, settings(parameters)) };
    (body, vec![file, upload(HBA, format!("include {DATA}/pg_hba.conf\nhost all all all scram-sha-256\n"))])
}

impl Container<'_> {
    pub async fn administrator(&self) -> Result<Option<(String, SecretString)>, DockerError> {
        let pooler = self.pooler_name();
        let read = async |unit: &str, path: &str| self.docker.read_file(&self.project.namespace, unit, path, Limits { .. }).await;
        if self.docker.container(&pooler).await?.is_some_and(|held| self.project.owns(labels(&held)))
            && let Some(file) = read(&pooler, USERS).await?
        {
            let entry = str::from_utf8(&file).ok().and_then(|text| text.lines().next());
            let fields = entry.and_then(|line| line.strip_prefix('"')?.strip_suffix('"')?.split_once("\" \""));
            return Ok(fields.map(|(name, password)| (name.to_owned(), password.replace("\"\"", "\"").into())));
        }
        let primary = self.primary_name();
        let (role, password) = tokio::join!(read(&primary, ADMINISTRATOR_FILE), read(&primary, PASSWORD_FILE));
        Ok(role?.zip(password?).and_then(|(role_bytes, password_bytes)| Some((String::from_utf8(role_bytes).ok()?, String::from_utf8(password_bytes).ok()?.into()))))
    }

    pub(super) fn specs(
        &self,
        (administrator, former): ((&str, &SecretString), Option<(&str, &SecretString)>),
        configuration: &Configuration,
        published: Option<(NonZero<u16>, Option<NonZero<u16>>, &str)>,
        keeps_data: bool,
    ) -> Result<NEVec<ContainerSpec>, PostgresError> {
        let Self { project, name, .. } = *self;
        let spec = |alias: &str, ports: (NonZero<u16>, Option<NonZero<u16>>), uploads: Vec<Upload>, body: ContainerCreateBody| {
            let host = HostConfig { auto_remove: (!keeps_data).then_some(true), init: Some(true), ..body.host_config.unwrap_or_default() };
            let service = ContainerSpec::service(project, alias, configuration.image.clone(), &[ports], ContainerCreateBody { host_config: Some(host), ..body });
            ContainerSpec { probe: Probe { check: Some(Check::Command(readiness(ports.0))), within: READY, .. }, uploads, ..service }
        };
        let (mut body, mut uploads) = server(administrator.1, &configuration.parameters()?, (!keeps_data).then_some(&[][..]));
        if let Some((_, _, owner)) = published {
            body.env = Some(vec![format!("{PASSWORD}_FILE={PASSWORD_FILE}")]);
            uploads.extend(super::administration::bootstrap(administrator, former, owner));
        }
        let host = HostConfig {
            mounts: Some(vec![storage(keeps_data.then(|| self.primary_name()))]),
            shm_size: i64::try_from(configuration.rounded_memory_bytes().unwrap_or(1 << 30)).ok(),
            ..HostConfig::default()
        };
        let primary = spec(name, (PORT, published.map(|(server, ..)| server)), uploads, ContainerCreateBody { host_config: Some(host), ..body });
        let descriptors = i64::try_from(Container::OPEN_FILES).ok();
        let limits = PoolerLimits { clients: Container::OPEN_FILES / 2, ..PoolerLimits::default() };
        let files = self.pooler_files(administrator, former).into_iter().chain([upload(LIMITS, limits.to_string())]).collect();
        let pooler = spec(&format!("{name}-{POOLER}"), (POOLER_PORT, published.and_then(|(_, pooler, _)| pooler)), files, ContainerCreateBody {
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
auth_type = scram-sha-256
auth_file = {USERS}
auth_dbname = {ADMINISTRATOR}
admin_users = {admins}
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
track_extra_parameters = statement_timeout, lock_timeout, transaction_timeout, idle_in_transaction_session_timeout, jit
server_login_retry = 1
dns_max_ttl = 1
dns_nxdomain_ttl = 1
%include {LIMITS}
"
        );
        let users =
            iter::once(active).chain(previous).format_with("", |(name, secret), write| write(&format_args!("\"{name}\" \"{}\"\n", secret.expose_secret().split('"').format("\"\"")))).to_string();
        [upload(USERS, users), upload(INI, ini)].map(|file| Upload { on_change: UploadChange::Keep, ..file })
    }
}
