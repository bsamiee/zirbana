use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::stream::{self, StreamExt};
use nonempty_collections::NEVec;
use petgraph::algo::toposort;
use petgraph::graphmap::DiGraphMap;
use secrecy::SecretString;
use serde::Serialize;
use sqlx::{Acquire, AssertSqlSafe, Connection, PgConnection};
use tokio::sync::{Mutex, OnceCell};
use validated::Validated;
use zirbana_document::catalog::postgres::{Extension, Setting};

use super::server::{SUPERUSER, admin, databases, refused};
use crate::error::ShareFailure;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtensionChange {
    pub name: String,
    pub installed: Option<String>,
    pub version: String,
    pub dependency: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ExtensionRequest<'request> {
    pub extensions: &'request BTreeSet<Extension>,
    pub settings: &'request BTreeMap<String, Setting>,
}

impl ExtensionRequest<'_> {
    fn path(self) -> Option<String> { requested_path(self.settings) }
}

// --- [CATALOG] -------------------------------------------------------------------------

pub(super) const CONTROL_PATH: &str = "extension_control_path";

pub(super) fn requested_path(settings: &BTreeMap<String, Setting>) -> Option<String> {
    settings.iter().find(|(name, _)| name.eq_ignore_ascii_case(CONTROL_PATH)).map(|(_, setting)| setting.to_string())
}

pub(super) struct Catalogs {
    by_path: Mutex<BTreeMap<String, Arc<OnceCell<Catalog>>>>,
    baseline: Option<String>,
}

impl Catalogs {
    pub(super) async fn read(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let baseline =
            sqlx::query_scalar("SELECT setting FROM pg_catalog.pg_settings WHERE name = $1 AND source NOT IN ('database', 'database user')").bind(CONTROL_PATH).fetch_optional(connection).await?;
        Ok(Self { by_path: Mutex::default(), baseline })
    }

    async fn changes(
        &self,
        connection: &mut PgConnection,
        database: &str,
        requested: &BTreeSet<Extension>,
        held: &BTreeMap<String, String>,
        current: &str,
        desired: Option<&str>,
    ) -> Result<Vec<ExtensionChange>, ShareFailure> {
        let rejected = refused(SUPERUSER, database);
        let read = async |session: &mut PgConnection, path: &str| {
            let loaded = Arc::clone(self.by_path.lock().await.entry(path.to_owned()).or_default());
            let catalog = loaded.get_or_try_init(async || Catalog::read(&mut *session).await).await.map_err(&rejected)?;
            catalog.changes(session, database, requested, held).await
        };
        match desired.filter(|path| *path != current) {
            None => read(connection, current).await,
            Some(path) => {
                let mut transaction = Connection::begin(connection).await.map_err(&rejected)?;
                let applied: String = sqlx::query_scalar("SELECT pg_catalog.set_config($1, $2, true)").bind(CONTROL_PATH).bind(path).fetch_one(&mut *transaction).await.map_err(&rejected)?;
                let changes = read(&mut transaction, &applied).await;
                match (changes, transaction.rollback().await) {
                    (Err(source), Err(rollback)) => Err(ShareFailure::ExtensionRollback { database: database.to_owned(), source: Box::new(source), rollback: Box::new(rollback) }),
                    (result, rolled_back) => result.and_then(|planned| rolled_back.map(|()| planned).map_err(rejected)),
                }
            }
        }
    }
}

struct Catalog {
    packages: BTreeMap<String, Option<String>>,
    versions: OnceCell<BTreeMap<String, BTreeMap<String, Vec<String>>>>,
}

impl Catalog {
    async fn read(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let packages = sqlx::query_as("SELECT name::text, default_version FROM pg_catalog.pg_available_extensions").fetch_all(connection).await?.into_iter().collect();
        Ok(Self { packages, versions: OnceCell::new() })
    }

    fn target<'request>(&'request self, name: &str, pinned: Option<&'request str>) -> Result<&'request str, String> {
        let default = self.packages.get(name).ok_or_else(|| format!("extension {name} is unavailable on this PostgreSQL server"))?;
        pinned.or(default.as_deref()).ok_or_else(|| format!("extension {name} has no default version on this PostgreSQL server"))
    }

