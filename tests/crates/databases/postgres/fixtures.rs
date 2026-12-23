use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::server::{Capacity, LiveState};
use zirbana_postgres::{DatabaseSpec, ServerSpec};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const FREE: u64 = 12 * 1024_u64.pow(3) + 1;
pub(super) const CAPACITY: Capacity = Capacity { max_connections: 11, superuser_reserved_connections: 2, reserved_connections: 1, open_files: Some(1_000) };

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn roles(database: &str) -> RoleNames {
    RoleNames { writer: database.to_owned(), reader: format!("{database}_read"), owner: format!("{database}_owner"), additional: vec![format!("{database}_relay")] }
}

pub(super) fn requested(roles: &RoleNames) -> DatabaseSpec<'_> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeSet::new() }, settings: const { &BTreeMap::new() }, schema: None, replicas: 1, .. }
}

pub(super) const fn spec<'request>(databases: &'request [DatabaseSpec<'request>]) -> ServerSpec<'request> { ServerSpec { databases, logins: &[], recorded: const { &BTreeMap::new() } } }

pub(super) const fn server(capacity: Capacity) -> LiveState { LiveState { free_bytes: Some(FREE), capacity, extension_changes: BTreeMap::new(), roles: BTreeMap::new(), databases: BTreeMap::new() } }

pub(super) fn files(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { entries.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }
