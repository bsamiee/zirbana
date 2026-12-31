use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::{Either, Itertools};
use serde::Deserialize;
use sqlx::{AssertSqlSafe, FromRow, PgConnection, types::Json};

use super::{Acquisition, DatabaseSpec, Refusal, ServerSpec, Settings, Tenancy, Tenants};
use crate::extensions::{self, ExtensionChange};
use crate::ownership::{Claim, unowned};
use crate::roles::{Client, Role, RoleEntry, RoleRequest, connection_limits::Capacity, privileges::PrivilegeScope};
use crate::schema::{self, versions::Records};
use crate::server::Server;
use crate::{errors::PostgresError, installation::OLDEST_MAJOR, installation::RoleNames, replication};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct LiveState {
    pub administrator: Option<String>,
    pub capacity: Capacity,
    pub library_paths: BTreeMap<String, String>,
    pub roles: BTreeMap<String, Result<Role, Refusal>>,
    pub databases: BTreeMap<String, Database>,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub unread: BTreeMap<Subject, PostgresError>,
}

#[derive(Debug, FromRow)]
pub(crate) struct ClusterCatalog {
    pub(crate) major: i32,
    pub(crate) max_connections: i32,
    pub(crate) reserved_connections: i32,
    #[sqlx(json)]
    pub(crate) library_paths: BTreeMap<String, String>,
    #[sqlx(json)]
    pub(crate) databases: BTreeMap<String, Database>,
    #[sqlx(json)]
    pub(crate) roles: BTreeMap<String, RoleEntry>,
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
    pub(super) fn satisfies(self, desired: Option<i32>) -> bool {
        match (self, desired) {
            (Self::Unset, None) => true,
            (Self::Kibibytes(current), Some(limit)) => [limit, limit / 2].contains(&current),
            (Self::Unset | Self::Kibibytes(_) | Self::Other, _) => false,
        }
    }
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
    // --- [SERVER]

    pub async fn observe(&self, spec: &ServerSpec<'_>) -> Result<LiveState, PostgresError> {
        let tenancy = Tenancy::new(spec);
        let issued = spec.issued_logins().map(|login| (login.user, login)).collect::<BTreeMap<_, _>>();
        let groups = spec.clients.iter().flat_map(Client::logins).filter_map(|login| login.principal.group()).flat_map(RoleNames::groups);
        let known_roles = tenancy.roles.keys().copied().chain(groups).chain(issued.keys().copied()).collect::<BTreeSet<_>>();
        let compared_roles = known_roles.iter().copied().chain(issued.values().map(|login| login.principal.role())).unique().collect::<Vec<_>>();
        let known_databases = tenancy.databases.keys().copied().collect::<Vec<_>>();
        let requests = known_roles.iter().map(|&name| RoleRequest { name, databases: tenancy.users(name), ..issued.get(name).map_or_default(|login| login.request()) }).collect::<Vec<_>>();
        let reading = self.with_cluster(self.administrator.database, async |connection| Ok(self.catalog(connection, &known_databases, &compared_roles, &requests).await?));
        let measuring = cfg_select! {
            feature = "docker" => OptionFuture::from(self.container.map(async |container| container.free_bytes().await)),
            _ => core::future::ready(None::<Result<Option<u64>, PostgresError>>),
        };
        let (cluster, measured) = tokio::join!(reading, measuring);
        let (mut cluster, free_bytes) = (cluster?, measured.transpose()?.flatten());
        let unsupported = || PostgresError::refused("server", format_args!("runs PostgreSQL {}, where {OLDEST_MAJOR} is the oldest version it can have", cluster.major));
        (cluster.major >= i32::from(OLDEST_MAJOR.get())).ok_or_else(unsupported)?;

        let foreign = spec.selected().filter(|database| cluster.is_foreign(database.name, database.roles, database.acquisition)).map(|database| database.name).collect::<BTreeSet<_>>();
        let lent = spec.clients.iter().flat_map(Client::logins).map(|login| login.database);
        let accessible = spec.selected().map(|database| database.name).chain(lent).filter(|name| !foreign.contains(name)).collect::<BTreeSet<_>>();
        let is_adoptable = |database: &DatabaseSpec<'_>| cluster.databases.get(database.name).is_some_and(|entry| entry.claim != Claim::Another);
        let adopting = spec.selected().filter(|database| database.acquisition == Acquisition::Adopt && is_adoptable(database));
        let adopted = adopting.flat_map(|database| database.roles.iter()).filter(|role| *role != self.administrator.user).collect::<BTreeSet<_>>();
        let ours = known_roles.iter().copied().filter(|role| cluster.roles.get(*role).is_some_and(|entry| entry.is_ours(adopted.contains(role)))).collect::<BTreeSet<_>>();
        let inspecting = stream::iter(&cluster.databases).map(async |(name, entry)| {
            let tenants = tenancy.databases.get(name.as_str()).filter(|_| accessible.contains(name.as_str()));
            let inspected = OptionFuture::from(tenants.map(|tenants| self.observe_database(tenants, &cluster, &ours, (name, entry)))).await;
            let (database, failure) = match inspected {
                Some(Ok(observed)) => observed,
                Some(Err(failure)) => (entry.clone(), Some(failure)),
                None => (entry.clone(), None),
            };
            ((name.clone(), database), failure.map(|failure| (Subject::Database(name.clone()), failure)))
        });
        let (databases, uninspected): (BTreeMap<String, Database>, Vec<_>) = inspecting.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().unzip();

        let extended = spec.databases.iter().filter(|database| database.is_managed() && accessible.contains(database.name) && !database.extensions.is_empty()).collect::<Vec<_>>();
        let (extension_changes, unresolved): (_, Vec<_>) = self.extension_changes(&extended, &databases).await?.into_iter().partition_map(|(database, changes)| match changes {
            Ok(changes) => Either::Left((database, changes)),
            Err(failure) => Either::Right((Subject::Database(database), failure)),
        });

        let identifying = stream::iter(mem::take(&mut cluster.roles).into_iter().filter(|(name, _)| known_roles.contains(name.as_str()))).map(async |(name, entry)| {
            let (login, databases) = (issued.get(name.as_str()), tenancy.users(&name));
            let password = login.map(|login| login.password).or_else(|| spec.credentials.get(name.as_str()).copied());
            let own = login.filter(|login| login.principal.group().is_none()).map(|login| login.database);
            match self.observe_role(&name, entry, password, ours.contains(name.as_str())).await {
                Ok(role) => Ok((name, role)),
                Err(failure) => Err(attributed(&name, failure, &databases.into_iter().chain(own).collect())),
            }
        });
        let (roles, unidentified): (BTreeMap<_, _>, Vec<_>) = identifying.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();

        let foreign = foreign.into_iter().map(|name| (Subject::Database(name.to_owned()), unowned("database", name)));
        let unread = by_subject(foreign.chain(uninspected.into_iter().flatten()).chain(unresolved).chain(unidentified.into_iter().flatten()));
        let capacity = Capacity { max_connections: cluster.max_connections.cast_unsigned(), reserved_connections: cluster.reserved_connections.cast_unsigned(), free_bytes };
        Ok(LiveState { administrator: Some(self.administrator.user.to_owned()), capacity, library_paths: cluster.library_paths, roles, databases, extension_changes, unread })
    }

