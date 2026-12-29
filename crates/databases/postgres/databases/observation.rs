use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::{Either, Itertools};
use sqlx::FromRow;

use super::{Acquisition, Claim, Database, DatabaseRefusal, DatabaseSpec, LiveState, Refusal, SchemaState, ServerSpec, settings};
#[cfg(feature = "docker")]
use crate::docker::Container;
use crate::errors::PostgresError;
use crate::installation::OLDEST_MAJOR;
use crate::ownership::{ClusterCatalog, DatabaseEntry, unowned};
use crate::pgbouncer::PoolerLimits;
use crate::roles::{Role, RoleState, privileges::PrivilegeScope};
use crate::schema::{Desired, changes::Catalog};
use crate::server::Server;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    #[must_use]
    pub fn pooler_capacity(&self) -> Option<u64> {
        cfg_select! {
            feature = "docker" => self.hosting.container().map(|_| Container::OPEN_FILES),
            _ => None,
        }
    }

    pub async fn observe(&self, spec: &ServerSpec<'_>) -> Result<(LiveState, BTreeMap<String, PostgresError>), PostgresError> {
        let known_databases = spec.known().map(|(name, _)| name).unique().collect::<Vec<_>>();
        let issuing = spec.issued.iter().map(|login| (login.user, login)).collect::<BTreeMap<_, _>>();
        let known_roles = spec.known_roles().chain(issuing.keys().copied()).unique().collect::<Vec<_>>();
        let reading =
            self.with_cluster(self.administrator.database, None, async |connection| Ok(ClusterCatalog::read(connection, self.hosting.is_superuser(), (&known_databases, &known_roles)).await?));
        let measuring = async {
            #[cfg(feature = "docker")]
            if let Some(container) = self.hosting.container() {
                return container.free_bytes().await;
            }
            Ok::<_, PostgresError>(None)
        };
        let (cluster, measured, console) = tokio::join!(reading, measuring, self.with_pooler(PoolerLimits::observe));
        let (mut cluster, free_bytes, (pooler, connected)) = (cluster?, measured?, console?.unzip());
        let unsupported = || PostgresError::refused("server", format_args!("runs PostgreSQL {}, where {OLDEST_MAJOR} is the oldest version it can have", cluster.major));
        (cluster.major >= i32::from(OLDEST_MAJOR.get())).ok_or_else(unsupported)?;
        cluster.roles.iter_mut().for_each(|(role, held)| held.is_connected |= connected.as_ref().is_some_and(|roles| roles.contains(role)));

        let required = spec.required_roles().collect::<BTreeSet<_>>();
        let is_unmarked = |name: &str| cluster.databases.get(name).is_some_and(|held| held.ownership_comment(self.owner).0 == Claim::Nobody);
        let adopting = spec.selected().filter(|database| database.acquisition == Acquisition::Adopt && is_unmarked(database.name));
        let adopted = adopting.flat_map(|database| database.roles.iter()).filter(|role| *role != self.administrator.user).collect::<BTreeSet<_>>();
        let withheld = spec.selected().filter(|database| cluster.withholds_database((database.name, database.roles), self.owner, database.acquisition));
        let withheld = withheld.map(|database| database.name).collect::<BTreeSet<_>>();
        let is_inspected = |name: &str| spec.selected().any(|database| database.name == name) && !withheld.contains(name);
        let inspecting = stream::iter(&cluster.databases).map(async |(name, held)| {
            let inspecting = OptionFuture::from(is_inspected(name).then(|| self.observe_database(spec, &cluster, (name, held))));
            let (database, failure) = inspecting.await.unwrap_or_else(|| (held.observation(self.owner), None));
            ((name.clone(), database), failure.map(|failure| (name.clone(), failure)))
        });
        let (databases, unread): (BTreeMap<_, _>, Vec<_>) = inspecting.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().unzip();
        let resolvable = spec.selected().filter(|database| database.acquisition != Acquisition::Read && !withheld.contains(database.name)).copied().collect::<Vec<_>>();
        let (extension_changes, unresolved) = self.extension_changes(&resolvable, &databases).await?;
        let (issued, principals): (Vec<_>, Vec<_>) = cluster.roles.iter().partition_map(|(user, held)| match issuing.get(user.as_str()) {
            Some(login) => Either::Left((*login, held)),
            None => Either::Right((user, held)),
        });
        let recognizing = stream::iter(issued).map(async |(login, held)| Ok::<_, PostgresError>((login.user.to_owned(), self.issued_role(login, held).await?)));
        let issued = recognizing.buffer_unordered(self.concurrency.get()).try_collect().await?;
        let identifying = stream::iter(principals).map(async |(role, held)| {
            let role_databases = spec.users(role);
            let identity = self.role(role, held, spec.credentials.get(role).copied(), (&required, &adopted, &role_databases)).await;
            let (known, failure) = identity.map_or_else(|failure| (Role { state: RoleState::Unmanaged, connection_limit: None, .. }, Some(failure)), |known| (known, None));
            ((role.clone(), known), failure.map(|failure| blamed(role, failure, role_databases)))
        });
        let (roles, unidentified): (BTreeMap<_, _>, Vec<_>) = identifying.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().unzip();
        let unidentified = unidentified.into_iter().flatten().collect::<Result<Vec<_>, _>>()?;
        let live = LiveState {
            administrator: Some(self.administrator.user.to_owned()),
            max_connections: cluster.max_connections.cast_unsigned(),
            reserved_connections: cluster.reserved_connections.cast_unsigned(),
            open_files: self.hosting.pooler().and(self.pooler_capacity()),
            free_bytes,
            library_paths: cluster.library_paths,
            pooler,
            extension_changes,
            roles,
            issued,
            databases,
        };
        let withheld = withheld.into_iter().map(|name| (name.to_owned(), unowned("database", name)));
        let failures = withheld.chain(unidentified.into_iter().flatten()).chain(unread.into_iter().flatten()).chain(unresolved);
        Ok((live, by_database(failures)))
    }

    pub async fn other_databases(&self, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, PostgresError> {
        const OTHERS: &str = "
            SELECT datname::text FROM pg_catalog.pg_database JOIN pg_catalog.pg_roles owner ON owner.oid = datdba JOIN pg_catalog.pg_roles administrator ON administrator.rolname = current_user
            WHERE datname NOT IN ('template0', 'template1', current_database()) AND datname::text <> ALL($1) AND (administrator.rolsuper OR NOT owner.rolsuper)
            UNION ALL
            SELECT current_database()::text WHERE EXISTS (
                SELECT FROM pg_catalog.pg_class held JOIN pg_catalog.pg_namespace space ON space.oid = held.relnamespace
                WHERE held.relkind IN ('r', 'p', 'm', 'f') AND held.relpersistence <> 't'
                  AND NOT starts_with(space.nspname, 'pg_') AND space.nspname <> 'information_schema' AND space.nspname::text <> ALL($2)
                  AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend WHERE classid = 'pg_catalog.pg_class'::regclass AND objid = held.oid AND deptype = 'e'))";
        let listing = self.with_cluster(self.administrator.database, None, async |connection| {
            let others = sqlx::query_scalar(OTHERS).bind(known.iter().copied().collect::<Vec<_>>()).bind(self.reserved_schemas);
            Ok(others.fetch_all(connection).await?.into_iter().collect())
        });
        listing.await
    }

    async fn observe_database(&self, spec: &ServerSpec<'_>, cluster: &ClusterCatalog, (name, held): (&str, &DatabaseEntry)) -> (Database, Option<PostgresError>) {
        #[derive(FromRow)]
        struct Row {
            temp_file_limits: Vec<Option<String>>,
            #[sqlx(json)]
            settings: BTreeMap<String, String>,
            #[sqlx(json)]
            extensions: BTreeMap<String, String>,
            outdated_collation: Option<String>,
            has_objects: bool,
        }
        let declared = || spec.selected().filter(|database| database.name == name);
        let managed = declared().find(|database| database.acquisition != Acquisition::Read);
        let inspecting = self.with_cluster(name, None, async |connection| {
            let query = sqlx::query_as::<_, Row>(include_str!("observation.sql")).bind(managed.map_or_else(Vec::new, |database| database.roles.runtime().to_vec())).bind(self.reserved_schemas);
            let Row { temp_file_limits, settings, extensions, outdated_collation, has_objects } = query.fetch_one(&mut *connection).await?;
            let mut granted_writers = BTreeSet::new();
            for DatabaseSpec { roles, acquisition, .. } in declared() {
                let scope = if *acquisition == Acquisition::Read { PrivilegeScope::Access } else { PrivilegeScope::Managed };
                let exist = roles.runtime().iter().all(|role| cluster.roles.contains_key(*role));
                if exist && self.pending_privileges(&mut *connection, roles, scope).await?.is_empty() {
                    granted_writers.insert(roles.writer.clone());
                }
            }
            let drifted = OptionFuture::from(managed.map(|database| settings::pending(connection, name, database.settings))).await.transpose();
            let (is_drifted, refusal) = drifted.map_or_else(|failure| (false, Some(failure.with_session_context(self.administrator.user, name))), |changes| (changes.flatten().is_some(), None));
            let is_owned = managed.is_some_and(|database| database.roles.owner == held.owner) && cluster.owns_role(&held.owner, self.owner);
            let marked = held.observation(self.owner);
            if let Some(Desired::Applied(schema_digest)) = managed.and_then(|database| database.schema)
                && marked.schema.digest() == Some(schema_digest)
            {
                let expected = held.ownership_comment(self.owner).1.and_then(|mark| mark.schema_catalog);
                let found = Catalog::read(connection, self.reserved_schemas, None).await?.identity();
                (expected.as_ref() == Some(&found)).ok_or_else(|| DatabaseRefusal { database: name.to_owned(), reason: Refusal::CatalogChanged { expected, found } })?;
            }
            let schema = match (marked.schema, has_objects) {
                (SchemaState::Empty, true) if is_owned => SchemaState::Pending,
                (SchemaState::Empty, true) => SchemaState::Unmanaged,
                (recorded, _) => recorded,
            };
            Ok((
                Database { settings_drifted: is_drifted || marked.settings_drifted, settings: Some(settings), outdated_collation, schema, granted_writers, temp_file_limits, extensions, ..marked },
                refusal,
            ))
        });
        inspecting.await.unwrap_or_else(|failure| (held.observation(self.owner), Some(failure)))
    }
}

