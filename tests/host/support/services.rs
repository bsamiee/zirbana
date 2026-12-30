use core::num::NonZero;
use std::io;

use secrecy::SecretString;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::Instance;
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_postgres::{Connection, Hosting, Server};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn database_server(state: &Snapshot) -> io::Result<&Instance> {
    state.services.instances.values().find(|server| recorded_port(server, PORT).is_ok()).ok_or_else(|| io::Error::other("no PostgreSQL server is recorded"))
}

pub(crate) fn recorded_port(held: &Instance, port: NonZero<u16>) -> io::Result<NonZero<u16>> {
    held.members.values().find_map(|member| member.ports.get(&port)).copied().ok_or_else(|| io::Error::other(format!("no loopback port recorded for {port}")))
}

pub(crate) fn secret(held: &Instance, word: Generated) -> io::Result<&SecretString> { held.secrets.get(&word).ok_or_else(|| io::Error::other(format!("no {word} recorded"))) }

pub(crate) fn credential<'record>(held: &'record Instance, share: &str, word: Generated) -> io::Result<&'record SecretString> {
    held.share_secret(share, word).ok_or_else(|| io::Error::other(format!("no {word} recorded for {share}")))
}

pub(crate) fn postgres(held: &Instance) -> io::Result<Server<'_>> {
    let administrator = Connection { port: recorded_port(held, PORT)?, password: secret(held, Generated::Password)?, .. };
    let hosting = Hosting::SelfHosted { pooler: Some(recorded_port(held, POOLER_PORT)?) };
    Ok(Server { administrator, hosting, owner: "tests", concurrency: const { NonZero::new(4).unwrap() }, .. })
}
