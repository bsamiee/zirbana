use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use zirbana_postgres::hazards::{Hazard, HazardKind, InvalidRenames, Renamed, Renames};
use zirbana_postgres::roles::connection_limits::Capacity;
use zirbana_postgres::schema::catalog::{Id, Kind};
use zirbana_postgres::{DatabaseSpec, Demand, ServerSpec, databases::LiveState, installation::RoleNames};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn role_names(database: &str) -> RoleNames { RoleNames { additional: vec![format!("{database}_relay")], ..RoleNames::derived(database) } }

pub(super) fn database_spec(roles: &RoleNames) -> DatabaseSpec<'_> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeMap::new() }, settings: const { &BTreeMap::new() }, schema: None, demand: Demand::default(), .. }
}

pub(super) fn server_spec<'spec>(databases: &[DatabaseSpec<'spec>]) -> ServerSpec<'spec> { ServerSpec { databases: databases.to_vec(), .. } }

pub(super) fn observed_server(max_connections: u32) -> LiveState {
    LiveState { capacity: Capacity { max_connections, reserved_connections: 3, free_bytes: Some(12 * 1024_u64.pow(3) + 1) }, ..LiveState::default() }
}

pub(super) fn stated(settings: &[(&str, &str)]) -> BTreeMap<String, String> { settings.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect() }

pub(super) fn sql_files(entries: &[(&str, &str)]) -> BTreeMap<PathBuf, Vec<u8>> { entries.iter().map(|(path, text)| (PathBuf::from(path), text.as_bytes().to_vec())).collect() }

// --- [SCHEMAS]

pub(super) fn id(kind: Kind, path: &str) -> Id { Id { kind, path: path.to_owned() } }

pub(super) fn hazards(named: &[(HazardKind, &str)]) -> BTreeSet<Hazard> { named.iter().map(|&(kind, path)| Hazard { kind, path: path.to_owned() }).collect() }

pub(super) fn renames(entries: &[(&str, Renamed)]) -> Result<Renames, InvalidRenames> {
    entries.iter().map(|(former, renamed)| ((*former).to_owned(), renamed.clone())).collect::<BTreeMap<_, _>>().try_into()
}

pub(super) fn same(to: &str) -> Renamed { Renamed::Same(to.to_owned()) }

pub(super) fn converted(to: &str, up: &str, down: &str) -> Renamed { Renamed::Converted { to: to.to_owned(), up: up.to_owned(), down: down.to_owned() } }
