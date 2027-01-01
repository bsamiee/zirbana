use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use serde::Deserialize;
use sqlx::{AssertSqlSafe, PgConnection, types::Json};

use super::{Acquisition, DatabaseSpec, Refusal, ServerSpec, Tenancy, Tenants};
use crate::extensions::{self, ExtensionChange};
use crate::ownership::Claim;
use crate::roles::{Role, RoleEntry, RoleRequest, connection_limits::Capacity, privileges::Grantees};
use crate::schema::{self, versions::Records};
use crate::server::Server;
use crate::{errors::PostgresError, installation::OLDEST_MAJOR, installation::RoleNames, replication};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct LiveState {
    pub administrator: String,
    pub capacity: Capacity,
    pub library_paths: BTreeMap<String, String>,
    pub roles: BTreeMap<String, Result<Role, Refusal>>,
    pub databases: BTreeMap<String, Database>,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub unread: BTreeMap<Subject, PostgresError>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ClusterCatalog {
    pub(crate) major: u16,
    pub(crate) max_connections: u32,
    pub(crate) reserved_connections: u32,
    #[serde(default)]
    pub(crate) library_paths: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) databases: BTreeMap<String, Database>,
    #[serde(default)]
    pub(crate) roles: BTreeMap<String, RoleEntry>,
}

impl ClusterCatalog {
    const QUERY: &str = include_str!("catalog.sql");

    pub(crate) fn with_passwords() -> String { Self::QUERY.replace("pg_roles", "pg_authid") }

    pub(crate) fn owns_role(&self, role: &str) -> bool { self.roles.get(role).is_some_and(|entry| entry.claim == Claim::Own) }

    pub(crate) fn own_role(&mut self, role: &str) -> Result<Option<RoleEntry>, PostgresError> {
        let entry = self.roles.remove(role);
        entry.as_ref().is_none_or(|entry| entry.claim == Claim::Own).then_some(entry).ok_or_else(|| Refusal::Unowned.of(Subject::Role(role.to_owned())))
    }

