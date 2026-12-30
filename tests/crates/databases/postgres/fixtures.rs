use std::{collections::BTreeMap, path::PathBuf};

use secrecy::SecretString;
use zirbana_postgres::roles::connection_limits::Capacity;
use zirbana_postgres::{DatabaseSpec, Demand, ServerSpec, databases::LiveState, installation::RoleNames};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn role_names(database: &str) -> RoleNames { RoleNames { additional: vec![format!("{database}_relay")], ..RoleNames::derived(database) } }

pub(super) fn database_spec(roles: &RoleNames) -> DatabaseSpec<'_> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeMap::new() }, settings: const { &BTreeMap::new() }, schema: None, demand: Demand::default(), .. }
}

pub(super) const fn server_spec<'request>(databases: &'request [DatabaseSpec<'request>]) -> ServerSpec<'request> { ServerSpec { databases, .. } }

pub(super) fn credentials<'password>(databases: &[DatabaseSpec<'_>], password: &'password SecretString) -> BTreeMap<String, &'password SecretString> {
    databases.iter().flat_map(|database| database.roles.iter()).map(|role| (role.to_owned(), password)).collect()
}

pub(super) fn observed_server(max_connections: u32) -> LiveState {
    LiveState { capacity: Capacity { max_connections, reserved_connections: 3, free_bytes: Some(12 * 1024_u64.pow(3) + 1) }, ..LiveState::default() }
}

pub(super) fn sql_files(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { entries.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }
