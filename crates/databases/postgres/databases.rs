use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::{execute, identifier};
use crate::errors::PostgresError;
use crate::maintenance::{ExtensionIndex, extension_indexes, refresh_collations};
use crate::ownership::{Cluster, HeldDatabase, Mark, unowned};
use crate::pgbouncer::PoolerLimits;
use crate::roles::connection_limits::{ConnectionLimits, required_roles};
use crate::roles::privileges::Reach;
use crate::roles::{self, LoginSpec, Role, RoleNames, RoleState};
use crate::schema::changes::HazardKind;
use crate::schema::{Comparison, Declaration, Desired};
use crate::server::{LiveState, MAX_IDENTIFIER_LENGTH, Server};
use crate::{database_settings, extensions};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Acquisition {
    #[default]
    Create,
    Adopt,
    Read,
}

#[derive(Debug, Clone, Copy)]
pub struct DatabaseSpec<'spec> {
    pub name: &'spec str,
    pub acquisition: Acquisition = Acquisition::Create,
    pub roles: &'spec RoleNames,
    pub extensions: &'spec BTreeMap<String, Option<String>>,
    pub settings: &'spec BTreeMap<String, String>,
    pub schema: Option<Desired<'spec>>,
    pub replicas: usize,
    pub reserved_connections: u32 = 1,
    pub temp_file_percent: Option<NonZero<u8>> = None,
}

impl<'spec> DatabaseSpec<'spec> {
    fn setting(&self, name: &str) -> Option<&'spec String> { self.settings.iter().find(|(held, _)| held.eq_ignore_ascii_case(name)).map(|(_, value)| value) }
}

#[derive(Debug, Clone, Copy)]
pub struct ServerSpec<'spec> {
    pub databases: &'spec [DatabaseSpec<'spec>],
    pub logins: &'spec [LoginSpec<'spec>],
    pub recorded: &'spec BTreeMap<String, RoleNames>,
}