    pub(super) fn claim(&self, database: &str, roles: &RoleNames) -> Option<Claim> {
        let Database { claim, owner, .. } = self.databases.get(database)?;
        let is_unmarked = *claim == Claim::Nobody && self.owns_role(owner) && roles.iter().any(|role| role == owner);
        Some(if is_unmarked { Claim::Own } else { *claim })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub enum Subject {
    #[display("database `{_0}`")]
    Database(String),
    #[display("role `{_0}`")]
    Role(String),
    #[display("PgBouncer")]
    Pooler,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Database {
    pub owner: String,
    pub claim: Claim,
    pub adopted_from: Option<String>,
    pub owners: BTreeMap<String, bool>,
    pub settings_drifted: bool,
    pub setting_changes: Option<String>,
    pub settings: Option<BTreeMap<String, String>>,
    pub outdated_collation: Option<String>,
    pub schema: SchemaState,
    pub granted_writers: BTreeSet<String>,
    pub temp_file_limit: TempFileLimit,
    pub extensions: BTreeMap<String, String>,
    pub lacks_wal_positions: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum TempFileLimit {
    #[default]
    Unset,
    Kibibytes(i32),
    Other,
}

impl TempFileLimit {
    pub(super) fn satisfies(self, desired: Option<i32>) -> bool { desired.map_or(self == Self::Unset, |limit| [limit, limit / 2].map(Self::Kibibytes).contains(&self)) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub enum SchemaState {
    #[default]
    Empty,
    Unmanaged,
    Pending,
    Applied(BTreeSet<String>),
}

impl SchemaState {
    pub fn has_version(&self, digest: &str) -> bool { matches!(self, Self::Applied(versions) if versions.contains(digest)) }

    pub(super) const fn is_managed(&self) -> bool { matches!(self, Self::Pending | Self::Applied(_)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn observe(&self, spec: &ServerSpec<'_>) -> Result<LiveState, PostgresError> {
        let tenancy = Tenancy::new(spec);
        let (databases, roles) = (tenancy.databases.keys().copied().collect::<Vec<_>>(), tenancy.roles.iter().map(|(name, role)| role.request(name)).collect::<Vec<_>>());
        let reading = self.with_cluster(self.administrator.database, async |connection| Ok(self.catalog(connection, &databases, &roles).await?));
        let (cluster, free_bytes) = tokio::join!(reading, self.free_bytes());
        let (cluster, free_bytes) = (cluster?, free_bytes?);
        let unsupported = || PostgresError::refused("server", format_args!("runs PostgreSQL {}, where {OLDEST_MAJOR} is the oldest version it can have", cluster.major));
        (cluster.major >= OLDEST_MAJOR.get()).ok_or_else(unsupported)?;

        let present = spec.databases.iter().filter_map(|database| Some((database, cluster.claim(database.name, database.roles)?)));
        let foreign = present.clone().filter(|(database, claim)| match database.acquisition {
            Acquisition::Create(_) => *claim != Claim::Own,
            Acquisition::Adopt(_) => *claim == Claim::Another,
            Acquisition::Contents(_) | Acquisition::Read | Acquisition::Retain { .. } => false,
        });
        let foreign = foreign.map(|(database, _)| database.name).collect::<BTreeSet<_>>();
        let adopting = present.filter(|(database, _)| matches!(database.acquisition, Acquisition::Adopt(_)) && !foreign.contains(database.name));
        let adopted = adopting.flat_map(|(database, _)| database.roles.iter()).filter(|role| *role != self.administrator.user).collect::<BTreeSet<_>>();
        let ours = cluster.roles.iter().filter(|(role, entry)| entry.is_ours(role, &adopted)).map(|(role, _)| role.as_str()).collect::<BTreeSet<_>>();
        let inspecting = stream::iter(&tenancy.databases).map(async |(&name, tenants)| {
            let entry = cluster.databases.get(name);
            let inspected = match entry {
                Some(entry) if tenants.is_used() && !foreign.contains(name) => self.observe_database(name, tenants, &cluster, entry, &ours).await.map(|(database, changes)| (Some(database), changes)),
                Some(entry) => Ok((Some(entry.clone()), None)),
                None => self.initial_extensions(name, tenants, &cluster.library_paths).await.map(|changes| (None, changes)),
            };
            let ((database, changes), failure) = inspected.map_or_else(|failure| ((entry.cloned(), None), Some((Subject::Database(name.to_owned()), failure))), |inspected| (inspected, None));
            (database.map(|database| (name.to_owned(), database)), changes.map(|changes| (name.to_owned(), changes)), failure)
        });
        let (databases, extension_changes, uninspected): (Vec<_>, Vec<_>, Vec<_>) = inspecting.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().multiunzip();

        let ClusterCatalog { max_connections, reserved_connections, library_paths, roles, .. } = cluster;
        let identifying = stream::iter(roles).map(async |(name, entry)| {
            let password = tenancy.roles.get(name.as_str()).and_then(|role| role.password);
            match self.observe_role(&name, entry, password, &adopted).await {
                Ok(role) => Ok((name, role)),
                Err(failure) => Err(attributed(&name, failure, &tenancy.users(&name))),
            }
        });
        let (roles, unidentified): (BTreeMap<_, _>, Vec<_>) = identifying.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();

        let foreign = foreign.into_iter().map(|name| Subject::Database(name.to_owned())).map(|subject| (subject.clone(), Refusal::Unowned.of(subject)));
        Ok(LiveState {
            administrator: self.administrator.user.to_owned(),
            capacity: Capacity { max_connections, reserved_connections, free_bytes },
            library_paths,
            roles,
            databases: databases.into_iter().flatten().collect(),
            extension_changes: extension_changes.into_iter().flatten().collect(),
            unread: by_subject(foreign.chain(uninspected.into_iter().flatten()).chain(unidentified.into_iter().flatten())),
        })
    }

    pub async fn other_databases(&self, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, PostgresError> {
        const OTHERS: &str = "
            SELECT datname::text FROM pg_catalog.pg_database JOIN pg_catalog.pg_roles owner ON owner.oid = datdba WHERE CASE datname
                WHEN current_database() THEN EXISTS (
                    SELECT FROM pg_catalog.pg_class relation JOIN pg_catalog.pg_namespace space ON space.oid = relnamespace
                    WHERE relkind IN ('r', 'p', 'm', 'f') AND NOT starts_with(nspname, 'pg_') AND nspname <> 'information_schema' AND nspname::text <> ALL($2)
                      AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend WHERE classid = 'pg_catalog.pg_class'::regclass AND objid = relation.oid AND deptype = 'e'))
                ELSE datname NOT IN ('template0', 'template1') AND datname::text <> ALL($1) AND (current_setting('is_superuser')::bool OR NOT rolsuper) END";
        let listing = self.with_cluster(self.administrator.database, async |connection| {
            let others = sqlx::query_scalar(OTHERS).bind(known.iter().copied().collect::<Vec<_>>()).bind(self.reserved());
            Ok(others.fetch_all(connection).await?.into_iter().collect())
        });
        listing.await
    }

    pub(crate) async fn catalog(&self, connection: &mut PgConnection, databases: &[&str], roles: &[RoleRequest<'_>]) -> Result<ClusterCatalog, sqlx::Error> {
        let query = if self.hosting.is_superuser() { ClusterCatalog::with_passwords() } else { ClusterCatalog::QUERY.to_owned() };
        let reading = sqlx::query_scalar::<_, Json<ClusterCatalog>>(AssertSqlSafe(query)).bind(self.owner).bind(databases).bind(Json(roles)).bind(false).bind(extensions::PATHS);
        reading.fetch_one(connection).await.map(|Json(catalog)| catalog)
    }

    pub(crate) async fn own_role(&self, connection: &mut PgConnection, name: &str) -> Result<Option<RoleEntry>, PostgresError> {
        self.catalog(connection, &[], &[RoleRequest { name, .. }]).await?.own_role(name)
    }

    fn reserved(&self) -> Vec<&str> { [self.reserved_schemas, &schema::SCHEMAS].concat() }

    async fn initial_extensions(&self, name: &str, tenants: &Tenants<'_>, server_paths: &BTreeMap<String, String>) -> Result<Option<Vec<ExtensionChange>>, PostgresError> {
        let Some(contents) = tenants.extended() else { return Ok(None) };
        let (template, installed) = if self.hosting.is_superuser() { ("template1", None) } else { (self.administrator.database, Some(const { &BTreeMap::new() })) };
        let resolving = self.with_cluster(template, async |connection| extensions::pending(connection, name, contents.extensions, &contents.library_paths(server_paths), installed).await);
        resolving.await.map(Some)
    }

    async fn observe_database(
        &self,
        name: &str,
        tenants: &Tenants<'_>,
        cluster: &ClusterCatalog,
        entry: &Database,
        ours: &BTreeSet<&str>,
    ) -> Result<(Database, Option<Vec<ExtensionChange>>), PostgresError> {
        let manager = tenants.manager;
        let owner = manager.filter(DatabaseSpec::is_owned);
        let is_visited = manager.is_some() && owner.is_none();
        let inspecting = self.with_cluster(name, async |connection| {
            let runtime = owner.map_or_else(Vec::new, |database| database.roles.runtime().to_vec());
            let query = sqlx::query_scalar::<_, Json<Database>>(include_str!("observation.sql")).bind(runtime).bind(self.reserved());
            let Json(live) = query.fetch_one(&mut *connection).await?;
            let lacks_wal_positions = self.hosting.is_superuser() && replication::SCHEMA.is_current(&mut *connection).await? != Some(true);

            let mut granted_writers = BTreeSet::new();
            for (roles, scope) in tenants.sharing(Some(entry)) {
                let exist = roles.runtime().iter().all(|role| cluster.roles.contains_key(*role));
                let grantees = Grantees { roles, groups: roles.groups().into_iter().filter(|group| ours.contains(group)).collect(), scope };
                if exist && self.pending_privileges(&mut *connection, &grantees).await?.is_empty() {
                    granted_writers.insert(roles.writer.clone());
                }
            }

            let setting_changes = OptionFuture::from(manager.and_then(|database| Some(database.contents()?.configuration().changes(&mut *connection, name)))).await.transpose()?.flatten();
            let Records { versions, .. } = Records::read(&mut *connection).await.or_else(|failure| is_visited.then(Records::default).ok_or(failure))?;
            let is_owned = owner.is_some_and(|database| database.roles.owner == entry.owner) && cluster.owns_role(&entry.owner);
            let schema = match live.schema {
                _ if !versions.is_empty() => SchemaState::Applied(versions.into_keys().collect()),
                SchemaState::Unmanaged if is_owned => SchemaState::Pending,
                unversioned => unversioned,
            };
            let Database { owner, claim, adopted_from, .. } = entry.clone();
            let settings_drifted = setting_changes.is_some() || !is_visited && entry.settings_drifted;
            let extension_changes = match tenants.extended() {
                Some(contents) => Some(extensions::pending(connection, name, contents.extensions, &contents.library_paths(&cluster.library_paths), None).await?),
                None => None,
            };
            Ok((Database { owner, claim, adopted_from, settings_drifted, setting_changes, schema, granted_writers, lacks_wal_positions, ..live }, extension_changes))
        });
        inspecting.await
    }
}

pub(super) fn attributed(role: &str, failure: PostgresError, databases: &BTreeSet<&str>) -> Vec<(Subject, PostgresError)> {
    let Some(first) = databases.first() else { return vec![(Subject::Role(role.to_owned()), failure)] };
    let reason = format!("is unusable, for the reason named at database `{first}`");
    let others = databases.iter().skip(1).map(|&database| (Subject::Database(database.to_owned()), PostgresError::refused(format_args!("role `{role}`"), &reason)));
    iter::once((Subject::Database((*first).to_owned()), failure)).chain(others).collect()
}

pub(super) fn by_subject(failures: impl IntoIterator<Item = (Subject, PostgresError)>) -> BTreeMap<Subject, PostgresError> {
    failures.into_iter().into_group_map().into_iter().filter_map(|(subject, causes)| Some((subject, PostgresError::all(causes).err()?))).collect()
}