impl DatabaseEntry {
    fn observation(&self, owner: &str) -> Database {
        let (claim, mark) = self.ownership_comment(owner);
        let (schema, schema_basis, settings_drifted) = mark.map_or_default(|mark| (mark.schema.unwrap_or_default(), mark.schema_basis, mark.settings_pending));
        Database { owner: self.owner.clone(), claim, settings_drifted, schema, schema_basis, ..Database::default() }
    }
}

pub(super) fn blamed<'names>(role: &str, failure: PostgresError, users: impl IntoIterator<Item = &'names str>) -> Result<Vec<(String, PostgresError)>, PostgresError> {
    let mut users = users.into_iter();
    let Some(first) = users.next() else { return Err(failure) };
    let reason = format!("is unusable, for the reason named at database `{first}`");
    let others = users.map(|database| (database.to_owned(), PostgresError::refused(format_args!("role `{role}`"), &reason)));
    Ok(iter::once((first.to_owned(), failure)).chain(others).collect())
}

pub(super) fn by_database(failures: impl IntoIterator<Item = (String, PostgresError)>) -> BTreeMap<String, PostgresError> {
    failures.into_iter().into_group_map().into_iter().filter_map(|(database, causes)| Some((database, PostgresError::all(causes).err()?))).collect()
}
