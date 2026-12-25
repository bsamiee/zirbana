use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, Mount, MountType, NetworkingConfig, PortBinding, ResourcesUlimits, RestartPolicy, RestartPolicyNameEnum};
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Project};

use super::{Configuration, Container};
use crate::configuration::SettingsFile;
use crate::pgbouncer::{self, PoolerLimits};
use crate::server::PORT;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIG: &str = "/etc/postgresql.conf";

const HBA: &str = "/etc/pg_hba.conf";

const DATA: &str = "/var/lib/postgresql/19/docker";

pub(super) const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub(super) const PASSWORD: &str = "POSTGRES_PASSWORD";

pub(super) const READY: Duration = Duration::from_mins(1);

const STOP: Duration = Duration::from_mins(10);

pub(super) const SETTINGS_FILE: SettingsFile<'static> = SettingsFile { revision_setting: "configuration.revision" };

const DISPOSABLE: [&str; 5] = ["fsync=off", "synchronous_commit=off", "full_page_writes=off", "shared_buffers=128MB", "huge_pages=off"];

pub(super) const USER: u32 = 999;

pub(super) const VOLUME: &str = "/var/lib/postgresql";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) enum Storage<'server> {
    Volume(String),
    Memory { settings: &'server [&'server str] },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn pooler(project: &Project, name: &str) -> String { project.container_name(format_args!("{name}-{}", pgbouncer::NAME)) }

pub(super) fn upload(path: &str, contents: impl Into<Vec<u8>>) -> Upload { Upload { path: path.to_owned(), uid: USER, gid: USER, bytes: contents.into().into(), .. } }

pub(super) fn settings(parameters: &BTreeMap<String, String>) -> Vec<u8> { SETTINGS_FILE.render(&format!("{DATA}/postgresql.conf"), parameters) }

#[must_use]
pub fn readiness(port: NonZero<u16>) -> NEVec<String> {
    let words = ["--no-psqlrc", "--host=127.0.0.1", &format!("--port={port}"), "--username=postgres", "--command=begin read write; commit"].map(str::to_owned);
    NEVec::from(("psql".to_owned(), words.into()))
}

pub(super) fn server(password: &SecretString, parameters: &BTreeMap<String, String>, shared: u64, storage: Storage<'_>) -> (ContainerCreateBody, Vec<Upload>) {
    let (typ, source, disposable) = match storage {
        Storage::Volume(name) => (MountType::VOLUME, Some(name), None),
        Storage::Memory { settings } => (MountType::TMPFS, None, Some(settings)),
    };
    let [config_file, hba_file] = [("config_file", CONFIG), ("hba_file", HBA)].map(|(setting, path)| format!("{setting}={path}"));
    let stated = ["listen_addresses=*", &config_file, &hba_file].into_iter().chain(disposable.into_iter().flat_map(|settings| DISPOSABLE.iter().chain(settings).copied()));
    let body = ContainerCreateBody {
        cmd: Some(iter::once("postgres".to_owned()).chain(stated.flat_map(|setting| ["-c".to_owned(), setting.to_owned()])).collect()),
        env: Some(iter::once(format!("{PASSWORD}={}", password.expose_secret())).chain(disposable.map(|_| "POSTGRES_INITDB_ARGS=--no-sync".to_owned())).collect()),
        stop_timeout: i64::try_from(STOP.as_secs()).ok(),
        host_config: Some(HostConfig {
            mounts: Some(vec![Mount { target: Some(VOLUME.to_owned()), typ: Some(typ), source, ..Mount::default() }]),
            shm_size: i64::try_from(shared).ok(),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    let access = format!("include {DATA}/pg_hba.conf\nhost all all all scram-sha-256\n");
    (body, vec![Upload { on_change: UploadChange::Keep, ..upload(CONFIG, settings(parameters)) }, upload(HBA, access)])
}

pub(super) fn specs((project, name, password): (&Project, &str, &SecretString), configuration: &Configuration<'_>, published: Option<(NonZero<u16>, Option<NonZero<u16>>)>) -> NEVec<ContainerSpec> {
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERS: &str = "/etc/pgbouncer/userlist.txt";
    let disposable = published.is_none();
    let secret = password.expose_secret();
    let network = project.network().name;
    let spec = |alias: String, (port, listen): (NonZero<u16>, Option<NonZero<u16>>), uploads: Vec<Upload>, body: ContainerCreateBody| {
        let target = format!("{port}/tcp");
        let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: listen.map(|listen| listen.to_string()) };
        let restart = if disposable { RestartPolicyNameEnum::NO } else { RestartPolicyNameEnum::UNLESS_STOPPED };
        let host = HostConfig {
            port_bindings: Some(HashMap::from([(target.clone(), Some(vec![binding]))])),
            network_mode: Some(network.clone()),
            restart_policy: Some(RestartPolicy { name: Some(restart), maximum_retry_count: Some(0) }),
            auto_remove: disposable.then_some(true),
            init: Some(true),
            ..body.host_config.unwrap_or_default()
        };
        ContainerSpec {
            project: project.clone(),
            name: project.container_name(&alias),
            identity: alias.clone(),
            image: configuration.image.clone(),
            body: ContainerCreateBody {
                exposed_ports: Some(vec![target]),
                networking_config: Some(NetworkingConfig {
                    endpoints_config: Some(HashMap::from([(network.clone(), EndpointSettings { aliases: Some(vec![alias]), ..EndpointSettings::default() })])),
                }),
                host_config: Some(host),
                ..body
            },
            probe: Probe { check: Some(Check::Command(readiness(port))), within: READY },
            uploads,
            ..
        }
    };
    let storage = if disposable { Storage::Memory { settings: &[] } } else { Storage::Volume(project.container_name(name)) };
    let (body, uploads) = server(password, &configuration.parameters(), configuration.planned().unwrap_or(1 << 30), storage);
    let primary = spec(name.to_owned(), (PORT, published.map(|(server, _)| server)), uploads, body);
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
        format!("{name}-{}", pgbouncer::NAME),
        (pgbouncer::PORT, published.and_then(|(_, pooler)| pooler)),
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
    nev![primary, pooler]
}