impl ServerSpec<'_> {
    fn known(&self) -> impl Iterator<Item = (&str, &RoleNames)> {
        let declared = self.databases.iter().map(|database| (database.name, database.roles));
        declared.chain(self.recorded.iter().map(|(name, roles)| (name.as_str(), roles)))
    }

    fn users(&self, role: &str) -> BTreeSet<&str> {
        let named = self.known().filter(|(_, roles)| roles.iter().any(|held| held == role)).map(|(name, _)| name);
        named.chain(self.logins.iter().filter(|login| login.role == role).flat_map(|login| login.pooled_clients.keys().copied())).collect()
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Claim {
    #[default]
    Nobody,
    Own,
    Another,
}

#[derive(Debug, Clone, Default)]
pub struct Database {
    pub owner: String,
    pub claim: Claim,
    pub settings_drifted: bool,
    pub outdated_collation: Option<String>,
    pub schema: SchemaState,
    pub schema_basis: Option<String>,
    pub privileges_current: bool,
    pub temp_file_limits: Vec<Option<i32>>,
    pub extensions: BTreeMap<String, String>,
    pub extension_indexes: Vec<ExtensionIndex>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaState {
    #[default]
    Empty,
    Unmanaged,
    Pending,
    Applied(String),
}

impl SchemaState {
    #[must_use]
    pub fn digest(&self) -> Option<&str> {
        match self {
            Self::Applied(digest) => Some(digest),
            Self::Empty | Self::Unmanaged | Self::Pending => None,
        }
    }

    const fn is_managed(&self) -> bool { matches!(self, Self::Pending | Self::Applied(_)) }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseChange {
    CreateRole { role: String },
    ResetPassword { role: String },
    EnableLogin { role: String },
    DisableRole { role: String },
    RestrictRole { role: String },
    LimitConnections { role: String, connections: i32 },
    CreateDatabase { database: String, owner: String },
    AlterOwner { database: String, owner: String },
    RefreshCollation { database: String },
    GrantPrivileges { database: String, roles: RoleNames, declared_schema: bool, adopts: bool },
    GrantAccess { database: String, roles: RoleNames },
    SetTempFileLimit { database: String, roles: Vec<String>, kibibytes: Option<i32> },
    UpdateExtensions { database: String, extensions: BTreeMap<String, Option<String>>, library_paths: BTreeMap<String, String> },
    Configure { database: String, settings: BTreeMap<String, String> },
    ApplySchema { database: String, roles: RoleNames, files: Vec<(PathBuf, Vec<u8>)>, allowed_hazards: BTreeSet<HazardKind>, digest: String, lock_timeout: Duration, compared: Option<Result<Box<Comparison>, String>> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChangeTarget<'change> {
    Role(&'change str),
    Database(&'change str),
}

impl DatabaseChange {
    #[must_use]
    pub fn target(&self) -> ChangeTarget<'_> {
        match self {
            Self::CreateRole { role } | Self::ResetPassword { role } | Self::EnableLogin { role } | Self::DisableRole { role } | Self::RestrictRole { role } | Self::LimitConnections { role, .. } =>
                ChangeTarget::Role(role),
            Self::CreateDatabase { database, .. }
            | Self::AlterOwner { database, .. }
            | Self::RefreshCollation { database }
            | Self::GrantPrivileges { database, .. }
            | Self::GrantAccess { database, .. }
            | Self::SetTempFileLimit { database, .. }
            | Self::UpdateExtensions { database, .. }
            | Self::Configure { database, .. }
            | Self::ApplySchema { database, .. } => ChangeTarget::Database(database),
        }
    }

    fn database(&self) -> Option<&str> {
        match self.target() {
            ChangeTarget::Database(database) => Some(database),
            ChangeTarget::Role(_) => None,
        }
    }

    fn session<'change>(&'change self, maintenance: &'change str) -> &'change str {
        match self {
            Self::CreateDatabase { .. } | Self::AlterOwner { .. } => maintenance,
            _ => self.database().unwrap_or(maintenance),
        }
    }

    fn required_roles(&self) -> Vec<&str> {
        match self {
            Self::CreateDatabase { owner, .. } | Self::AlterOwner { owner, .. } => vec![owner],
            Self::GrantPrivileges { roles, .. } | Self::GrantAccess { roles, .. } | Self::ApplySchema { roles, .. } => roles.iter().collect(),
            Self::SetTempFileLimit { roles, .. } => roles.iter().map(String::as_str).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DatabaseRefusal {
    #[error("database {database} needs a pooled connection for its replicas, where the server leaves {available} for every database")]
    Connections { database: String, available: i32 },
    #[error("database {database} does not exist on the server")]
    Absent { database: String },
    #[error("database {database} is created or adopted by more than one declaration, where one alone can own it")]
    Repeated { database: String },
    #[error("database {database} needs the name `{name}`, which PostgreSQL cuts at {MAX_IDENTIFIER_LENGTH} bytes")]
    LongName { database: String, name: String },
    #[error("database {database} cannot gain or lose a declared schema once it holds objects")]
    SchemaManagement { database: String },
    #[error("database {database} declares `{}`, where a schema reads the `.sql` files at the top of its folder alone", path.display())]
    SchemaFile { database: String, path: PathBuf },
    #[error("database {database} holds {}, where schema {expected} was applied before", found.as_ref().map_or_else(|| "no declared schema".to_owned(), |found| format!("schema {found}")))]
    SchemaChanged { database: String, expected: String, found: Option<String> },
}

impl DatabaseRefusal {
    #[must_use]
    pub fn database(&self) -> &str {
        let (Self::Absent { database }
        | Self::Repeated { database }
        | Self::LongName { database, .. }
        | Self::Connections { database, .. }
        | Self::SchemaManagement { database }
        | Self::SchemaFile { database, .. }
        | Self::SchemaChanged { database, .. }) = self;
        database
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerPlan {
    pub changes: Vec<DatabaseChange>,
    pub pooler_limits: Option<PoolerLimits>,
}

impl ServerPlan {
    #[must_use]
    pub fn without(self, spec: &ServerSpec<'_>, is_excluded: impl Fn(&str) -> bool) -> Self {
        let (excluded, roles): (BTreeSet<_>, Vec<_>) = spec.known().filter(|(name, _)| is_excluded(name)).unzip();
        let roles = roles.into_iter().flat_map(RoleNames::iter).collect::<BTreeSet<_>>();
        let changes = self.changes.into_iter().filter(|change| match change.target() {
            ChangeTarget::Database(database) => !excluded.contains(database),
            ChangeTarget::Role(role) => !roles.contains(role),
        });
        Self { changes: changes.collect(), pooler_limits: self.pooler_limits.filter(|_| excluded.is_empty()) }
    }

    #[must_use]
    pub fn of(mut self, spec: &ServerSpec<'_>, is_selected: impl Fn(&str) -> bool) -> Self {
        let pooler_limits = self.pooler_limits.take();
        Self { pooler_limits, ..self.without(spec, |database| !is_selected(database)) }
    }

    #[must_use]
    pub fn created(&self) -> BTreeSet<String> {
        self.changes.iter().filter_map(|change| if let DatabaseChange::CreateDatabase { database, .. } = change { Some(database.clone()) } else { None }).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

impl<'spec> ServerSpec<'spec> {
    #[must_use]
    pub fn plan(&self, observed: &LiveState, concurrency: NonZero<usize>) -> (ServerPlan, Vec<DatabaseRefusal>) {
        let limits = ConnectionLimits::divide(self, observed, concurrency);
        let unpooled = iter::zip(self.databases, &limits.pooled).filter(|(_, (_, connections))| *connections == 0);
        let connections = unpooled.map(|(spec, _)| DatabaseRefusal::Connections { database: spec.name.to_owned(), available: limits.available });
        let repeated =
            self.databases.iter().filter(|spec| spec.acquisition != Acquisition::Read).map(|spec| spec.name).duplicates().map(|name| DatabaseRefusal::Repeated { database: name.to_owned() });
        let long = self.databases.iter().flat_map(|spec| {
            let names = iter::once(spec.name).chain(spec.roles.iter()).filter(|name| name.len() > MAX_IDENTIFIER_LENGTH);
            names.map(|name| DatabaseRefusal::LongName { database: spec.name.to_owned(), name: name.to_owned() })
        });
        let is_created = |name: &str| self.databases.iter().any(|spec| spec.name == name && spec.acquisition == Acquisition::Create);
        let planned = self.databases.iter().map(|spec| match (spec.acquisition, observed.databases.get(spec.name)) {
            (Acquisition::Adopt | Acquisition::Read, None) if !is_created(spec.name) => (Vec::new(), vec![DatabaseRefusal::Absent { database: spec.name.to_owned() }]),
            (Acquisition::Read, found) => {
                let granting = found.is_none_or(|held| !held.privileges_current).then(|| DatabaseChange::GrantAccess { database: spec.name.to_owned(), roles: spec.roles.clone() });
                (granting.into_iter().collect(), Vec::new())
            }
            (Acquisition::Create, None) if let Some(Desired::Applied(_)) = spec.schema => (Vec::new(), vec![DatabaseRefusal::Absent { database: spec.name.to_owned() }]),
            (_, Some(held)) if let Some(Desired::Applied(expected)) = spec.schema && held.schema.digest() != Some(expected) => {
                let found = held.schema.digest().map(str::to_owned);
                (Vec::new(), vec![DatabaseRefusal::SchemaChanged { database: spec.name.to_owned(), expected: expected.to_owned(), found }])
            }
            (Acquisition::Create | Acquisition::Adopt, found) => spec.changes(observed, found, limits.temp_files.get(spec.roles.writer.as_str()).copied()),
        });
        let (changes, refusals): (Vec<_>, Vec<_>) = planned.unzip();
        let refusals = connections.chain(repeated).chain(long).chain(refusals.into_iter().flatten()).collect::<Vec<_>>();
        let changes = iter::zip(self.databases, changes).sorted_by_key(|(spec, _)| spec.acquisition == Acquisition::Read).flat_map(|(_, steps)| steps);
        let changes = roles::changes(&limits.roles, &observed.roles).into_iter().chain(changes).collect();
        let is_active = observed.open_files.is_none() || observed.pooler.as_ref().is_some_and(|active| active.includes(&limits.pooler));
        let plan = ServerPlan { changes, pooler_limits: (!is_active).then_some(limits.pooler) };
        (plan.without(self, |database| refusals.iter().any(|refusal| refusal.database() == database)), refusals)
    }

    #[must_use]
    pub fn pooled_connections(&self, observed: &LiveState, concurrency: NonZero<usize>) -> BTreeMap<&'spec str, u64> {
        ConnectionLimits::divide(self, observed, concurrency).pooled.into_iter().collect()
    }
}

impl DatabaseSpec<'_> {
    fn changes(&self, observed: &LiveState, found: Option<&Database>, temp_file_limit: Option<i32>) -> (Vec<DatabaseChange>, Vec<DatabaseRefusal>) {
        let Self { name, acquisition, roles, extensions, settings, schema, .. } = *self;
        let database = || name.to_owned();
        let declared = match schema {
            Some(Desired::Declared(declared)) => Some(declared),
            Some(Desired::Applied(_)) | None => None,
        };
        let adopts = acquisition == Acquisition::Adopt && found.is_some_and(|held| held.claim != Claim::Own);
        let (files, misplaced): (Vec<_>, Vec<_>) = declared.into_iter().flat_map(Declaration::ordered).partition_map(|file| match file {
            Ok((path, bytes)) => Either::Left((path.clone(), bytes.clone())),
            Err(path) => Either::Right(DatabaseRefusal::SchemaFile { database: database(), path: path.clone() }),
        });
        let is_kept = adopts || found.is_none_or(|held| held.schema == SchemaState::Empty || held.schema.is_managed() == schema.is_some());
        let refusals = misplaced.into_iter().chain((!is_kept).then(|| DatabaseRefusal::SchemaManagement { database: database() })).collect();
        let owner = if schema.is_some() { &roles.owner } else { &roles.writer };
        let reowned = found.is_some_and(|held| held.owner != *owner && (adopts || held.schema == SchemaState::Empty || held.owner == roles.reader || held.schema.is_managed() == schema.is_some()));
        let extended = observed.extension_changes.get(name).is_some_and(|changes| !changes.is_empty());
        let configured = found.map_or(!settings.is_empty(), |held| held.settings_drifted) || extended && settings.keys().any(|setting| setting.contains('.'));
        let granted = reowned || extended || found.is_none_or(|held| !held.privileges_current || held.claim != Claim::Own);
        let limit = match self.setting("temp_file_limit") {
            Some(_) => Some(None),
            None => temp_file_limit.map(Some),
        };
        let limited = limit.filter(|limit| found.map_or(&[None][..], |held| &held.temp_file_limits) != [*limit]);
        let changes = [
            found.is_none().then(|| DatabaseChange::CreateDatabase { database: database(), owner: owner.clone() }),
            reowned.then(|| DatabaseChange::AlterOwner { database: database(), owner: owner.clone() }),
            found.is_some_and(|held| held.outdated_collation.is_some()).then(|| DatabaseChange::RefreshCollation { database: database() }),
            extended.then(|| DatabaseChange::UpdateExtensions {
                database: database(),
                extensions: extensions.clone(),
                library_paths: extensions::PATHS.into_iter().filter_map(|path| self.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone()))).collect(),
            }),
            granted.then(|| DatabaseChange::GrantPrivileges { database: database(), roles: roles.clone(), declared_schema: schema.is_some(), adopts }),
            configured.then(|| DatabaseChange::Configure { database: database(), settings: settings.clone() }),
            limited.map(|kibibytes| DatabaseChange::SetTempFileLimit { database: database(), roles: roles.runtime().map(str::to_owned).to_vec(), kibibytes }),
            declared.map(|declared| DatabaseChange::ApplySchema {
                database: database(),
                roles: roles.clone(),
                files,
                allowed_hazards: declared.allowed_hazards.clone(),
                digest: declared.digest(),
                lock_timeout: declared.lock_timeout,
                compared: None,
            }),
        ];
        (changes.into_iter().flatten().collect(), refusals)
    }
}

impl Server<'_> {
    pub async fn plan(&self, spec: &ServerSpec<'_>, observed: &LiveState, unread: BTreeMap<String, PostgresError>) -> (ServerPlan, BTreeMap<String, PostgresError>) {
        let (plan, refusals) = spec.plan(observed, self.concurrency);
        let refused = refusals.into_iter().map(|refusal| (refusal.database().to_owned(), refusal.into())).chain(unread);
        let mut failures = by_database(refused);
        let ServerPlan { changes, pooler_limits } = plan.without(spec, |database| failures.contains_key(database));
        let prepares = |change: &DatabaseChange| {
            matches!(change, DatabaseChange::GrantPrivileges { .. } | DatabaseChange::AlterOwner { .. } | DatabaseChange::UpdateExtensions { .. } | DatabaseChange::Configure { .. })
        };
        let changing = changes.iter().filter(|change| prepares(change)).filter_map(|change| change.database().map(str::to_owned)).collect::<BTreeSet<_>>();
        let comparing = stream::iter(changes).map(async |change| {
            let database = change.database().unwrap_or_default().to_owned();
            let extensions = observed.extension_changes.get(&database).map_or_default(Vec::as_slice);
            Box::pin(self.compared(change, observed.databases.get(&database), extensions, changing.contains(&database))).await.map_err(|failure| (database, Box::new(failure)))
        });
        let (compared, uncompared): (Vec<_>, Vec<_>) = comparing.buffered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        failures.extend(uncompared.into_iter().map(|(database, failure)| (database, *failure)));
        let planned = ServerPlan { changes: compared.into_iter().flatten().collect(), pooler_limits };
        (planned.without(spec, |database| failures.contains_key(database)), failures)
    }

    pub async fn reconcile(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<BTreeSet<String>, PostgresError> {
        let (observed, unread) = self.observe(spec, credentials).await?;
        let (plan, refused) = self.plan(spec, &observed, unread).await;
        let failed = Mutex::new(refused);
        let settled = async |database: &str, result: Result<(), PostgresError>| {
            drop(result.err().and_then(|failure| failed.lock().insert(database.to_owned(), failure)));
        };
        let left = self.apply(&plan, &BTreeSet::new(), &|role| credentials.get(role).copied(), async |_, _| Ok(()), settled).await;
        let failed = failed.into_inner();
        let created = plan.created().into_iter().filter(|database| !failed.contains_key(database)).collect();
        NEVec::try_from_vec(failed.into_values().chain(left).collect()).map_or(Ok(created), |failures| Err(PostgresError::independent(failures)))
    }
}

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn observe(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<(LiveState, BTreeMap<String, PostgresError>), PostgresError> {
        let known_databases = spec.known().map(|(name, _)| name).unique().collect::<Vec<_>>();
        let known_roles = spec.known().flat_map(|(_, roles)| roles.iter()).chain(spec.logins.iter().map(|login| login.role)).unique().collect::<Vec<_>>();
        let reading = self.endpoints.with_session(self.endpoints.database, async |connection| Ok(Cluster::read(connection, self.endpoints.superuser, (&known_databases, &known_roles)).await?));
        let (cluster, measured, console) = tokio::join!(reading, self.measured(), self.endpoints.observe_pooler());
        let (mut cluster, measured, (pooler, connected)) = (cluster?, measured?, console?.unzip());
        cluster.roles.iter_mut().for_each(|(role, held)| held.is_connected |= connected.as_ref().is_some_and(|roles| roles.contains(role)));

        let (required, adopted) = (required_roles(spec), self.adopted(spec, &cluster));
        let withheld = self.withheld(spec, &cluster, (&required, &adopted))?;
        let is_withheld = |name: &str| withheld.iter().any(|(database, _)| database == name);
        let (inspected, others): (Vec<_>, Vec<_>) = cluster.databases.iter().partition(|(name, _)| spec.databases.iter().any(|database| database.name == name.as_str()) && !is_withheld(name));
        let read = stream::iter(inspected).map(async |(name, held)| match self.database(spec, &cluster, (name, held)).await {
            Ok((database, refusal)) => Ok(((name.clone(), database), refusal.map(|failure| (name.clone(), failure)))),
            Err(failure) => Err((name.clone(), failure)),
        });
        let (read, unread): (Vec<_>, Vec<_>) = read.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        let (mut databases, refused): (BTreeMap<_, _>, Vec<_>) = read.into_iter().unzip();
        let is_readable = |name: &str| !is_withheld(name) && (databases.contains_key(name) || !cluster.databases.contains_key(name));
        let resolvable = spec.databases.iter().filter(|database| database.acquisition != Acquisition::Read && is_readable(database.name)).copied().collect::<Vec<_>>();
        let (extension_changes, unresolved) = self.extension_changes(&resolvable, &databases).await?;
        let identified = stream::iter(&cluster.roles)
            .map(async |(role, held)| (role, self.role(role, held, credentials.get(role).copied(), (&required, &adopted)).await))
            .buffer_unordered(self.concurrency.get())
            .collect::<Vec<_>>()
            .await;
        databases.extend(others.into_iter().map(|(name, held)| (name.clone(), held.database(self.owner))));
        let (roles, unidentified): (BTreeMap<_, _>, Vec<_>) = identified
            .into_iter()
            .map(|(role, outcome)| match outcome {
                Ok(held) => ((role.clone(), held), None),
                Err(failure) => ((role.clone(), Role { state: RoleState::Foreign, connection_limit: None, .. }), Some(blamed(role, failure, spec.users(role)))),
            })
            .unzip();
        let unidentified = unidentified.into_iter().flatten().collect::<Result<Vec<_>, _>>()?;
        let live = LiveState {
            administrator: Some(self.endpoints.administrator.to_owned()),
            max_connections: cluster.max_connections.cast_unsigned(),
            reserved_connections: cluster.reserved_connections.cast_unsigned(),
            library_paths: cluster.library_paths,
            pooler,
            extension_changes,
            roles,
            databases,
            ..measured
        };
        let failures = withheld.into_iter().chain(unread).chain(refused.into_iter().flatten()).chain(unresolved).chain(unidentified.into_iter().flatten());
        Ok((live, by_database(failures)))
    }

    fn adopted<'spec>(&self, spec: &ServerSpec<'spec>, cluster: &Cluster) -> BTreeSet<&'spec str> {
        let first =
            spec.databases.iter().filter(|database| database.acquisition == Acquisition::Adopt && cluster.databases.get(database.name).is_some_and(|held| held.mark(self.owner).0 == Claim::Nobody));
        first.flat_map(|database| database.roles.iter()).filter(|role| *role != self.endpoints.administrator).collect()
    }

    fn withheld(&self, spec: &ServerSpec<'_>, cluster: &Cluster, (required, adopted): (&BTreeSet<&str>, &BTreeSet<&str>)) -> Result<Vec<(String, PostgresError)>, PostgresError> {
        let databases = spec.databases.iter().filter(|database| cluster.withholds_database((database.name, database.roles), self.owner, database.acquisition));
        let roles = required.iter().filter(|role| **role != self.endpoints.administrator && cluster.withholds_role(role, self.owner, adopted));
        let roles = roles.map(|role| blamed(role, unowned("role", role), spec.users(role))).collect::<Result<Vec<_>, _>>()?;
        Ok(databases.map(|database| (database.name.to_owned(), unowned("database", database.name))).chain(roles.into_iter().flatten()).collect())
    }

    async fn database(&self, spec: &ServerSpec<'_>, cluster: &Cluster, (name, held): (&str, &HeldDatabase)) -> Result<(Database, Option<PostgresError>), PostgresError> {
        #[derive(FromRow)]
        struct Row {
            temp_file_limits: Vec<Option<i32>>,
            #[sqlx(json)]
            extensions: BTreeMap<String, String>,
            outdated_collation: Option<String>,
            has_objects: bool,
        }
        let declared = || spec.databases.iter().filter(|database| database.name == name);
        let managed = declared().find(|database| database.acquisition != Acquisition::Read);
        let inspecting = self.endpoints.with_session(name, async |connection| {
            let query = sqlx::query_as::<_, Row>(include_str!("databases.sql")).bind(managed.map_or_else(Vec::new, |database| database.roles.runtime().to_vec())).bind(self.reserved_schemas);
            let Row { temp_file_limits, extensions, outdated_collation, has_objects } = query.fetch_one(&mut *connection).await?;
            let uses_extensions = managed.is_some() && extensions.keys().any(|extension| extension != "plpgsql");
            let extension_indexes = OptionFuture::from(uses_extensions.then(|| extension_indexes(&mut *connection))).await.transpose()?.unwrap_or_default();
            let mut privileges_current = true;
            for DatabaseSpec { roles, acquisition, .. } in declared() {
                let reach = if *acquisition == Acquisition::Read { Reach::Access } else { Reach::Managed };
                let exist = roles.runtime().iter().all(|role| cluster.roles.contains_key(*role));
                privileges_current &= exist && self.pending_privileges(&mut *connection, roles, reach).await?.is_empty();
            }
            let drifted = OptionFuture::from(managed.map(|database| database_settings::pending(connection, name, database.settings))).await.transpose();
            let (is_drifted, refusal) = drifted.map_or_else(|failure| (false, Some(failure.within(self.endpoints.administrator, name))), |changes| (changes.flatten().is_some(), None));
            let (claim, mark) = held.mark(self.owner);
            let is_pending = managed.is_some_and(|database| database.roles.owner == held.owner) && cluster.is_own(&held.owner, self.owner);
            let settings_drifted = is_drifted || mark.as_ref().is_some_and(|mark| mark.settings_pending);
            let (recorded, schema_basis) = mark.map_or_default(|mark| (mark.schema, mark.schema_basis));
            let schema = recorded.unwrap_or(match (has_objects, is_pending) {
                (false, _) => SchemaState::Empty,
                (true, true) => SchemaState::Pending,
                (true, false) => SchemaState::Unmanaged,
            });
            Ok((Database { owner: held.owner.clone(), claim, settings_drifted, outdated_collation, schema, schema_basis, privileges_current, temp_file_limits, extensions, extension_indexes }, refusal))
        });
        inspecting.await
    }
}

impl HeldDatabase {
    fn database(&self, owner: &str) -> Database {
        let (claim, mark) = self.mark(owner);
        Database { owner: self.owner.clone(), claim, schema: mark.and_then(|mark| mark.schema).unwrap_or_default(), ..Database::default() }
    }
}

fn blamed<'names>(role: &str, failure: PostgresError, users: impl IntoIterator<Item = &'names str>) -> Result<Vec<(String, PostgresError)>, PostgresError> {
    let mut users = users.into_iter().map(str::to_owned);
    match users.next() {
        None => Err(failure),
        Some(first) => {
            let others =
                users.map(|database| (database, PostgresError::refused(format_args!("role `{role}`"), format_args!("is unusable, for the reason named at database `{first}`")))).collect::<Vec<_>>();
            Ok(iter::once((first, failure)).chain(others).collect())
        }
    }
}

fn by_database(failures: impl IntoIterator<Item = (String, PostgresError)>) -> BTreeMap<String, PostgresError> {
    let grouped = failures.into_iter().into_group_map().into_iter();
    grouped.filter_map(|(database, causes)| Some((database, PostgresError::independent(NEVec::try_from_vec(causes)?)))).collect()
}

// --- [EXECUTION]

impl Server<'_> {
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
        let listing = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let others = sqlx::query_scalar(OTHERS).bind(known.iter().copied().collect::<Vec<_>>()).bind(self.reserved_schemas);
            Ok(others.fetch_all(connection).await?.into_iter().collect())
        });
        listing.await
    }

    pub async fn drop_database(&self, database: &str, roles: &RoleNames) -> Result<(), PostgresError> {
        const HELD_ELSEWHERE: &str = "
            SELECT coalesce(datname::text, current_database()), array_agg(DISTINCT rolname::text),
                   string_agg(DISTINCT format('%I owns %s', rolname, CASE dbid WHEN 0 THEN pg_describe_object(classid, objid, 0) ELSE format('objects in database %I', datname) END), ', ')
                       FILTER (WHERE deptype = 'o' AND classid NOT IN ('pg_catalog.pg_default_acl'::regclass, 'pg_catalog.pg_user_mapping'::regclass))
            FROM pg_catalog.pg_shdepend JOIN pg_catalog.pg_roles role ON refclassid = 'pg_catalog.pg_authid'::regclass AND refobjid = role.oid LEFT JOIN pg_catalog.pg_database held ON held.oid = dbid
            WHERE rolname = ANY($1) AND datname IS DISTINCT FROM $2
              AND NOT (classid = 'pg_catalog.pg_database'::regclass AND objid IN (SELECT oid FROM pg_catalog.pg_database WHERE datname = $2)) GROUP BY 1";
        let names = roles.iter().collect::<Vec<_>>();
        let dropping = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let cluster = Cluster::read(&mut *connection, false, (&[database], &names)).await?;
            let is_used = |role: &str| cluster.databases.values().any(|held| roles.runtime().contains(&role) || held.owner == role);
            let withheld = names.iter().filter(|role| is_used(role) && cluster.withholds_role(role, self.owner, const { &BTreeSet::new() })).map(|role| unowned("role", role));
            let refused = withheld.chain(cluster.withholds_database((database, roles), self.owner, Acquisition::Create).then(|| unowned("database", database)));
            NEVec::try_from_vec(refused.collect()).map_or(Ok(()), |refused| Err(PostgresError::independent(refused)))?;
            let owned = cluster.roles.iter().filter(|(_, held)| held.claim(self.owner) == Claim::Own).map(|(role, _)| role.as_str()).collect::<Vec<_>>();
            let elsewhere = async |session: &mut PgConnection| sqlx::query_as::<_, (String, Vec<String>, Option<String>)>(HELD_ELSEWHERE).bind(&owned).bind(database).fetch_all(session).await;
            let unless = |held: String| held.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("cannot be dropped with its roles, as {held}")));
            let granted = elsewhere(&mut *connection).await?;
            unless(granted.iter().filter_map(|(.., objects)| objects.as_deref()).join(", "))?;
            roles::assume(&mut *connection, &owned).await?;
            for (other, holders, _) in &granted {
                let revoked = holders.iter().map(|role| format!("DROP OWNED BY {}", identifier(role))).join("; ");
                self.endpoints.with_session(other, async |session| Ok(execute(session, revoked).await?)).await?;
            }
            unless(elsewhere(&mut *connection).await?.iter().map(|(other, holders, _)| format!("{} hold privileges in database {other}", holders.iter().format(", "))).join(", "))?;
            for held in cluster.databases.keys() {
                execute(&mut *connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(held))).await?;
            }
            Ok(execute(connection, owned.iter().map(|role| format!("DROP ROLE IF EXISTS {}", identifier(role))).join("; ")).await?)
        });
        dropping.await
    }

    pub async fn apply<'credentials, E: From<PostgresError>>(
        &self,
        plan: &ServerPlan,
        databases: &BTreeSet<&str>,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
        before_schema: impl AsyncFn(&str, &(dyn Fn(&str) -> bool + Sync)) -> Result<(), E>,
        settled: impl AsyncFn(&str, Result<(), E>),
    ) -> Vec<E> {
        let (roles, changing): (Vec<_>, Vec<_>) =
            plan.changes.iter().into_group_map_by(|change| change.target()).into_iter().sorted_by_key(|(target, _)| *target).partition_map(|(target, steps)| match target {
                ChangeTarget::Role(role) => Either::Left((role, steps)),
                ChangeTarget::Database(database) => Either::Right((database, steps)),
            });
        let limit = self.concurrency.get();
        let (unprepared, limited) = tokio::join!(self.apply_roles(&roles, credential), OptionFuture::from(plan.pooler_limits.as_ref().map(|limits| self.limit_pooler(limits))));
        let is_retired = |name: &str| plan.changes.iter().any(|change| matches!(change, DatabaseChange::DisableRole { role } if role == name));
        let (retiring, failed): (Vec<_>, Vec<_>) = unprepared.into_iter().partition(|(role, _)| is_retired(role));
        let unready = failed.iter().map(|(role, _)| *role).collect::<BTreeSet<_>>();
        let is_ready = |role: &str| !unready.contains(role);

        let targets = databases.iter().map(|&database| (database, Vec::new())).chain(changing).collect::<BTreeMap<_, _>>();
        let (blocked, unclaimed): (Vec<_>, Vec<_>) = failed
            .into_iter()
            .map(|(role, failure)| {
                let users = targets.iter().filter(|(_, steps)| steps.iter().any(|change| change.required_roles().contains(&role)));
                blamed(role, failure, users.map(|(database, _)| *database))
            })
            .partition_result();
        let mut blocked = by_database(blocked.into_iter().flatten());
        let targets = targets.into_iter().map(|(database, steps)| (database, steps, blocked.remove(database)));
        let settling = stream::iter(targets).map(async |(database, steps, refusal)| {
            let applied = async {
                refusal.map_or(Ok(()), Err)?;
                self.apply_target(&steps, credential).await?;
                before_schema(database, &is_ready).await?;
                for change in &steps {
                    self.apply_schema(change, credential).await?;
                }
                Ok::<_, E>(())
            };
            let applied = applied.await;
            settled(database, applied).await;
        });
        settling.buffer_unordered(limit).collect::<()>().await;
        retiring.into_iter().map(|(_, failure)| failure).chain(unclaimed).chain(limited.and_then(Result::err)).map(E::from).collect()
    }

    async fn apply_roles<'plan, 'credentials>(
        &self,
        roles: &[(&'plan str, Vec<&'plan DatabaseChange>)],
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
    ) -> Vec<(&'plan str, PostgresError)> {
        let unreached = |role: &str| PostgresError::refused(format_args!("role `{role}`"), "was not reached, as the session that changes roles failed before");
        let applying = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let (mut pending, mut failed) = (roles.iter(), Vec::new());
            for (role, steps) in pending.by_ref() {
                let applied = async {
                    for change in steps {
                        self.apply_change(&mut *connection, change, credential).await?;
                    }
                    Ok::<_, PostgresError>(())
                };
                if let Err(failure) = applied.await {
                    failed.push((*role, failure.within(self.endpoints.administrator, self.endpoints.database)));
                    if connection.ping().await.is_err() {
                        break;
                    }
                }
            }
            Ok(failed.into_iter().chain(pending.map(|(role, _)| (*role, unreached(role)))).collect())
        });
        match OptionFuture::from((!roles.is_empty()).then_some(applying)).await {
            None => Vec::new(),
            Some(Ok(failed)) => failed,
            Some(Err(failure)) => {
                let mut opening = Some(failure);
                roles.iter().map(|(role, _)| (*role, opening.take().unwrap_or_else(|| unreached(role)))).collect()
            }
        }
    }

    async fn apply_target<'credentials>(&self, changes: &[&DatabaseChange], credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync)) -> Result<(), PostgresError> {
        let maintenance = self.endpoints.database;
        let changes = changes.iter().copied().filter(|change| !matches!(change, DatabaseChange::ApplySchema { .. })).collect::<Vec<_>>();
        for steps in changes.chunk_by(|left, right| left.session(maintenance) == right.session(maintenance)) {
            let within = steps.first().map_or(maintenance, |change| change.session(maintenance));
            let applying = self.endpoints.with_session(within, async |connection| {
                for change in steps {
                    self.apply_change(connection, change, credential).await?;
                }
                let is_configured = steps.iter().any(|change| matches!(change, DatabaseChange::Configure { .. } | DatabaseChange::SetTempFileLimit { .. }));
                if is_configured && self.endpoints.pooler.is_some() && self.endpoints.reconnect_pooler(Some(within), self.drain).await? {
                    Mark::update(connection, (within, self.owner), |mark| Mark { settings_pending: false, ..mark }).await?;
                }
                Ok(())
            });
            applying.await?;
        }
        Ok(())
    }

    async fn apply_change<'credentials>(
        &self,
        connection: &mut PgConnection,
        change: &DatabaseChange,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
    ) -> Result<(), PostgresError> {
        let password = |role: &str| credential(role).ok_or_else(|| PostgresError::refused(format_args!("role `{role}`"), "has no recorded password"));
        match change {
            DatabaseChange::CreateRole { role } => execute(connection, roles::login("CREATE", role, password(role)?, self.owner)).await?,
            DatabaseChange::ResetPassword { role } | DatabaseChange::EnableLogin { role } => execute(connection, roles::login("ALTER", role, password(role)?, self.owner)).await?,
            DatabaseChange::DisableRole { role } => self.disable(connection, role).await?,
            DatabaseChange::RestrictRole { role } => roles::restrict(connection, role).await?,
            DatabaseChange::LimitConnections { role, connections } => execute(connection, format!("ALTER ROLE {} CONNECTION LIMIT {connections}", identifier(role))).await?,
            DatabaseChange::CreateDatabase { database, owner } => {
                roles::assume(connection, &[owner]).await?;
                execute(connection, format!("CREATE DATABASE {} OWNER {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::AlterOwner { database, owner } => {
                roles::assume(connection, &[owner]).await?;
                execute(connection, format!("ALTER DATABASE {} OWNER TO {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::RefreshCollation { database } => refresh_collations(connection, database).await?,
            DatabaseChange::GrantPrivileges { database, roles, declared_schema, adopts } => self.grant_privileges(connection, database, roles, (*declared_schema, *adopts)).await?,
            DatabaseChange::GrantAccess { roles, .. } => self.reconcile_privileges(connection, roles, Reach::Access).await?,
            DatabaseChange::SetTempFileLimit { database, roles, kibibytes } => {
                self.configure(connection, database, async |session| Ok(database_settings::limit_temp_files(session, database, roles, *kibibytes).await?)).await?;
            }
            DatabaseChange::UpdateExtensions { database, extensions, library_paths } => extensions::apply(connection, database, extensions, library_paths).await?,
            DatabaseChange::Configure { database, settings } => {
                self.configure(connection, database, async |session| database_settings::apply(session, database, settings).await).await?;
            }
            DatabaseChange::ApplySchema { .. } => (),
        }
        Ok(())
    }

    async fn configure(&self, connection: &mut PgConnection, database: &str, change: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>) -> Result<(), PostgresError> {
        let mut transaction = connection.begin().await?;
        change(&mut transaction).await?;
        Mark::update(&mut transaction, (database, self.owner), |mark| Mark { settings_pending: self.endpoints.pooler.is_some(), ..mark }).await?;
        Ok(transaction.commit().await?)
    }
}

impl Server<'_> {
    #[cfg_attr(not(feature = "docker"), expect(clippy::unused_async, reason = "Only a container is measured"))]
    async fn measured(&self) -> Result<LiveState, PostgresError> {
        #[cfg(feature = "docker")]
        if let Some(container) = self.endpoints.container {
            let open_files = self.endpoints.pooler.map(|_| crate::docker::Container::OPEN_FILES);
            return Ok(LiveState { open_files, free_bytes: container.free_bytes().await?, ..LiveState::default() });
        }
        Ok(LiveState::default())
    }

    async fn limit_pooler(&self, limits: &PoolerLimits) -> Result<(), PostgresError> {
        #[cfg(feature = "docker")]
        if let Some(container) = self.endpoints.container {
            container.write_limits(limits).await?;
        }
        self.endpoints.reload_pooler(limits).await
    }
}
