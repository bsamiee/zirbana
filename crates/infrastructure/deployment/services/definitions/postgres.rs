use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready, Signal, Stop};
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::resource::postgres::Setting;
use zirbana_docker::containers::files::Upload;
use zirbana_placement::catalog::Generated;
use zirbana_placement::catalog::postgres::installation::Installation;
use zirbana_placement::catalog::postgres::{InstallationError, POOLER, POOLER_PORT, PORT};

use super::{ServiceDefinition, ServiceMode};

// --- [VALUES] --------------------------------------------------------------------------

pub const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub const USER: (u32, u32) = (999, 999);

pub const PASSWORD: &str = "POSTGRES_PASSWORD";

pub const VOLUME: &str = "/var/lib/postgresql";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn services(instance: &Name, mode: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<ServiceDefinition> {
    const UNKEPT: [&str; 3] = ["fsync=off", "synchronous_commit=off", "full_page_writes=off"];
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERLIST: &str = "/etc/pgbouncer/userlist.txt";
    let password = &secrets[&Generated::Password];
    let unkept: &[&str] = match mode {
        ServiceMode::Deployed => &[],
        ServiceMode::Fixture => &UNKEPT,
    };
    let upload = |path: &str, text: String| Upload { path: path.to_owned(), uid: USER.0, gid: USER.1, bytes: text.into_bytes().into(), .. };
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
    let server = ServiceDefinition {
        command: NEVec::from(("postgres".to_owned(), settings.collect())),
        env: BTreeMap::from([(Generated::Password, (PASSWORD, password.clone()))]),
        port: PORT,
        volume: Some(VOLUME),
        ready: ready(PORT),
        stop: Stop { within: Duration::from_secs(const { NonZero::new(60).unwrap() }), .. },
        ..
    };
    let pgbouncer = ServiceDefinition {
        name: Some(POOLER),
        command: nev!["sh".to_owned(), "-c".to_owned(), format!("ulimit -n \"$(ulimit -Hn)\" && exec pgbouncer {INI}")],
        env: BTreeMap::from([(Generated::Password, ("PGPASSWORD", password.clone()))]),
        user: Some("postgres"),
        port: POOLER_PORT,
        ready: ready(POOLER_PORT),
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(90).unwrap() }) },
        uploads: vec![upload(INI, ini), upload(USERLIST, userlist), upload(LIMITS, String::new())],
        ..
    };
    nev![server, pgbouncer]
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

pub fn configure(server: &mut ServiceDefinition, installation: &Installation, settings: &BTreeMap<String, Setting>) -> Result<(), InstallationError> {
    server.command.extend(installation.parameters(settings)?.into_iter().flat_map(|(name, value)| ["-c".to_owned(), format!("{name}={value}")]));
    Ok(())
}