    async fn changes(&self, connection: &mut PgConnection, database: &str, requested: &BTreeSet<Extension>, held: &BTreeMap<String, String>) -> Result<Vec<ExtensionChange>, ShareFailure> {
        let rejected = refused(SUPERUSER, database);
        let invalid = |reason| ShareFailure::DatabaseConfiguration { database: database.to_owned(), reason };
        let mut selected = BTreeMap::new();
        let mut errors = Vec::new();
        for extension in requested {
            let name = extension.name();
            let target = match extension.version() {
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
            .map_err(&rejected)?;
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
            .map_err(rejected)?
            .into_iter()
            .collect()
        };
        let plan = Plan { catalog: self, versions, selected, updates, held };
        plan.order(requested).map_err(invalid)
    }
}

pub(super) async fn installed(connection: &mut PgConnection) -> Result<BTreeMap<String, String>, sqlx::Error> {
    sqlx::query_as("SELECT extname::text, extversion FROM pg_catalog.pg_extension").fetch_all(connection).await.map(|rows| rows.into_iter().collect())
}

// --- [PLAN] ----------------------------------------------------------------------------

struct Plan<'request, 'held> {
    catalog: &'request Catalog,
    versions: &'request BTreeMap<String, BTreeMap<String, Vec<String>>>,
    selected: BTreeMap<&'request str, &'request str>,
    updates: BTreeMap<String, Vec<String>>,
    held: &'held BTreeMap<String, String>,
}

impl<'request> Plan<'request, '_> {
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
        let mut pending = requested.iter().map(Extension::name).collect::<BTreeSet<_>>();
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

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observed(catalogs: &Catalogs, connection: &mut PgConnection, database: &str, request: ExtensionRequest<'_>) -> Result<Vec<ExtensionChange>, ShareFailure> {
    let rejected = refused(SUPERUSER, database);
    let (source, current): (String, String) =
        sqlx::query_as("SELECT source, setting FROM pg_catalog.pg_settings WHERE name = $1").bind(CONTROL_PATH).fetch_one(&mut *connection).await.map_err(&rejected)?;
    let declared = request.path();
    let reset = (source == "database").then_some(catalogs.baseline.as_deref()).flatten();
    let path = match source.as_str() {
        "user" | "database user" => None,
        _ => declared.as_deref().or(reset),
    };
    if source == "database" && path.is_none() {
        return Ok(Vec::new());
    }
    let held = installed(connection).await.map_err(rejected)?;
    catalogs.changes(connection, database, request.extensions, &held, &current, path).await
}

pub async fn extension_changes(
    server: NonZero<u16>,
    password: &SecretString,
    requested: &BTreeMap<&str, ExtensionRequest<'_>>,
    bound: NonZero<usize>,
) -> Result<BTreeMap<String, Vec<ExtensionChange>>, NEVec<ShareFailure>> {
    let wanted = requested.iter().filter(|(_, request)| !request.extensions.is_empty()).map(|(&name, &request)| (name, request)).collect::<Vec<_>>();
    if wanted.is_empty() {
        return Ok(BTreeMap::new());
    }

    let rejected = refused(SUPERUSER, SUPERUSER);
    let mut connection = admin(server, password, SUPERUSER).await?;
    let loaded = async {
        let names = wanted.iter().map(|&(name, _)| name).collect::<Vec<_>>();
        let existing = databases(&mut connection, &names).await.map_err(&rejected)?;
        let catalogs = Catalogs::read(&mut connection).await.map_err(&rejected)?;
        Ok((existing, catalogs))
    }
    .await;
    let closed = Validated::from(connection.close().await.map_err(rejected));
    let (existing, catalogs) = match loaded {
        Ok(found) => found,
        Err(source) => return Validated::<(), _>::fail(source).map2(closed, |(), ()| BTreeMap::new()).ok(),
    };
    let (live, fresh): (Vec<_>, Vec<_>) = wanted.into_iter().partition(|(name, _)| existing.contains(*name));
    let existing_changes = stream::iter(live)
        .map(|(name, extensions)| current(server, password, &catalogs, name, extensions))
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Validated<BTreeMap<_, _>, _>>();
    let cold = uncreated(server, password, &catalogs, fresh).await;
    existing_changes.map2(cold, |present, missing| present.into_iter().chain(missing).filter(|(_, changes)| !changes.is_empty()).collect()).map2(closed, |changes, ()| changes).ok()
}

async fn current(server: NonZero<u16>, password: &SecretString, catalogs: &Catalogs, name: &str, request: ExtensionRequest<'_>) -> Validated<(String, Vec<ExtensionChange>), ShareFailure> {
    match admin(server, password, name).await {
        Ok(mut connection) => {
            let found = observed(catalogs, &mut connection, name, request).await;
            let closed = connection.close().await.map_err(refused(SUPERUSER, name));
            Validated::from(found).map2(Validated::from(closed), |changes, ()| (name.to_owned(), changes))
        }
        Err(source) => Validated::fail(source),
    }
}

pub(super) async fn uncreated(
    server: NonZero<u16>,
    password: &SecretString,
    catalogs: &Catalogs,
    requested: Vec<(&str, ExtensionRequest<'_>)>,
) -> Validated<BTreeMap<String, Vec<ExtensionChange>>, ShareFailure> {
    if requested.is_empty() {
        return Validated::Good(BTreeMap::new());
    }
    let opened = async {
        const TEMPLATE: &str = "template1";
        let rejected = refused(SUPERUSER, SUPERUSER);
        let mut connection = admin(server, password, SUPERUSER).await?;
        let discovered = async {
            let (accepting, role_path, regular): (Option<bool>, Option<String>, Option<String>) = sqlx::query_as(
                "WITH account AS (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = current_user),
                      paths AS (SELECT s.setdatabase, s.setrole, substring(config FROM strpos(config, '=') + 1) AS path
                                FROM pg_catalog.pg_db_role_setting s CROSS JOIN LATERAL unnest(s.setconfig) AS configs(config)
                                WHERE pg_catalog.split_part(config, '=', 1) = $1)
                 SELECT (SELECT datallowconn FROM pg_catalog.pg_database WHERE datname = $2),
                        (SELECT path FROM paths p JOIN account a ON p.setrole = a.oid WHERE p.setdatabase = 0),
                        (SELECT d.datname::text FROM pg_catalog.pg_database d WHERE d.datallowconn AND NOT EXISTS (
                           SELECT FROM paths p WHERE p.setdatabase = d.oid AND p.setrole IN (0, (SELECT oid FROM account))
                         ) ORDER BY (d.datname = current_database()) DESC, d.datname LIMIT 1)",
            )
            .bind(CONTROL_PATH)
            .bind(TEMPLATE)
            .fetch_one(&mut connection)
            .await
            .map_err(&rejected)?;
            if accepting == Some(false) {
                return Ok::<_, NEVec<ShareFailure>>(None);
            }
            let on_template = refused(SUPERUSER, TEMPLATE);
            let mut template = admin(server, password, TEMPLATE).await?;
            let inherited = installed(&mut template).await.map_err(&on_template);
            let template_closed = Validated::from(template.close().await.map_err(on_template));
            let inherited = Validated::from(inherited).map2(template_closed, |found, ()| found).ok()?;
            Ok(Some((inherited, regular, role_path)))
        }
        .await;
        let (inherited, regular, role_path) = match discovered {
            Ok(Some(found)) => found,
            Ok(None) => return connection.close().await.map(|()| None).map_err(|source| NEVec::new(rejected(source))),
            Err(errors) => return Validated::Fail(errors).map2(Validated::from(connection.close().await.map_err(rejected)), |(), ()| None).ok(),
        };
        let baseline = regular.is_some();
        let database = regular.unwrap_or_else(|| SUPERUSER.to_owned());
        if database != SUPERUSER {
            connection.close().await.map_err(&rejected)?;
            connection = admin(server, password, &database).await?;
        }
        match sqlx::query_scalar::<_, String>("SELECT pg_catalog.current_setting($1)").bind(CONTROL_PATH).fetch_one(&mut connection).await {
            Ok(current) => Ok(Some((connection, database, inherited, baseline, role_path, current))),
            Err(source) => {
                let failed = refused(SUPERUSER, &database);
                Validated::<(), _>::fail(failed(source)).map2(Validated::from(connection.close().await.map_err(failed)), |(), ()| None).ok()
            }
        }
    }
    .await;
    match opened {
        Ok(Some((mut connection, database, inherited, baseline, role_path, current))) => {
            let mut outcomes = Vec::with_capacity(requested.len());
            for (name, request) in requested {
                let declared = request.path();
                let path = role_path.as_deref().or(declared.as_deref());
                if baseline || path.is_some() {
                    outcomes.push(catalogs.changes(&mut connection, name, request.extensions, &inherited, &current, path).await.map(|changes| (name.to_owned(), changes)));
                }
            }
            let closed = connection.close().await.map_err(refused(SUPERUSER, &database));
            outcomes.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().map2(Validated::from(closed), |found, ()| found)
        }
        Ok(None) => Validated::Good(BTreeMap::new()),
        Err(errors) => Validated::Fail(errors),
    }
}

// --- [APPLY] ---------------------------------------------------------------------------

pub(super) async fn reconcile(connection: &mut PgConnection, database: &str, requested: &BTreeSet<Extension>) -> Result<(), ShareFailure> {
    let rejected = refused(SUPERUSER, database);
    let mut transaction = Connection::begin(connection).await.map_err(&rejected)?;
    let catalog = Catalog::read(&mut transaction).await.map_err(&rejected)?;
    let held = installed(&mut transaction).await.map_err(&rejected)?;
    let mut pending = catalog.changes(&mut transaction, database, requested, &held).await?;
    let mut pins = requested.iter().filter_map(|extension| extension.version().filter(|_| !held.contains_key(extension.name())).map(|version| (extension.name(), version))).collect::<BTreeMap<_, _>>();
    while !pending.is_empty() {
        let remaining = pending.len();
        let mut deferred = Vec::new();
        let mut failure = None;
        for change in pending {
            let (name, version) = (change.name.as_str(), change.version.as_str());
            let cascade = change.installed.is_none() && pins.keys().any(|&pin| pin != name);
            if !cascade && remaining == 1 {
                execute(&mut transaction, name, version).await.map_err(&rejected)?;
                let _pin = pins.remove(name);
                continue;
            }
            let mut attempt = Acquire::begin(&mut transaction).await.map_err(&rejected)?;
            let applied = async {
                execute(&mut attempt, name, version).await.map_err(&rejected)?;
                let conflict = if cascade {
                    let (names, versions) = pins.iter().map(|(&pin, &release)| (pin, release)).unzip::<_, _, Vec<_>, Vec<_>>();
                    sqlx::query_as::<_, (String, String, String)>(
                        "SELECT e.extname::text, e.extversion, p.version FROM pg_catalog.pg_extension e
                         JOIN unnest($1::text[], $2::text[]) p(name, version) ON e.extname::text = p.name
                         WHERE e.extversion <> p.version ORDER BY e.extname LIMIT 1",
                    )
                    .bind(names)
                    .bind(versions)
                    .fetch_optional(&mut *attempt)
                    .await
                    .map_err(&rejected)?
                } else {
                    None
                };
                match conflict {
                    Some((required, found, pinned)) => Err(ShareFailure::DatabaseConfiguration {
                        database: database.to_owned(),
                        reason: format!("installing {name} selected extension {required} {found}, which is pinned to {pinned}"),
                    }),
                    None => Ok(()),
                }
            }
            .await;
            match applied {
                Ok(()) => {
                    attempt.commit().await.map_err(&rejected)?;
                    let _pin = pins.remove(name);
                }
                Err(failed) => {
                    let settled = attempt.rollback().await;
                    let failed = match settled {
                        Ok(()) => failed,
                        Err(rollback) => return Err(ShareFailure::ExtensionRollback { database: database.to_owned(), source: Box::new(failed), rollback: Box::new(rollback) }),
                    };
                    deferred.push(change);
                    failure.get_or_insert(failed);
                }
            }
        }
        if deferred.len() == remaining {
            failure.map_or(Ok(()), Err)?;
        }
        pending = deferred;
    }
    transaction.commit().await.map_err(rejected)
}

async fn execute(connection: &mut PgConnection, name: &str, version: &str) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar::<_, String>(
        "SELECT CASE WHEN e.oid IS NULL THEN pg_catalog.format('CREATE EXTENSION %I VERSION %L CASCADE', $1::text, $2::text)
                     ELSE pg_catalog.format('ALTER EXTENSION %I UPDATE TO %L', $1::text, $2::text) END
         FROM (VALUES (1)) present(slot)
         LEFT JOIN pg_catalog.pg_extension e ON e.extname::text = $1
         WHERE e.extversion IS DISTINCT FROM $2",
    )
    .bind(name)
    .bind(version)
    .fetch_optional(&mut *connection)
    .await?;
    if let Some(statement) = statement {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await?;
    }
    Ok(())
}
