use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use sqlx::FromRow;

use super::{Acquisition, DatabaseSpec, ServerSpec, Settings};
use crate::extensions::{self, ExtensionChange, ExtensionRequest};
use crate::ownership::{Claim, ClusterCatalog, DatabaseEntry, Principal, unowned};
use crate::roles::{Client, Role, RoleDeclaration, connection_limits::Capacity, privileges::PrivilegeScope};
use crate::schema::{self, versions::Records};
use crate::server::Server;
use crate::{errors::PostgresError, installation::OLDEST_MAJOR, installation::RoleNames, replication};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct LiveState {
    pub administrator: Option<String>,
    pub capacity: Capacity,
    pub library_paths: BTreeMap<String, String>,
    pub roles: BTreeMap<String, Role>,
    pub issued: BTreeMap<String, Role>,
    pub databases: BTreeMap<String, Database>,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub unread: BTreeMap<Subject, PostgresError>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub enum Subject {
    #[display("database `{_0}`")]
    Database(String),
    #[display("role `{_0}`")]
    Role(String),
}

#[derive(Debug, Clone, Default)]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TempFileLimit {
    #[default]
    Unset,
    Kibibytes(i32),
    Other,
}

impl TempFileLimit {
    fn shared(settings: &[Option<String>]) -> Self {
        match settings {
            [] | [None] => Self::Unset,
            [Some(limit)] => limit.parse().map_or(Self::Other, Self::Kibibytes),
            _ => Self::Other,
        }
    }

