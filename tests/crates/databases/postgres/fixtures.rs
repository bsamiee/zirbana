use std::{collections::BTreeMap, path::PathBuf};

use zirbana_postgres::{DatabaseSpec, ServerSpec, databases::LiveState, installation::RoleNames};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn role_names(database: &str) -> RoleNames { RoleNames { additional: vec![format!("{database}_relay")], ..RoleNames::derived(database) } }

pub(super) fn database_spec(roles: &RoleNames) -> DatabaseSpec<'_> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeMap::new() }, settings: const { &BTreeMap::new() }, schema: None, replicas: 1, .. }
}

pub(super) const fn server_spec<'request>(databases: &'request [DatabaseSpec<'request>]) -> ServerSpec<'request> { ServerSpec { databases, logins: &[], recorded: &[], .. } }

pub(super) fn observed_server(max_connections: u32) -> LiveState {
    LiveState { max_connections, reserved_connections: 3, open_files: Some(1_000), free_bytes: Some(12 * 1024_u64.pow(3) + 1), ..LiveState::default() }
}

pub(super) fn sql_files(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { entries.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }
