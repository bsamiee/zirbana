use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use petgraph::algo::toposort;
use petgraph::graphmap::DiGraphMap;
use sqlx::{Connection, PgConnection};
use tokio::sync::{Mutex, OnceCell};

use super::{Extension, ExtensionChange, ExtensionRequest};
use crate::connection::{ADMINISTRATOR, query_error};
use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CONTROL_PATH: &str = "extension_control_path";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ExtensionCatalogs {
    by_path: Mutex<BTreeMap<String, Arc<OnceCell<Catalog>>>>,
    baseline: Option<String>,
}

impl ExtensionCatalogs {
    pub(crate) async fn read(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let baseline =
            sqlx::query_scalar("SELECT setting FROM pg_catalog.pg_settings WHERE name = $1 AND source NOT IN ('database', 'database user')").bind(CONTROL_PATH).fetch_optional(connection).await?;
        Ok(Self { by_path: Mutex::default(), baseline })
    }

    pub(super) async fn changes(
        &self,
        connection: &mut PgConnection,
        database: &str,
        requested: &BTreeSet<Extension>,
        held: &BTreeMap<String, String>,
        current: &str,
        desired: Option<&str>,
    ) -> Result<Vec<ExtensionChange>, PostgresError> {
        let failed = query_error(ADMINISTRATOR, database);
        let read = async |session: &mut PgConnection, path: &str| {
            let loaded = Arc::clone(self.by_path.lock().await.entry(path.to_owned()).or_default());
            let catalog = loaded.get_or_try_init(async || Catalog::read(&mut *session).await).await.map_err(&failed)?;
            catalog.changes(session, database, requested, held).await
        };
        match desired.filter(|path| *path != current) {
            None => read(connection, current).await,
            Some(path) => {
                let mut transaction = Connection::begin(connection).await.map_err(&failed)?;
                let applied: String = sqlx::query_scalar("SELECT pg_catalog.set_config($1, $2, true)").bind(CONTROL_PATH).bind(path).fetch_one(&mut *transaction).await.map_err(&failed)?;
                let changes = read(&mut transaction, &applied).await;
                match (changes, transaction.rollback().await) {
                    (Err(source), Err(rollback)) => Err(PostgresError::Rollback { database: database.to_owned(), source: Box::new(source), rollback: Box::new(rollback) }),
                    (result, rolled_back) => result.and_then(|planned| rolled_back.map(|()| planned).map_err(failed)),
                }
            }
        }
    }
}

pub(super) struct Catalog {
    packages: BTreeMap<String, Option<String>>,
    versions: OnceCell<BTreeMap<String, BTreeMap<String, Vec<String>>>>,
}

impl Catalog {
    pub(super) async fn read(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let packages = sqlx::query_as("SELECT name::text, default_version FROM pg_catalog.pg_available_extensions").fetch_all(connection).await?.into_iter().collect();
        Ok(Self { packages, versions: OnceCell::new() })
    }

    fn target<'request>(&'request self, name: &str, pinned: Option<&'request str>) -> Result<&'request str, String> {
        let default = self.packages.get(name).ok_or_else(|| format!("extension {name} is unavailable on this PostgreSQL server"))?;
        pinned.or(default.as_deref()).ok_or_else(|| format!("extension {name} has no default version on this PostgreSQL server"))
    }

    pub(super) async fn changes(&self, connection: &mut PgConnection, database: &str, requested: &BTreeSet<Extension>, held: &BTreeMap<String, String>) -> Result<Vec<ExtensionChange>, PostgresError> {
        let failed = query_error(ADMINISTRATOR, database);
        let invalid = |reason| PostgresError::DatabaseConfiguration { database: database.to_owned(), reason };
        let mut selected = BTreeMap::new();
        let mut errors = Vec::new();
        for extension in requested {
            let name = extension.name.as_str();
            let target = match extension.version.as_deref() {
                Some(version) if held.get(name).is_some_and(|installed| installed == version) => Ok(version),
                pinned => self.target(name, pinned),
            };
            match target {
                Ok(version) => match selected.entry(name) {
                    Entry::Vacant(entry) => {
                        entry.insert(version);
                    }
                    Entry::Occupied(entry) => errors.push(format!("extension {name} requests both {} and {version}", entry.get())),
                },
                Err(reason) => errors.push(reason),
            }
        }
        errors.is_empty().then_some(()).ok_or_else(|| invalid(errors.join(", ")))?;
        if selected.iter().all(|(&name, &version)| held.get(name).is_some_and(|previous| previous == version)) {
            return Ok(Vec::new());
        }
        let versions = self
            .versions
            .get_or_try_init(async || {
                let rows = sqlx::query_as::<_, (String, String, Option<Vec<String>>)>("SELECT name::text, version, requires::text[] FROM pg_catalog.pg_available_extension_versions")
                    .fetch_all(&mut *connection)
                    .await?;
                let mut packages = BTreeMap::<_, BTreeMap<_, _>>::new();
                for (name, version, requirements) in rows {
                    packages.entry(name).or_default().insert(version, requirements.unwrap_or_default());
                }
                Ok(packages)
            })
            .await
            .map_err(&failed)?;
        let (names, previous, wanted) = selected
            .iter()
            .filter_map(|(&name, &version)| {
                let earlier = held.get(name)?.as_str();
                (earlier != version).then_some((name, earlier, version))
            })
            .collect::<(Vec<_>, Vec<_>, Vec<_>)>();
        let updates = if names.is_empty() {
            BTreeMap::new()
        } else {
            sqlx::query_as(
                "SELECT e.name, pg_catalog.string_to_array(p.path, '--')
                 FROM unnest($1::text[], $2::text[], $3::text[]) e(name, previous, wanted)
                 CROSS JOIN LATERAL pg_catalog.pg_extension_update_paths(e.name::name) p
                 WHERE p.source = e.previous AND p.target = e.wanted AND p.path IS NOT NULL",
            )
            .bind(names)
            .bind(previous)
            .bind(wanted)
            .fetch_all(connection)
            .await
            .map_err(failed)?
            .into_iter()
            .collect()
        };
        let plan = InstallationPlan { catalog: self, versions, selected, updates, held };
        plan.order(requested).map_err(invalid)
    }
}

struct InstallationPlan<'request, 'held> {
    catalog: &'request Catalog,
    versions: &'request BTreeMap<String, BTreeMap<String, Vec<String>>>,
    selected: BTreeMap<&'request str, &'request str>,
    updates: BTreeMap<String, Vec<String>>,
    held: &'held BTreeMap<String, String>,
}

impl<'request> InstallationPlan<'request, '_> {
    fn target(&self, name: &str) -> Result<Option<&'request str>, String> {
        match (self.selected.get(name), self.held.get(name)) {
            (Some(&target), current) => Ok(current.is_none_or(|held| held != target).then_some(target)),
            (None, Some(_)) => Ok(None),
            (None, None) => self.catalog.target(name, None).map(Some),
        }
    }

    fn requirements(&self, name: &str, version: &str) -> Result<BTreeSet<&'request str>, String> {
        let versions = self.versions.get(name);
        let releases = match self.held.get(name) {
            Some(previous) => self
                .updates
                .get(name)
                .ok_or_else(|| format!("extension {name} has no update path from {previous} to {version} on this PostgreSQL server"))?
                .iter()
                .skip(1)
                .map(String::as_str)
                .collect(),
            None if versions.is_some_and(|versions| versions.contains_key(version)) => vec![version],
            None => return Err(format!("extension {name} has no installation path for version {version} on this PostgreSQL server")),
        };
        Ok(releases.into_iter().filter_map(|release| versions?.get(release)).flatten().map(String::as_str).collect())
    }

    fn order(&self, requested: &'request BTreeSet<Extension>) -> Result<Vec<ExtensionChange>, String> {
        let mut graph = DiGraphMap::<&str, ()>::new();
        let mut releases = BTreeMap::new();
        let mut pending = requested.iter().map(|extension| extension.name.as_str()).collect::<BTreeSet<_>>();
        while let Some(name) = pending.pop_first() {
            if let (Entry::Vacant(entry), Some(version)) = (releases.entry(name), self.target(name)?) {
                entry.insert(version);
                graph.add_node(name);
                for dependency in self.requirements(name, version)? {
                    if self.target(dependency)?.is_some() {
                        graph.add_edge(dependency, name, ());
                        pending.insert(dependency);
                    }
                }
            }
        }
        let ordered = toposort(&graph, None).map_err(|cycle| format!("cyclic PostgreSQL extension requirement at {}", cycle.node_id()))?;
        ordered
            .into_iter()
            .map(|name| {
                let version = releases.get(name).ok_or_else(|| format!("extension {name} has no selected release"))?;
                Ok(ExtensionChange { name: name.to_owned(), installed: self.held.get(name).cloned(), version: (*version).to_owned(), dependency: !self.selected.contains_key(name) })
            })
            .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn installed(connection: &mut PgConnection) -> Result<BTreeMap<String, String>, sqlx::Error> {
    sqlx::query_as("SELECT extname::text, extversion FROM pg_catalog.pg_extension").fetch_all(connection).await.map(|rows| rows.into_iter().collect())
}

impl ExtensionCatalogs {
    pub(crate) async fn installed_changes(&self, connection: &mut PgConnection, database: &str, request: ExtensionRequest<'_>) -> Result<Vec<ExtensionChange>, PostgresError> {
        let failed = query_error(ADMINISTRATOR, database);
        let (source, current): (String, String) =
            sqlx::query_as("SELECT source, setting FROM pg_catalog.pg_settings WHERE name = $1").bind(CONTROL_PATH).fetch_one(&mut *connection).await.map_err(&failed)?;
        let declared = request.path();
        let reset = (source == "database").then_some(self.baseline.as_deref()).flatten();
        let path = match source.as_str() {
            "user" | "database user" => None,
            _ => declared.as_deref().or(reset),
        };
        if source == "database" && path.is_none() {
            return Ok(Vec::new());
        }
        let held = installed(connection).await.map_err(failed)?;
        self.changes(connection, database, request.extensions, &held, &current, path).await
    }
}