    // --- [CATALOG]

    pub(crate) async fn catalog(&self, connection: &mut PgConnection, databases: &[&str], roles: &[&str], requests: &[RoleRequest<'_>]) -> Result<ClusterCatalog, sqlx::Error> {
        let accounts = if self.hosting.is_superuser() { "pg_authid" } else { "pg_roles" };
        let query = format!("{}, ({}) AS roles", include_str!("catalog.sql"), RoleEntry::query(accounts, "$4::text", "$5::jsonb", "rolname = ANY($2)"));
        sqlx::query_as(AssertSqlSafe(query)).bind(databases).bind(roles).bind(extensions::PATHS).bind(self.owner).bind(Json(requests)).fetch_one(connection).await
    }

    pub(crate) async fn own_role(&self, connection: &mut PgConnection, role: &str) -> Result<Option<RoleEntry>, PostgresError> { self.catalog(connection, &[], &[role], &[]).await?.own_role(role) }

    // --- [DATABASES]

    async fn extension_changes(&self, extended: &[&DatabaseSpec<'_>], live: &BTreeMap<String, Database>) -> Result<BTreeMap<String, Result<Vec<ExtensionChange>, PostgresError>>, PostgresError> {
        let initial = (!self.hosting.is_superuser()).then_some(const { &BTreeMap::new() });
        let installed = |database: &str| live.get(database).map(|observed| &observed.extensions).or(initial);
        let template = extended.iter().any(|database| installed(database.name).is_none()).then_some("template1");
        let library_paths = |database: &&&DatabaseSpec<'_>| extensions::PATHS.into_iter().filter_map(|path| Some((path.to_owned(), database.setting(path)?.clone()))).collect::<BTreeMap<_, _>>();
        let resolving = stream::iter(extended.iter().into_group_map_by(library_paths)).then(async |(library_paths, sharing)| {
            let requested = sharing.iter().map(|database| (database.name, database.extensions)).collect();
            let installed = sharing.iter().filter_map(|database| Some((database.name, installed(database.name)?))).collect();
            let resolved = self.with_cluster(template.unwrap_or(self.administrator.database), async |connection| {
                extensions::select_paths(connection, &library_paths).await?;
                Ok(extensions::resolve(connection, &requested, &installed).await?)
            });
            resolved.await
        });
        resolving.try_concat().await
    }

    pub async fn other_databases(&self, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, PostgresError> {
        const OTHERS: &str = "
            SELECT datname::text FROM pg_catalog.pg_database JOIN pg_catalog.pg_roles owner ON owner.oid = datdba JOIN pg_catalog.pg_roles administrator ON administrator.rolname = current_user
            WHERE datname NOT IN ('template0', 'template1', current_database()) AND datname::text <> ALL($1) AND (administrator.rolsuper OR NOT owner.rolsuper)
            UNION ALL
            SELECT current_database()::text WHERE EXISTS (
                SELECT FROM pg_catalog.pg_class relation JOIN pg_catalog.pg_namespace space ON space.oid = relation.relnamespace
                WHERE relation.relkind IN ('r', 'p', 'm', 'f') AND relation.relpersistence <> 't'
                  AND NOT starts_with(space.nspname, 'pg_') AND space.nspname <> 'information_schema' AND space.nspname::text <> ALL($2)
                  AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend WHERE classid = 'pg_catalog.pg_class'::regclass AND objid = relation.oid AND deptype = 'e'))";
        let listing = self.with_cluster(self.administrator.database, async |connection| {
            let others = sqlx::query_scalar(OTHERS).bind(known.iter().copied().collect::<Vec<_>>()).bind(self.reserved());
            Ok(others.fetch_all(connection).await?.into_iter().collect())
        });
        listing.await
    }

    fn reserved(&self) -> Vec<&str> { [self.reserved_schemas, &schema::SCHEMAS].concat() }

    async fn observe_database(
        &self,
        tenants: &Tenants<'_>,
        cluster: &ClusterCatalog,
        ours: &BTreeSet<&str>,
        (name, entry): (&str, &Database),
    ) -> Result<(Database, Option<PostgresError>), PostgresError> {
        let Tenants { manager, readers, guests, .. } = tenants;
        let inspecting = self.with_cluster(name, async |connection| {
            let runtime = manager.map_or_else(Vec::new, |database| database.roles.runtime().to_vec());
            let query = sqlx::query_scalar::<_, Json<Database>>(include_str!("observation.sql")).bind(runtime).bind(self.reserved());
            let Json(live) = query.fetch_one(&mut *connection).await?;
            let lacks_wal_positions = self.hosting.is_superuser() && schema::installation::is_current(&mut *connection, &replication::SCHEMA).await? != Some(true);

            let owned = manager.map(|database| (database.roles, PrivilegeScope::Managed));
            let access = readers.iter().map(|roles| (*roles, PrivilegeScope::Access));
            let lent = guests.iter().map(|roles| (*roles, PrivilegeScope::of_group(entry, roles)));
            let mut granted_writers = BTreeSet::new();
            for (roles, scope) in owned.into_iter().chain(access).chain(lent).unique_by(|(roles, _)| roles.writer.as_str()) {
                let exist = roles.runtime().iter().all(|role| cluster.roles.contains_key(*role));
                let groups = roles.groups().into_iter().filter(|group| ours.contains(group)).collect::<Vec<_>>();
                if exist && self.pending_privileges(&mut *connection, roles, &groups, scope).await?.is_empty() {
                    granted_writers.insert(roles.writer.clone());
                }
            }

            let declared = manager.map(|database| Settings { declared: database.settings, undeclared: database.undeclared_settings });
            let drift = OptionFuture::from(declared.map(|settings| settings.changes(connection, name))).await.transpose();
            let (is_drifted, unusable) = drift.map_or_else(|failure| (false, Some(failure.with_session_context(self.administrator.user, name))), |changes| (changes.flatten().is_some(), None));

            let Records { versions, .. } = Records::read(connection).await?;
            let is_owned = manager.is_some_and(|database| database.roles.owner == entry.owner) && cluster.owns_role(&entry.owner);
            let schema = match live.schema {
                _ if !versions.is_empty() => SchemaState::Applied(versions.into_keys().collect()),
                SchemaState::Unmanaged if is_owned => SchemaState::Pending,
                unversioned => unversioned,
            };
            let Database { owner, claim, adopted_from, .. } = entry.clone();
            Ok((Database { owner, claim, adopted_from, settings_drifted: is_drifted || entry.settings_drifted, schema, granted_writers, lacks_wal_positions, ..live }, unusable))
        });
        inspecting.await
    }
}

impl ClusterCatalog {
    pub(crate) fn own_role(&mut self, role: &str) -> Result<Option<RoleEntry>, PostgresError> {
        let entry = self.roles.remove(role);
        entry.as_ref().is_none_or(|entry| entry.claim == Claim::Own).then_some(entry).ok_or_else(|| unowned("role", role))
    }

    pub(crate) fn owns_role(&self, role: &str) -> bool { self.roles.get(role).is_some_and(|entry| entry.claim == Claim::Own) }

    pub(super) fn is_foreign(&self, database: &str, roles: &RoleNames, acquisition: Acquisition) -> bool {
        self.databases.get(database).is_some_and(|entry| match (entry.claim, acquisition) {
            (Claim::Own, _) | (_, Acquisition::Read | Acquisition::Retain { .. }) | (Claim::Nobody, Acquisition::Adopt) => false,
            (Claim::Another, Acquisition::Create | Acquisition::Adopt) => true,
            (Claim::Nobody, Acquisition::Create) => !(self.owns_role(&entry.owner) && roles.iter().any(|role| role == entry.owner)),
        })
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
