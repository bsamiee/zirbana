use core::future::ready;
use std::collections::BTreeMap;
use std::path::PathBuf;

use secrecy::SecretString;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::server::LiveState;
use zirbana_postgres::tools::{ToolSession, Tools};
use zirbana_postgres::{DatabaseSpec, PostgresError, ServerSpec};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const FREE: u64 = 12 * 1024_u64.pow(3) + 1;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn roles(database: &str) -> RoleNames {
    RoleNames { writer: database.to_owned(), reader: format!("{database}_read"), owner: format!("{database}_owner"), additional: vec![format!("{database}_relay")] }
}

pub(super) fn requested(roles: &RoleNames) -> DatabaseSpec<'_> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeMap::new() }, settings: const { &BTreeMap::new() }, schema: None, replicas: 1, .. }
}

pub(super) const fn spec<'request>(databases: &'request [DatabaseSpec<'request>]) -> ServerSpec<'request> {
    ServerSpec { databases, logins: &[], recorded: const { &BTreeMap::new() }, open_files: Some(1_000), free_bytes: Some(FREE) }
}

pub(super) fn server(max_connections: u32) -> LiveState { LiveState { max_connections, reserved_connections: 3, ..LiveState::default() } }

pub(super) fn files(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { entries.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

pub(super) struct Programs<Answer> {
    pub(super) inventory: Vec<u8>,
    pub(super) answer: Answer,
}

impl<Answer: Fn(&str, &[String], &[String]) -> Vec<u8>> Tools for Programs<Answer> {
    type Failure = PostgresError;

    fn run(&self, program: &str, arguments: Vec<String>, environment: Vec<String>, _: Option<&[u8]>) -> impl Future<Output = Result<Vec<u8>, PostgresError>> {
        ready(Ok((self.answer)(program, &arguments, &environment)))
    }

    fn read(&self, _: &str) -> impl Future<Output = Result<Option<Vec<u8>>, PostgresError>> { ready(Ok(Some(self.inventory.clone()))) }

    fn write(&self, _: &str, _: &[u8]) -> impl Future<Output = Result<(), PostgresError>> { ready(Ok(())) }
}

pub(super) const fn session<'server, T: Tools>(tools: &'server T, host: &'server str, password: &'server SecretString) -> ToolSession<'server, T> {
    ToolSession::administrator(tools, host, 5432, "portfolio_db", password)
}