    pub(super) fn satisfies(self, desired: Option<i32>) -> bool {
        match (self, desired) {
            (Self::Unset, None) => true,
            (Self::Kibibytes(current), Some(limit)) => [limit, limit / 2].contains(&current),
            (Self::Unset | Self::Kibibytes(_) | Self::Other, _) => false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SchemaState {
    #[default]
    Empty,
    Unmanaged,
    Pending,
    Applied(BTreeSet<String>),
}

impl SchemaState {
    #[must_use]
    pub fn has_version(&self, digest: &str) -> bool { matches!(self, Self::Applied(versions) if versions.contains(digest)) }

    pub(super) const fn is_managed(&self) -> bool { matches!(self, Self::Pending | Self::Applied(_)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    // --- [SERVER]

    pub async fn observe(&self, spec: &ServerSpec<'_>) -> Result<LiveState, PostgresError> {
        let issued = spec.issued_logins().map(|(login, principal)| (login.user, (login, principal))).collect::<BTreeMap<_, _>>();
        let groups = spec.clients.iter().flat_map(Client::logins).map(|login| login.principal);
        let known_roles = spec.known_roles().chain(groups).chain(issued.keys().copied()).collect::<BTreeSet<_>>();
        let known_databases = spec.known_databases().collect::<Vec<_>>();
        let compared_roles = known_roles.iter().copied().chain(issued.values().map(|(_, principal)| principal.role())).unique().collect::<Vec<_>>();
        let reading = self.with_cluster(self.administrator.database, None, async |connection| Ok(self.catalog(connection, &known_databases, &compared_roles).await?));
        let measuring = cfg_select! {
            feature = "docker" => OptionFuture::from(self.container.map(async |container| container.free_bytes().await)),
            _ => core::future::ready(None::<Result<Option<u64>, PostgresError>>),
        };
        let (cluster, measured) = tokio::join!(reading, measuring);
        let (cluster, free_bytes) = (cluster?, measured.transpose()?.flatten());
        let unsupported = || PostgresError::refused("server", format_args!("runs PostgreSQL {}, where {OLDEST_MAJOR} is the oldest version it can have", cluster.major));
        (cluster.major >= i32::from(OLDEST_MAJOR.get())).ok_or_else(unsupported)?;

        let foreign = spec.selected().filter(|database| cluster.is_foreign(database.name, database.roles, self.owner, database.acquisition)).map(|database| database.name).collect::<BTreeSet<_>>();
        let lent = spec.clients.iter().flat_map(Client::logins).map(|login| login.database);
        let accessible = spec.selected().map(|database| database.name).chain(lent).filter(|name| !foreign.contains(name)).collect::<BTreeSet<_>>();
        let inspecting = stream::iter(&cluster.databases).map(async |(name, entry)| {
            let inspected = OptionFuture::from(accessible.contains(name.as_str()).then(|| self.observe_database(spec, &cluster, (name, entry)))).await;
            let (database, failure) = match inspected {
                Some(Ok(observed)) => observed,
                Some(Err(failure)) => (entry.observation(self.owner), Some(failure)),
                None => (entry.observation(self.owner), None),
            };
            ((name.clone(), database), failure.map(|failure| (Subject::Database(name.clone()), failure)))
        });
        let (databases, uninspected): (BTreeMap<String, Database>, Vec<_>) = inspecting.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().unzip();

        let managed = spec.databases.iter().filter(|database| database.is_managed() && accessible.contains(database.name));
        let requests = managed.map(|database| ExtensionRequest {
            database: database.name,
            extensions: database.extensions,
            installed: databases.get(database.name).map(|observed| &observed.extensions),
            library_paths: extensions::PATHS.into_iter().filter_map(|path| Some((path.to_owned(), database.setting(path)?.clone()))).collect(),
        });
        let (extension_changes, unresolved): (_, Vec<_>) = self.extension_changes(requests).await?.into_iter().partition_map(|(database, changes)| match changes {
            Ok(changes) => Either::Left((database, changes)),
            Err(failure) => Either::Right((Subject::Database(database), failure)),
        });

        let is_adoptable = |database: &DatabaseSpec<'_>| cluster.databases.get(database.name).is_some_and(|entry| entry.claim(self.owner) != Claim::Another);
        let adopting = spec.selected().filter(|database| database.acquisition == Acquisition::Adopt && is_adoptable(database));
        let adopted = adopting.flat_map(|database| database.roles.iter()).filter(|role| *role != self.administrator.user).collect::<BTreeSet<_>>();
        let identifying = stream::iter(cluster.roles.iter().filter(|(name, _)| known_roles.contains(name.as_str()))).map(async |(name, entry)| {
            let users = spec.users(name);
            let (declaration, users) = match issued.get(name.as_str()) {
                Some(&(login, principal)) => {
                    let users = match principal {
                        Principal::Assumed(_) => BTreeSet::from([login.database]),
                        Principal::Inherited(_) => BTreeSet::new(),
                    };
                    (RoleDeclaration { password: Some(login.password), principal: Some((principal, cluster.roles.get(principal.role()))), .. }, users)
                }
                None => (RoleDeclaration { password: spec.password(name), databases: &users, is_adopted: adopted.contains(name.as_str()), .. }, users.clone()),
            };
            let role = self.role(name, entry, declaration).await;
            role.map(|role| (name.clone(), role)).map_err(|failure| attributed(name, failure, &users))
        });
        let (identified, unidentified): (Vec<_>, Vec<_>) = identifying.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        let (issued, roles) = identified.into_iter().partition(|(name, _)| issued.contains_key(name.as_str()));

        let foreign = foreign.into_iter().map(|name| (Subject::Database(name.to_owned()), unowned("database", name)));
        let unread = by_subject(foreign.chain(uninspected.into_iter().flatten()).chain(unresolved).chain(unidentified.into_iter().flatten()));
        let capacity = Capacity { max_connections: cluster.max_connections.cast_unsigned(), reserved_connections: cluster.reserved_connections.cast_unsigned(), free_bytes };
        Ok(LiveState { administrator: Some(self.administrator.user.to_owned()), capacity, library_paths: cluster.library_paths, roles, issued, databases, extension_changes, unread })
    }

    // --- [DATABASES]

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
        let listing = self.with_cluster(self.administrator.database, None, async |connection| {
            let others = sqlx::query_scalar(OTHERS).bind(known.iter().copied().collect::<Vec<_>>()).bind(self.reserved());
            Ok(others.fetch_all(connection).await?.into_iter().collect())
        });
        listing.await
    }

    fn reserved(&self) -> Vec<&str> { [self.reserved_schemas, &schema::SCHEMAS].concat() }

    async fn observe_database(&self, spec: &ServerSpec<'_>, cluster: &ClusterCatalog, (name, entry): (&str, &DatabaseEntry)) -> Result<(Database, Option<PostgresError>), PostgresError> {
        #[derive(FromRow)]
        struct Row {
            temp_file_limits: Vec<Option<String>>,
            #[sqlx(json)]
            settings: BTreeMap<String, String>,
            #[sqlx(json)]
            extensions: BTreeMap<String, String>,
            outdated_collation: Option<String>,
            has_objects: bool,
            #[sqlx(json)]
            owners: BTreeMap<String, bool>,
        }
        let manager = spec.manager(name);
        let inspecting = self.with_cluster(name, None, async |connection| {
            let query = sqlx::query_as::<_, Row>(include_str!("observation.sql")).bind(manager.map_or_else(Vec::new, |database| database.roles.runtime().to_vec()));
            let Row { temp_file_limits, settings, extensions, outdated_collation, has_objects, owners } = query.bind(self.reserved()).fetch_one(&mut *connection).await?;
            let lacks_wal_positions = self.hosting.is_superuser() && schema::installation::is_current(&mut *connection, &replication::SCHEMA).await? != Some(true);

            let owned = manager.map(|database| (database.roles, PrivilegeScope::Managed));
            let access = spec.readers(name).map(|roles| (roles, PrivilegeScope::Access));
            let lent = spec.client_roles(name).map(|roles| (roles, PrivilegeScope::of_group(entry.claim(self.owner), &entry.owner, roles)));
            let mut granted_writers = BTreeSet::new();
            for (roles, scope) in owned.into_iter().chain(access).chain(lent).unique_by(|(roles, _)| roles.writer.as_str()) {
                let exist = roles.runtime().iter().all(|role| cluster.roles.contains_key(*role));
                if exist && self.pending_privileges(&mut *connection, roles, scope).await?.is_empty() {
                    granted_writers.insert(roles.writer.clone());
                }
            }

            let declared = manager.map(|database| Settings { declared: database.settings, undeclared: database.undeclared_settings });
            let drift = OptionFuture::from(declared.map(|settings| settings.changes(connection, name))).await.transpose();
            let (is_drifted, unusable) = drift.map_or_else(|failure| (false, Some(failure.with_session_context(self.administrator.user, name))), |changes| (changes.flatten().is_some(), None));

            let Records { versions, .. } = Records::read(connection).await?;
            let is_owned = manager.is_some_and(|database| database.roles.owner == entry.owner) && cluster.owns_role(&entry.owner, self.owner);
            let schema = match (versions, has_objects) {
                (versions, _) if !versions.is_empty() => SchemaState::Applied(versions.into_keys().collect()),
                (_, true) if is_owned => SchemaState::Pending,
                (_, true) => SchemaState::Unmanaged,
                (_, false) => SchemaState::Empty,
            };
            let recorded = entry.observation(self.owner);
            let observed = Database {
                owners,
                settings_drifted: is_drifted || recorded.settings_drifted,
                settings: Some(settings),
                outdated_collation,
                schema,
                granted_writers,
                temp_file_limit: TempFileLimit::shared(&temp_file_limits),
                extensions,
                lacks_wal_positions,
                ..recorded
            };
            Ok((observed, unusable))
        });
        inspecting.await
    }
}

impl ClusterCatalog {
    pub(super) fn is_foreign(&self, database: &str, roles: &RoleNames, owner: &str, acquisition: Acquisition) -> bool {
        self.databases.get(database).is_some_and(|entry| match (entry.claim(owner), acquisition) {
            (Claim::Own, _) | (_, Acquisition::Read | Acquisition::Retain { .. }) | (Claim::Nobody, Acquisition::Adopt) => false,
            (Claim::Another, Acquisition::Create | Acquisition::Adopt) => true,
            (Claim::Nobody, Acquisition::Create) => !(self.owns_role(&entry.owner, owner) && roles.iter().any(|role| role == entry.owner)),
        })
    }
}

impl DatabaseEntry {
    fn observation(&self, owner: &str) -> Database {
        let (claim, comment) = self.ownership_comment(owner);
        Database { owner: self.owner.clone(), claim, adopted_from: comment.adopted_from, settings_drifted: comment.settings_pending, ..Database::default() }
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
