use std::collections::BTreeMap;
use std::path::PathBuf;

use zirbana_postgres::databases::{DatabaseRefusal, ServerPlan};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseSpec, ServerSpec};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const FREE: u64 = 12 * 1024_u64.pow(3) + 1;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn roles(database: &str) -> RoleNames {
    RoleNames { writer: database.to_owned(), reader: format!("{database}_read"), owner: format!("{database}_owner"), additional: vec![format!("{database}_relay")] }
}

pub(super) fn requested(roles: &RoleNames) -> DatabaseSpec<'_> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeMap::new() }, settings: const { &BTreeMap::new() }, schema: None, replicas: 1, .. }
}

pub(super) const fn spec<'request>(databases: &'request [DatabaseSpec<'request>]) -> ServerSpec<'request> { ServerSpec { databases, logins: &[], recorded: const { &BTreeMap::new() } } }

pub(super) fn server(max_connections: u32) -> LiveState { LiveState { max_connections, reserved_connections: 3, open_files: Some(1_000), free_bytes: Some(FREE), ..LiveState::default() } }

pub(super) fn files(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { entries.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

pub(super) fn accepted((plan, refusals): (ServerPlan, Vec<DatabaseRefusal>)) -> Result<ServerPlan, DatabaseRefusal> { refusals.into_iter().next().map_or(Ok(plan), Err) }
