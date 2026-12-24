use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::MountType;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use zirbana::app::process::{Probe, Ready, Signal, Stop};
use zirbana::quantities::Duration;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{POOLER, POOLER_PORT, PORT};

use super::upload;
use crate::services::containers::ServiceContainer;
use crate::services::{ContainerRequest, ServiceMode};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub(super) const USER: (u32, u32) = (999, 999);

pub(crate) const PASSWORD: &str = "POSTGRES_PASSWORD";

pub(super) const VOLUME: &str = "/var/lib/postgresql";

pub(super) const DISPOSABLE_SETTINGS: [&str; 3] = ["fsync=off", "synchronous_commit=off", "full_page_writes=off"];

pub(super) const INITDB_ARGS: (&str, &str) = ("POSTGRES_INITDB_ARGS", "--no-sync");

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn containers(ContainerRequest { instance, mode, secrets, .. }: ContainerRequest<'_>) -> NEVec<ServiceContainer> {
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERLIST: &str = "/etc/pgbouncer/userlist.txt";
    let password = &secrets[&Generated::Password];
    let unkept: &[&str] = match mode {
        ServiceMode::Deployed => &[],
        ServiceMode::Fixture => &DISPOSABLE_SETTINGS,
    };
    let ini = format!(
        "[databases]
* = host={instance} port={PORT}

[pgbouncer]
listen_addr = *
auth_type = scram-sha-256
auth_file = {USERLIST}
auth_user = postgres
auth_dbname = postgres
admin_users = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
%include {LIMITS}
"
    );
    let settings = iter::chain(["listen_addresses=*"], unkept.iter().copied()).flat_map(|setting| ["-c", setting]).map(str::to_owned);
    let userlist = format!("\"postgres\" \"{}\"\n", password.expose_secret().replace('"', "\"\""));
    let uploads: [(&str, String); 3] = [(INI, ini), (USERLIST, userlist), (LIMITS, String::new())];
    let server = ServiceContainer {
        command: NEVec::from(("postgres".to_owned(), settings.collect())),
        env: BTreeMap::from([(Generated::Password, (PASSWORD, password.clone()))]),
        variables: match mode {
            ServiceMode::Deployed => &[],
            ServiceMode::Fixture => &[INITDB_ARGS],
        },
        port: PORT,
        storage: mode.storage(VOLUME, Some(MountType::TMPFS)),
        ready: ready(PORT),
        stop: Stop { within: Duration::from_secs(const { NonZero::new(60).unwrap() }), .. },
        ..
    };
    let pooler = ServiceContainer {
        name: Some(POOLER),
        command: nev!["sh".to_owned(), "-c".to_owned(), format!("ulimit -n \"$(ulimit -Hn)\" && exec pgbouncer {INI}")],
        env: BTreeMap::from([(Generated::Password, ("PGPASSWORD", password.clone()))]),
        user: Some("postgres"),
        port: POOLER_PORT,
        ready: ready(POOLER_PORT),
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(90).unwrap() }) },
        uploads: uploads.into_iter().map(|(path, text)| upload(path, text.into_bytes())).collect(),
        ..
    };
    nev![server, pooler]
}

pub(super) fn ready(port: NonZero<u16>) -> Ready<NonZero<u16>> {
    let host = match port {
        POOLER_PORT => "--host=127.0.0.1",
        _ => "--host=/var/run/postgresql",
    };
    let probe = Probe::Exec(nev![
        "psql".to_owned(),
        host.to_owned(),
        format!("--port={port}"),
        "--username=postgres".to_owned(),
        "--no-align".to_owned(),
        "--tuples-only".to_owned(),
        "--set=ON_ERROR_STOP=1".to_owned(),
        "--command=select 1 / (current_setting('listen_addresses') <> '' and not pg_is_in_recovery() and not current_setting('transaction_read_only')::boolean)::int".to_owned()
    ]);
    Ready::Probe { probe, .. }
}
