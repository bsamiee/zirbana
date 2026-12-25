use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, ResourcesUlimits};
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Project};

use super::{Configuration, Container};
use crate::configuration;
use crate::errors::PostgresError;
use crate::installation::{POOLER, POOLER_PORT, PORT};
use crate::pgbouncer::PoolerLimits;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIG: &str = "/etc/postgresql.conf";

pub(super) const DATA: &str = "/var/lib/postgresql/19/docker";

pub(super) const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub(super) const PASSWORD: &str = "POSTGRES_PASSWORD=";

pub(super) const READY: Duration = Duration::from_mins(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn upload(path: &str, contents: impl Into<Vec<u8>>) -> Upload { Upload { path: path.to_owned(), uid: 999, gid: 999, bytes: contents.into().into(), .. } }

pub(super) fn settings(parameters: &BTreeMap<String, String>) -> Vec<u8> { configuration::render(&format!("{DATA}/postgresql.conf"), parameters) }

#[must_use]
pub fn readiness(port: NonZero<u16>) -> NEVec<String> {
    let words = ["--no-psqlrc", "--host=127.0.0.1", &format!("--port={port}"), "--username=postgres", "--command=begin read write; commit"].map(str::to_owned);
    NEVec::from(("psql".to_owned(), words.into()))
}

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
        env: Some(iter::once(format!("{PASSWORD}{}", password.expose_secret())).chain(disposable.map(|_| "POSTGRES_INITDB_ARGS=--no-sync".to_owned())).collect()),
        stop_timeout: Some(600),
        ..ContainerCreateBody::default()
    };
    let file = Upload { on_change: UploadChange::Keep, ..upload(CONFIG, settings(parameters)) };
    (body, vec![file, upload(HBA, format!("include {DATA}/pg_hba.conf\nhost all all all scram-sha-256\n"))])
}

impl Container<'_> {
    pub(super) fn specs(
        &self,
        password: &SecretString,
        configuration: &Configuration<'_>,
        published: Option<(NonZero<u16>, Option<NonZero<u16>>)>,
        keeps_data: bool,
    ) -> Result<NEVec<ContainerSpec>, PostgresError> {
        const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
        const USERS: &str = "/etc/pgbouncer/userlist.txt";
        let Self { project, name, .. } = *self;
        let secret = password.expose_secret();
        let spec = |alias: &str, ports: (NonZero<u16>, Option<NonZero<u16>>), uploads: Vec<Upload>, body: ContainerCreateBody| {
            let host = HostConfig { auto_remove: (!keeps_data).then_some(true), init: Some(true), ..body.host_config.unwrap_or_default() };
            let service = ContainerSpec::service(project, alias, configuration.image.clone(), &[ports], ContainerCreateBody { host_config: Some(host), ..body });
            ContainerSpec { probe: Probe { check: Some(Check::Command(readiness(ports.0))), within: READY, .. }, uploads, ..service }
        };
        let (body, uploads) = server(password, &configuration.parameters()?, (!keeps_data).then_some(&[][..]));
        let host = HostConfig {
            mounts: Some(vec![storage(keeps_data.then(|| self.unit()))]),
            shm_size: i64::try_from(configuration.planned().unwrap_or(1 << 30)).ok(),
            ..HostConfig::default()
        };
        let primary = spec(name, (PORT, published.map(|(server, _)| server)), uploads, ContainerCreateBody { host_config: Some(host), ..body });
        let ini = format!(
            "[databases]
* = host={name} port={PORT}

[pgbouncer]
listen_addr = *
auth_type = scram-sha-256
auth_file = {USERS}
auth_user = postgres
auth_dbname = postgres
admin_users = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
track_extra_parameters = statement_timeout, lock_timeout, transaction_timeout, idle_in_transaction_session_timeout, jit
server_login_retry = 1
dns_max_ttl = 1
dns_nxdomain_ttl = 1
%include {LIMITS}
"
        );
        let descriptors = i64::try_from(Container::OPEN_FILES).ok();
        let limits = PoolerLimits { clients: Container::OPEN_FILES / 2, ..PoolerLimits::default() };
        let pooler = spec(
            &format!("{name}-{POOLER}"),
            (POOLER_PORT, published.and_then(|(_, pooler)| pooler)),
            vec![upload(INI, ini), upload(USERS, format!("\"postgres\" \"{}\"\n", secret.replace('"', "\"\""))), upload(LIMITS, limits.to_string())],
            ContainerCreateBody {
                cmd: Some(["pgbouncer", INI].map(str::to_owned).into()),
                env: Some(vec![format!("PGPASSWORD={secret}")]),
                user: Some("postgres".to_owned()),
                stop_signal: Some("SIGINT".to_owned()),
                stop_timeout: Some(90),
                host_config: Some(HostConfig { ulimits: Some(vec![ResourcesUlimits { name: Some("nofile".to_owned()), soft: descriptors, hard: descriptors }]), ..HostConfig::default() }),
                ..ContainerCreateBody::default()
            },
        );
        Ok(nev![primary, pooler])
    }
}
