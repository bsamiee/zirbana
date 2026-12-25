use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Project};

use super::Configuration;
use crate::configuration::SettingsFile;
use crate::pgbouncer;
use crate::server::PORT;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONFIG: &str = "/etc/postgresql.conf";

const HBA: &str = "/etc/pg_hba.conf";

pub(super) const INHERITED: &str = "/var/lib/postgresql/19/docker/postgresql.conf";

pub(super) const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub(super) const PASSWORD: &str = "POSTGRES_PASSWORD";

pub(super) const READY: Duration = Duration::from_mins(1);

pub(super) const SETTINGS_FILE: SettingsFile<'static> = SettingsFile { revision_setting: "configuration.revision" };

const DISPOSABLE: [&str; 5] = ["fsync=off", "synchronous_commit=off", "full_page_writes=off", "shared_buffers=128MB", "huge_pages=off"];

pub(super) const USER: u32 = 999;

const VOLUME: &str = "/var/lib/postgresql";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn pooler(project: &Project, name: &str) -> String { project.container_name(format_args!("{name}-{}", pgbouncer::NAME)) }

pub(super) fn upload(path: &str, contents: impl Into<Vec<u8>>) -> Upload { Upload { path: path.to_owned(), uid: USER, gid: USER, bytes: contents.into().into(), .. } }

#[must_use]
pub fn readiness(port: NonZero<u16>) -> NEVec<String> {
    let host = match port {
        pgbouncer::PORT => "--host=127.0.0.1",
        _ => "--host=/var/run/postgresql",
    };
    let words = ["--no-align", "--tuples-only", "--username=postgres", "--set=ON_ERROR_STOP=1"];
    let is_primary = "--command=select 1 / (current_setting('listen_addresses') <> '' and not pg_is_in_recovery() and not current_setting('transaction_read_only')::boolean)::int";
    NEVec::from(("psql".to_owned(), iter::once(host).chain(words).chain([is_primary]).map(str::to_owned).chain([format!("--port={port}")]).collect()))
}

pub(super) fn server(password: &SecretString, settings: &BTreeMap<String, String>, shared: u64, disposable: Option<&[&str]>) -> (ContainerCreateBody, Vec<Upload>) {
    let [config_file, hba_file] = [("config_file", CONFIG), ("hba_file", HBA)].map(|(setting, path)| format!("{setting}={path}"));
    let stated = ["listen_addresses=*", &config_file, &hba_file].into_iter().chain(disposable.into_iter().flat_map(|stated| DISPOSABLE.iter().chain(stated).copied()));
    let storage = Mount { target: Some(VOLUME.to_owned()), typ: Some(if disposable.is_some() { MountType::TMPFS } else { MountType::VOLUME }), ..Mount::default() };
    let body = ContainerCreateBody {
        cmd: Some(iter::once("postgres".to_owned()).chain(stated.flat_map(|setting| ["-c".to_owned(), setting.to_owned()])).collect()),
        env: Some(iter::once(format!("{PASSWORD}={}", password.expose_secret())).chain(disposable.map(|_| "POSTGRES_INITDB_ARGS=--no-sync".to_owned())).collect()),
        stop_timeout: Some(60),
        host_config: Some(HostConfig { mounts: Some(vec![storage]), shm_size: i64::try_from(shared).ok(), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let access = "include /var/lib/postgresql/19/docker/pg_hba.conf\nhost all all all scram-sha-256\n";
    (body, vec![Upload { on_change: UploadChange::Keep, ..upload(CONFIG, SETTINGS_FILE.render(INHERITED, settings)) }, upload(HBA, access)])
}

pub(super) fn specs((project, name, password): (&Project, &str, &SecretString), configuration: &Configuration<'_>, published: Option<(NonZero<u16>, Option<NonZero<u16>>)>) -> NEVec<ContainerSpec> {
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERS: &str = "/etc/pgbouncer/userlist.txt";
    let disposable = published.is_none();
    let secret = password.expose_secret();
    let spec = |alias: &str, ports: (NonZero<u16>, Option<NonZero<u16>>), uploads: Vec<Upload>, body: ContainerCreateBody| {
        let host = HostConfig { auto_remove: disposable.then_some(true), init: Some(true), ..body.host_config.unwrap_or_default() };
        let service = ContainerSpec::service(project, alias, configuration.image.clone(), &[ports], ContainerCreateBody { host_config: Some(host), ..body });
        ContainerSpec { probe: Probe { check: Some(Check::Command(readiness(ports.0))), within: READY }, uploads, ..service }
    };
    let (mut body, uploads) = server(password, &configuration.parameters(), configuration.planned().unwrap_or(1 << 30), disposable.then_some(&[]));
    body.host_config.iter_mut().flat_map(|host| host.mounts.iter_mut().flatten()).filter(|_| !disposable).for_each(|mount| mount.source = Some(project.container_name(name)));
    let primary = spec(name, (PORT, published.map(|(server, _)| server)), uploads, body);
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
server_login_retry = 1
%include {LIMITS}
"
    );
    let pooler = spec(
        &format!("{name}-{}", pgbouncer::NAME),
        (pgbouncer::PORT, published.and_then(|(_, pooler)| pooler)),
        vec![upload(INI, ini), upload(USERS, format!("\"postgres\" \"{}\"\n", secret.replace('"', "\"\""))), upload(LIMITS, "")],
        ContainerCreateBody {
            cmd: Some(vec!["sh".to_owned(), "-c".to_owned(), format!("ulimit -n \"$(ulimit -Hn)\" && exec pgbouncer {INI}")]),
            env: Some(vec![format!("PGPASSWORD={secret}")]),
            user: Some("postgres".to_owned()),
            stop_signal: Some("SIGINT".to_owned()),
            stop_timeout: Some(90),
            ..ContainerCreateBody::default()
        },
    );
    nev![primary, pooler]
}
