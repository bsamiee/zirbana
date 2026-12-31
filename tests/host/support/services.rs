use core::num::NonZero;
use std::io;

use secrecy::SecretString;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::Instance;
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_postgres::{Connection, Hosting, Server};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn database_server(state: &Snapshot) -> io::Result<&Instance> {
    state.services.instances.values().find(|server| recorded_port(server, PORT).is_ok()).ok_or_else(|| io::Error::other("no PostgreSQL server is recorded"))
}

pub(crate) fn recorded_port(held: &Instance, port: NonZero<u16>) -> io::Result<NonZero<u16>> {
    let pooler = held.poolers.values().next().filter(|_| port == POOLER_PORT).map(|pooler| pooler.port);
    held.members.values().find_map(|member| member.ports.get(&port)).copied().or(pooler).ok_or_else(|| io::Error::other(format!("no loopback port recorded for {port}")))
}

pub(crate) fn administrator(held: &Instance) -> io::Result<&SecretString> { held.administrator().map(|login| &*login.password).ok_or_else(|| io::Error::other("no administrator is recorded")) }

pub(crate) fn credential<'record>(held: &'record Instance, role: &str) -> io::Result<&'record SecretString> {
    held.login(role).map(|login| &*login.password).ok_or_else(|| io::Error::other(format!("no login is recorded for {role}")))
}

pub(crate) fn postgres(held: &Instance) -> io::Result<Server<'_>> {
    let administrator = Connection { port: recorded_port(held, PORT)?, password: administrator(held)?, .. };
    Ok(Server { administrator, hosting: Hosting::SelfHosted, owner: "tests", concurrency: const { NonZero::new(4).unwrap() }, .. })
}
