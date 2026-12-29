use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{path::PathBuf, sync::nonpoison::Mutex};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::{Server, execute, identifier};
#[cfg(feature = "docker")]
use crate::docker::Container;
use crate::errors::PostgresError;
use crate::extensions::{self, ExtensionChange};
use crate::hazards::HazardKind;
use crate::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use crate::maintenance::refresh_collations;
use crate::ownership::{ClusterCatalog, DatabaseEntry, OwnershipComment, unowned};
use crate::roles::{self, LoginSpec, Role, RoleChange, RoleState};
use crate::schema::{Comparison, Declaration, Desired, Pending, changes::Catalog};
use crate::{pgbouncer::PoolerLimits, roles::connection_limits::ConnectionLimits, roles::privileges::PrivilegeScope};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod settings;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Acquisition {
    #[default]
    Create,
    Adopt,
    Read,
    Retain {
        schema: bool,
    },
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
    pub surge: usize = 0,
    pub reserved_connections: u32 = 1,
    pub temp_file_percent: Option<NonZero<u8>> = None,
}

impl<'spec> DatabaseSpec<'spec> {
    pub(crate) fn schema_owner(&self) -> Option<&'spec str> {
        let managed = match self.acquisition {
            Acquisition::Retain { schema } => schema,
            Acquisition::Create | Acquisition::Adopt | Acquisition::Read => self.schema.is_some(),
        };
        managed.then_some(self.roles.owner.as_str())
    }

    pub(crate) fn setting(&self, name: &str) -> Option<&'spec String> { self.settings.iter().find(|(held, _)| held.eq_ignore_ascii_case(name)).map(|(_, value)| value) }

    fn declared(&self) -> Option<Declaration<'spec>> {
        match self.schema {
            Some(Desired::Declared(declared)) if self.acquisition != Acquisition::Read => Some(declared),
            _ => None,
        }
    }

    fn adopts(&self, held: &Database) -> bool { self.acquisition == Acquisition::Adopt && held.claim != Claim::Own }

    fn refusals(&self, server: &ServerSpec<'_>, found: Option<&Database>) -> impl Iterator<Item = Refusal> {
        let is_created = server.selected().any(|spec| spec.name == self.name && spec.acquisition == Acquisition::Create);
        let schema = self.schema.filter(|_| self.acquisition != Acquisition::Read);
        let is_kept = |held: &Database| self.acquisition == Acquisition::Read || self.adopts(held) || held.schema == SchemaState::Empty || held.schema.is_managed() == schema.is_some();
        let state = match (found, schema) {
            (None, _) => (!is_created || matches!(schema, Some(Desired::Applied(_)))).then_some(Refusal::Absent),
            (Some(held), Some(Desired::Applied(expected))) if held.schema.digest() != Some(expected) =>
                Some(Refusal::SchemaChanged { expected: expected.to_owned(), found: held.schema.digest().map(str::to_owned) }),
            (Some(held), _) => (!is_kept(held)).then_some(Refusal::SchemaManagement),
        };
        let long = iter::once(self.name).chain(self.roles.iter()).filter(|name| name.len() > MAX_IDENTIFIER_LENGTH).map(|name| Refusal::LongName { name: name.to_owned() });
        let misplaced = self.declared().into_iter().flat_map(Declaration::ordered).filter_map(Result::err).map(|path| Refusal::SchemaFile { path: path.clone() });
        long.chain(state).chain(misplaced)
    }

    fn changes(&self, observed: &LiveState, temp_file_limit: Option<i32>) -> impl Iterator<Item = DatabaseChange> {
        let Self { name, roles, extensions, settings, schema, .. } = *self;
        let found = observed.databases.get(name);
        let owner = roles.database_owner(schema.is_some());
        let reowned = found.is_some_and(|held| held.owner != owner);
        let extended = observed.extension_changes.get(name).is_some_and(|changes| !changes.is_empty());
        let configured = found.map_or(!settings.is_empty(), |held| held.settings_drifted) || extended && settings.keys().any(|setting| setting.contains('.'));
        let granted = reowned || extended || !observed.grants(name, roles) || found.is_some_and(|held| held.claim != Claim::Own);
        let limit = match self.setting("temp_file_limit") {
            Some(_) => Some(None),
            None => temp_file_limit.map(Some),
        };
        let limited = limit.filter(|limit| found.map_or(&[None][..], |held| &held.temp_file_limits) != [limit.map(|kibibytes| kibibytes.to_string())]);
        let library_path = |path: &str| self.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone()));
        let changes = [
            found.is_none().then(|| DatabaseChange::Create { owner: owner.to_owned() }),
            reowned.then(|| DatabaseChange::AlterOwner { owner: owner.to_owned() }),
            found.is_some_and(|held| held.outdated_collation.is_some()).then_some(DatabaseChange::RefreshCollation),
            extended.then(|| DatabaseChange::UpdateExtensions { extensions: extensions.clone(), library_paths: extensions::PATHS.into_iter().filter_map(library_path).collect() }),
            granted.then(|| DatabaseChange::GrantPrivileges { roles: roles.clone(), declared_schema: schema.is_some(), adopts: found.is_some_and(|held| self.adopts(held)) }),
            configured.then(|| DatabaseChange::Configure { settings: settings.clone() }),
            limited.map(|kibibytes| DatabaseChange::SetTempFileLimit { roles: roles.runtime().map(str::to_owned).to_vec(), kibibytes }),
            self.declared().map(|declared| {
                DatabaseChange::ApplySchema(DeclaredSchema {
                    roles: roles.clone(),
                    files: declared.ordered().filter_map(Result::ok).map(|(path, bytes)| (path.clone(), bytes.clone())).collect(),
                    allowed_hazards: declared.allowed_hazards.clone(),
                    digest: declared.digest(),
                    lock_timeout: declared.lock_timeout,
                    compared: None,
                    reviewed: declared.reviewed.cloned(),
                })
            }),
        ];
        changes.into_iter().flatten()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ServerSpec<'spec> {
    pub databases: &'spec [DatabaseSpec<'spec>],
    pub logins: &'spec [LoginSpec<'spec>],
    pub recorded: &'spec [(String, RoleNames)],
    pub recorded_logins: &'spec [&'spec str] = &[],
}

impl<'spec> ServerSpec<'spec> {
    fn selected(&self) -> impl Iterator<Item = &'spec DatabaseSpec<'spec>> { self.databases.iter().filter(|database| !matches!(database.acquisition, Acquisition::Retain { .. })) }

    fn known(&self) -> impl Iterator<Item = (&str, &RoleNames)> {
        let declared = self.databases.iter().map(|database| (database.name, database.roles));
        declared.chain(self.recorded.iter().map(|(name, roles)| (name.as_str(), roles)))
    }

    fn known_roles(&self) -> impl Iterator<Item = &str> {
        let retained = self.databases.iter().filter(|database| matches!(database.acquisition, Acquisition::Retain { .. }));
        let writers = retained.map(|database| database.roles.writer.as_str()).collect::<BTreeSet<_>>();
        let preserved = self.known().filter(|(_, roles)| writers.contains(roles.writer.as_str())).flat_map(|(_, roles)| roles.iter()).collect::<BTreeSet<_>>();
        let declared = self.known().flat_map(|(_, roles)| roles.iter()).chain(self.logins.iter().map(|login| login.role));
        declared.chain(self.recorded_logins.iter().copied()).filter(move |role| !preserved.contains(role)).unique()
    }

    fn users(&self, role: &str) -> BTreeSet<&str> {
        let named = self.known().filter(|(_, roles)| roles.iter().any(|held| held == role)).map(|(name, _)| name);
        named.chain(self.logins.iter().filter(|login| login.role == role).flat_map(|login| login.pooled_clients.keys().copied())).collect()
    }

    #[must_use]
    pub fn plan(&self, observed: &LiveState, concurrency: NonZero<usize>) -> (ServerPlan, Vec<DatabaseRefusal>) {
        let limits = ConnectionLimits::divide(self, observed, concurrency);
        let (reading, managing): (Vec<&DatabaseSpec<'_>>, Vec<_>) = self.selected().partition(|spec| spec.acquisition == Acquisition::Read);
        let unpooled = self.selected().filter(|spec| limits.pooled.get(spec.roles.writer.as_str()) == Some(&0));
        let unpooled = unpooled.map(|spec| (spec.name, Refusal::Connections { available: limits.available }));
        let repeated = managing.iter().map(|spec| spec.name).duplicates().map(|name| (name, Refusal::Repeated));
        let stated = self.selected().flat_map(|spec| spec.refusals(self, observed.databases.get(spec.name)).map(move |reason| (spec.name, reason)));
        let refusals = unpooled.chain(repeated).chain(stated).map(|(name, reason)| DatabaseRefusal { database: name.to_owned(), reason }).collect::<Vec<_>>();
        let is_declared = |name: &str| managing.iter().any(|spec| spec.name == name && spec.declared().is_some());
        let reading = reading.into_iter().filter(|spec| is_declared(spec.name) || !observed.grants(spec.name, spec.roles));
        let reading = reading.map(|spec| (spec.name.to_owned(), DatabaseChange::GrantAccess { roles: spec.roles.clone() }));
        let managed = managing.iter().flat_map(|spec| spec.changes(observed, limits.temp_files.get(spec.roles.writer.as_str()).copied()).map(move |change| (spec.name.to_owned(), change)));
        let is_active = observed.open_files.is_none() || observed.pooler.as_ref().is_some_and(|active| active.includes(&limits.pooler));
        let plan = ServerPlan {
            roles: roles::changes(self.known_roles(), &limits.roles, &observed.roles),
            databases: managed.chain(reading).into_group_map().into_iter().collect(),
            pooler_limits: (!is_active).then_some(limits.pooler),
        };
        (plan.without(self, |database| refusals.iter().any(|refusal| refusal.database == database)), refusals)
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
    pub settings: Option<BTreeMap<String, String>>,
    pub outdated_collation: Option<String>,
    pub schema: SchemaState,
    pub schema_basis: Option<String>,
    pub granted_writers: BTreeSet<String>,
    pub temp_file_limits: Vec<Option<String>>,
    pub extensions: BTreeMap<String, String>,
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

#[derive(Debug, Clone, Default)]
pub struct LiveState {
    pub administrator: Option<String>,
    pub max_connections: u32,
    pub reserved_connections: u32,
    pub open_files: Option<u64>,
    pub free_bytes: Option<u64>,
    pub library_paths: BTreeMap<String, String>,
    pub pooler: Option<PoolerLimits>,
    pub extension_changes: BTreeMap<String, Vec<ExtensionChange>>,
    pub roles: BTreeMap<String, Role>,
    pub databases: BTreeMap<String, Database>,
}

impl LiveState {
    fn grants(&self, database: &str, roles: &RoleNames) -> bool { self.databases.get(database).is_some_and(|held| held.granted_writers.contains(&roles.writer)) }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseChange {
    Create { owner: String },
    AlterOwner { owner: String },
    RefreshCollation,
    UpdateExtensions { extensions: BTreeMap<String, Option<String>>, library_paths: BTreeMap<String, String> },
    GrantPrivileges { roles: RoleNames, declared_schema: bool, adopts: bool },
    Configure { settings: BTreeMap<String, String> },
    SetTempFileLimit { roles: Vec<String>, kibibytes: Option<i32> },
    ApplySchema(DeclaredSchema),
    GrantAccess { roles: RoleNames },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredSchema {
    pub roles: RoleNames,
    pub files: Vec<(PathBuf, Vec<u8>)>,
    pub allowed_hazards: BTreeSet<HazardKind>,
    pub digest: String,
    pub lock_timeout: Duration,
    pub compared: Option<Result<Box<Comparison>, String>>,
    pub reviewed: Option<crate::schema::Reviewed>,
}

impl DatabaseChange {
    fn requires(&self, role: &str) -> bool {
        match self {
            Self::Create { owner } | Self::AlterOwner { owner } => owner == role,
            Self::GrantPrivileges { roles, .. } | Self::GrantAccess { roles } | Self::ApplySchema(DeclaredSchema { roles, .. }) => roles.iter().any(|held| held == role),
            Self::SetTempFileLimit { roles, .. } => roles.iter().any(|held| held == role),
            Self::RefreshCollation | Self::UpdateExtensions { .. } | Self::Configure { .. } => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Effect {
    Rows,
    Privileges,
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("database {database} {reason}")]
pub struct DatabaseRefusal {
    pub database: String,
    pub reason: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("needs a pooled connection for its replicas, where the server leaves {available} for every database")]
    Connections { available: i32 },
    #[error("does not exist on the server")]
    Absent,
    #[error("is created or adopted by more than one declaration, where one alone can own it")]
    Repeated,
    #[error("needs the name `{name}`, which PostgreSQL cuts at {MAX_IDENTIFIER_LENGTH} bytes")]
    LongName { name: String },
    #[error("cannot gain or lose a declared schema once it holds objects")]
    SchemaManagement,
    #[error("declares `{}`, where a schema reads the `.sql` files at the top of its folder alone", path.display())]
    SchemaFile { path: PathBuf },
    #[error("declares `{statement}` in `{}`, where a schema changes no {effect}", path.display())]
    SchemaStatement { path: PathBuf, statement: String, effect: Effect },
    #[error("holds {}, where schema {expected} was applied before", found.as_ref().map_or_else(|| "no declared schema".to_owned(), |found| format!("schema {found}")))]
    SchemaChanged { expected: String, found: Option<String> },
    #[error("has catalog {found}, where its applied schema recorded {}", expected.as_deref().unwrap_or("no catalog"))]
    CatalogChanged { expected: Option<String>, found: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerPlan {
    pub roles: BTreeMap<String, Vec<RoleChange>>,
    pub databases: BTreeMap<String, Vec<DatabaseChange>>,
    pub pooler_limits: Option<PoolerLimits>,
}

impl ServerPlan {
    #[must_use]
    pub fn without(mut self, spec: &ServerSpec<'_>, is_excluded: impl Fn(&str) -> bool) -> Self {
        let (excluded, kept): (Vec<_>, Vec<_>) = spec.known().partition(|(name, _)| is_excluded(name));
        let holds = |databases: &[(&str, &RoleNames)], role: &str| databases.iter().any(|(_, roles)| roles.iter().any(|held| held == role));
        self.roles.retain(|role, _| holds(&kept, role) || !holds(&excluded, role));
        self.databases.retain(|database, _| !is_excluded(database));
        Self { pooler_limits: self.pooler_limits.filter(|_| excluded.is_empty()), ..self }
    }

    #[must_use]
    pub fn of(mut self, spec: &ServerSpec<'_>, is_selected: impl Fn(&str) -> bool) -> Self {
        let pooler_limits = self.pooler_limits.take();
        Self { pooler_limits, ..self.without(spec, |database| !is_selected(database)) }
    }

    pub fn created(&self) -> impl Iterator<Item = &str> {
        self.databases.iter().filter(|(_, changes)| matches!(changes.as_slice(), [DatabaseChange::Create { .. }, ..])).map(|(database, _)| database.as_str())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

impl Server<'_> {
    pub async fn plan(&self, spec: &ServerSpec<'_>, observed: &LiveState, unread: BTreeMap<String, PostgresError>) -> (ServerPlan, BTreeMap<String, PostgresError>) {
        let (plan, refusals) = spec.plan(observed, self.concurrency);
        let unmanaged = spec
            .logins
            .iter()
            .map(|login| login.role)
            .unique()
            .filter(|role| *role != self.endpoints.administrator && observed.roles.get(*role).is_some_and(|held| held.state == RoleState::Unmanaged));
        let unavailable = unmanaged.flat_map(|role| spec.users(role).into_iter().map(move |database| (database, role)));
        let mut failures = by_database(refusals.into_iter().map(|refusal| (refusal.database.clone(), refusal.into())).chain(unread));
        unavailable.for_each(|(database, role)| {
            failures.entry(database.to_owned()).or_insert_with(|| unowned("role", role));
        });
        let ServerPlan { roles, databases: planned, pooler_limits } = plan.without(spec, |database| failures.contains_key(database));
        let comparing = stream::iter(planned).map(async |(database, changes)| match Box::pin(self.compared_changes(&database, changes, observed)).await {
            Ok(changes) => Ok((database, changes)),
            Err(failure) => Err((database, failure)),
        });
        let compared = comparing.buffered(self.concurrency.get()).collect::<Vec<_>>().await;
        let (mut databases, uncompared): (BTreeMap<String, Vec<DatabaseChange>>, Vec<_>) = compared.into_iter().partition_result();
        databases.retain(|_, changes| !changes.is_empty());
        failures.extend(uncompared);
        (ServerPlan { roles, databases, pooler_limits }.without(spec, |database| failures.contains_key(database)), failures)
    }

    async fn compared_changes(&self, database: &str, changes: Vec<DatabaseChange>, observed: &LiveState) -> Result<Vec<DatabaseChange>, PostgresError> {
        let settings = changes.iter().find_map(|change| if let DatabaseChange::Configure { settings } = change { Some(settings.clone()) } else { None });
        let pending = Pending { creating: !observed.databases.contains_key(database), extensions: observed.extension_changes.get(database).map_or_default(Vec::as_slice), settings: settings.as_ref() };
        let is_early =
            settings.is_some() || changes.iter().any(|change| matches!(change, DatabaseChange::GrantPrivileges { .. } | DatabaseChange::AlterOwner { .. } | DatabaseChange::UpdateExtensions { .. }));
        let (mut compared, mut is_altered) = (Vec::with_capacity(changes.len()), false);
        for change in changes {
            compared.extend(match change {
                DatabaseChange::ApplySchema(schema) => {
                    let altered = Box::pin(self.plan_schema(database, schema, observed.databases.get(database), pending, is_early)).await?;
                    is_altered = altered.is_some();
                    altered.map(DatabaseChange::ApplySchema)
                }
                DatabaseChange::GrantAccess { roles } if !is_altered && observed.grants(database, &roles) => None,
                change => Some(change),
            });
        }
        Ok(compared)
    }

    pub async fn reconcile(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<BTreeSet<String>, PostgresError> {
        let (observed, unread) = self.observe(spec, credentials).await?;
        let (plan, refused) = self.plan(spec, &observed, unread).await;
        let failed = Mutex::new(refused);
        let settled = async |database: &str, result: Result<(), PostgresError>| failed.lock().extend(result.err().map(|failure| (database.to_owned(), failure)));
        let left = self.apply(&plan, &BTreeSet::new(), &|role| credentials.get(role).copied(), async |_, _| Ok(()), settled).await;
        let failed = failed.into_inner();
        let created = plan.created().filter(|database| !failed.contains_key(*database)).map(str::to_owned).collect();
        PostgresError::all(failed.into_values().chain(left)).map(|()| created)
    }
}

// --- [OBSERVATION]

impl Server<'_> {
    #[must_use]
    pub fn pooler_capacity(&self) -> Option<u64> {
        cfg_select! {
            feature = "docker" => self.endpoints.container.map(|_| Container::OPEN_FILES),
            _ => None,
        }
    }

    pub async fn observe(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<(LiveState, BTreeMap<String, PostgresError>), PostgresError> {
        let known_databases = spec.known().map(|(name, _)| name).unique().collect::<Vec<_>>();
        let known_roles = spec.known_roles().collect::<Vec<_>>();
        let reading = self.with_cluster(self.endpoints.database, None, async |connection| Ok(ClusterCatalog::read(connection, self.endpoints.superuser, (&known_databases, &known_roles)).await?));
        let measuring = async {
            #[cfg(feature = "docker")]
            if let Some(container) = self.endpoints.container {
                return container.free_bytes().await;
            }
            Ok::<_, PostgresError>(None)
        };
        let (cluster, measured, console) = tokio::join!(reading, measuring, self.endpoints.with_pooler(PoolerLimits::observe));
        let (mut cluster, free_bytes, (pooler, connected)) = (cluster?, measured?, console?.unzip());
        cluster.roles.iter_mut().for_each(|(role, held)| held.is_connected |= connected.as_ref().is_some_and(|roles| roles.contains(role)));

        let own = spec.selected().flat_map(|database| database.roles.runtime().into_iter().chain(database.schema_owner()));
        let required = own.chain(spec.logins.iter().map(|login| login.role)).collect::<BTreeSet<_>>();
        let is_unmarked = |name: &str| cluster.databases.get(name).is_some_and(|held| held.ownership_comment(self.owner).0 == Claim::Nobody);
        let adopting = spec.selected().filter(|database| database.acquisition == Acquisition::Adopt && is_unmarked(database.name));
        let adopted = adopting.flat_map(|database| database.roles.iter()).filter(|role| *role != self.endpoints.administrator).collect::<BTreeSet<_>>();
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
        let identifying = stream::iter(&cluster.roles).map(async |(role, held)| {
            let role_databases = spec.users(role);
            let identity = self.role(role, held, credentials.get(role).copied(), (&required, &adopted, &role_databases)).await;
            let (known, failure) = identity.map_or_else(|failure| (Role { state: RoleState::Unmanaged, connection_limit: None, .. }, Some(failure)), |known| (known, None));
            ((role.clone(), known), failure.map(|failure| blamed(role, failure, role_databases)))
        });
        let (roles, unidentified): (BTreeMap<_, _>, Vec<_>) = identifying.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().unzip();
        let unidentified = unidentified.into_iter().flatten().collect::<Result<Vec<_>, _>>()?;
        let live = LiveState {
            administrator: Some(self.endpoints.administrator.to_owned()),
            max_connections: cluster.max_connections.cast_unsigned(),
            reserved_connections: cluster.reserved_connections.cast_unsigned(),
            open_files: self.endpoints.pooler.and(self.pooler_capacity()),
            free_bytes,
            library_paths: cluster.library_paths,
            pooler,
            extension_changes,
            roles,
            databases,
        };
        let withheld = withheld.into_iter().map(|name| (name.to_owned(), unowned("database", name)));
        let failures = withheld.chain(unidentified.into_iter().flatten()).chain(unread.into_iter().flatten()).chain(unresolved);
        Ok((live, by_database(failures)))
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
            let query = sqlx::query_as::<_, Row>(include_str!("databases.sql")).bind(managed.map_or_else(Vec::new, |database| database.roles.runtime().to_vec())).bind(self.reserved_schemas);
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
            let (is_drifted, refusal) = drifted.map_or_else(|failure| (false, Some(failure.with_session_context(self.endpoints.administrator, name))), |changes| (changes.flatten().is_some(), None));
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

fn blamed<'names>(role: &str, failure: PostgresError, users: impl IntoIterator<Item = &'names str>) -> Result<Vec<(String, PostgresError)>, PostgresError> {
    let mut users = users.into_iter();
    let Some(first) = users.next() else { return Err(failure) };
    let reason = format!("is unusable, for the reason named at database `{first}`");
    let others = users.map(|database| (database.to_owned(), PostgresError::refused(format_args!("role `{role}`"), &reason)));
    Ok(iter::once((first.to_owned(), failure)).chain(others).collect())
}

fn by_database(failures: impl IntoIterator<Item = (String, PostgresError)>) -> BTreeMap<String, PostgresError> {
    failures.into_iter().into_group_map().into_iter().filter_map(|(database, causes)| Some((database, PostgresError::all(causes).err()?))).collect()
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
        let listing = self.with_cluster(self.endpoints.database, None, async |connection| {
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
        let dropping = self.with_cluster(self.endpoints.database, None, async |connection| {
            let cluster = ClusterCatalog::read(&mut *connection, false, (&[database], &roles.iter().collect::<Vec<_>>())).await?;
            let (owned, unmarked): (Vec<_>, Vec<_>) = cluster.roles.iter().partition_map(|(role, held)| match held.claim(self.owner) {
                Claim::Own => Either::Left(role.as_str()),
                Claim::Nobody | Claim::Another => Either::Right(role.as_str()),
            });
            let is_used = |role: &str| cluster.databases.values().any(|held| roles.runtime().contains(&role) || held.owner == role);
            let withheld = unmarked.into_iter().filter(|role| is_used(role)).map(|role| unowned("role", role));
            let refused = withheld.chain(cluster.withholds_database((database, roles), self.owner, Acquisition::Create).then(|| unowned("database", database)));
            PostgresError::all(refused)?;
            let elsewhere = async |session: &mut PgConnection| sqlx::query_as::<_, (String, Vec<String>, Option<String>)>(HELD_ELSEWHERE).bind(&owned).bind(database).fetch_all(session).await;
            let unless = |held: String| held.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("cannot be dropped with its roles, as {held}")));
            let granted = elsewhere(&mut *connection).await?;
            unless(granted.iter().filter_map(|(.., objects)| objects.as_deref()).join(", "))?;
            roles::assume(&mut *connection, &owned).await?;
            for (other, holders, _) in &granted {
                let revoked = holders.iter().map(|role| format!("DROP OWNED BY {}", identifier(role))).join("; ");
                self.with_cluster(other, None, async |session| Ok(execute(session, revoked).await?)).await?;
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
        let password = |role: &str| credential(role).ok_or_else(|| PostgresError::refused(format_args!("role `{role}`"), "has no recorded password"));
        let changing = plan.databases.iter().map(|(database, steps)| (database.as_str(), steps.as_slice()));
        let targets = databases.iter().map(|&database| (database, &[][..])).chain(changing).collect::<BTreeMap<_, _>>();
        let limiting = OptionFuture::from(plan.pooler_limits.as_ref().map(|limits| self.endpoints.limit_pooler(limits)));
        let (unprepared, limited) = if plan.roles.is_empty() && self.system.is_none() {
            (Vec::new(), limiting.await)
        } else {
            let preparing = self.with_cluster(self.endpoints.database, None, async |connection| Ok(tokio::join!(self.apply_roles(connection, &plan.roles, &password), limiting)));
            match Box::pin(preparing).await {
                Ok(prepared) => prepared,
                Err(failure) => {
                    for &database in targets.keys() {
                        settled(database, Err(PostgresError::refused(database, &failure).into())).await;
                    }
                    return vec![failure.into()];
                }
            }
        };
        let is_retired = |role: &str| plan.roles.get(role).is_some_and(|steps| steps.contains(&RoleChange::Disable));
        let unready = unprepared.iter().map(|(role, _)| *role).filter(|role| !is_retired(role)).collect::<BTreeSet<_>>();
        let is_ready = |role: &str| !unready.contains(role);

        let (blocked, unclaimed): (Vec<_>, Vec<_>) = unprepared
            .into_iter()
            .map(|(role, failure)| {
                let users = targets.iter().filter(|(_, steps)| !is_ready(role) && steps.iter().any(|change| change.requires(role)));
                blamed(role, failure, users.map(|(database, _)| *database))
            })
            .partition_result();
        let mut blocked = by_database(blocked.into_iter().flatten());
        let targets = targets.into_iter().map(|(database, steps)| (database, steps, blocked.remove(database)));
        let settling = stream::iter(targets).map(async |(database, steps, refusal)| {
            let applied = async {
                refusal.map_or(Ok(()), Err)?;
                let (preparing, finishing) = steps.split_at(steps.iter().position(|change| matches!(change, DatabaseChange::ApplySchema(_))).unwrap_or(steps.len()));
                self.apply_target(database, preparing).await?;
                before_schema(database, &is_ready).await?;
                if let [DatabaseChange::ApplySchema(schema), access @ ..] = finishing {
                    self.apply_schema(database, schema, password(&schema.roles.owner)?).await?;
                    self.apply_target(database, access).await?;
                }
                Ok::<_, E>(())
            };
            let applied = applied.await;
            settled(database, applied).await;
        });
        settling.buffer_unordered(self.concurrency.get()).collect::<()>().await;
        unclaimed.into_iter().chain(limited.and_then(Result::err)).map(E::from).collect()
    }

    async fn apply_roles<'plan, 'credentials>(
        &self,
        connection: &mut PgConnection,
        roles: &'plan BTreeMap<String, Vec<RoleChange>>,
        password: &(impl Fn(&str) -> Result<&'credentials SecretString, PostgresError> + Sync),
    ) -> Vec<(&'plan str, PostgresError)> {
        let (mut pending, mut failed) = (roles.iter(), Vec::new());
        for (role, steps) in pending.by_ref() {
            let applied = async {
                for change in steps {
                    self.change_role(connection, role, change, password).await?;
                }
                Ok::<_, PostgresError>(())
            };
            if let Err(failure) = applied.await {
                failed.push((role.as_str(), failure.with_session_context(self.endpoints.administrator, self.endpoints.database)));
                if connection.ping().await.is_err() {
                    break;
                }
            }
        }
        let unreached = |role: &str| PostgresError::refused(format_args!("role `{role}`"), "was not reached, as the session that changes roles failed before");
        failed.extend(pending.map(|(role, _)| (role.as_str(), unreached(role))));
        failed
    }

    async fn apply_target(&self, database: &str, changes: &[DatabaseChange]) -> Result<(), PostgresError> {
        for steps in changes.chunk_by(|before, _| !matches!(before, DatabaseChange::Create { .. })) {
            let within = if matches!(steps, [DatabaseChange::Create { .. }]) { self.endpoints.database } else { database };
            let applying = self.with_cluster(within, None, async |connection| {
                for change in steps {
                    self.change_database(connection, database, change).await?;
                }
                let is_configured = steps.iter().any(|change| matches!(change, DatabaseChange::Configure { .. } | DatabaseChange::SetTempFileLimit { .. }));
                if is_configured && self.endpoints.reconnect_pooler(Some(within), self.drain).await? {
                    OwnershipComment::update(connection, (within, self.owner), |mark| OwnershipComment { settings_pending: false, ..mark }).await?;
                }
                Ok(())
            });
            applying.await?;
        }
        Ok(())
    }

    async fn change_database(&self, connection: &mut PgConnection, database: &str, change: &DatabaseChange) -> Result<(), PostgresError> {
        match change {
            DatabaseChange::Create { owner } => {
                roles::assume(connection, &[owner]).await?;
                execute(connection, format!("CREATE DATABASE {} OWNER {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::AlterOwner { owner } => {
                let former = sqlx::query_scalar::<_, String>("SELECT pg_get_userbyid(datdba)::text FROM pg_catalog.pg_database WHERE datname = $1").bind(database).fetch_one(&mut *connection).await?;
                roles::assume(connection, &[owner, &former]).await?;
                execute(connection, format!("ALTER DATABASE {} OWNER TO {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::RefreshCollation => refresh_collations(connection, database).await?,
            DatabaseChange::UpdateExtensions { extensions, library_paths } => extensions::apply(connection, database, extensions, library_paths).await?,
            DatabaseChange::GrantPrivileges { roles, declared_schema, adopts } => self.grant_privileges(connection, database, roles, (*declared_schema, *adopts)).await?,
            DatabaseChange::GrantAccess { roles } => self.reconcile_privileges(connection, roles, PrivilegeScope::Access).await?,
            DatabaseChange::Configure { settings } => self.configure(connection, database, async |session| settings::apply(session, database, settings).await).await?,
            DatabaseChange::SetTempFileLimit { roles, kibibytes } => {
                let limit = kibibytes.map_or_else(|| "RESET temp_file_limit".to_owned(), |limit| format!("SET temp_file_limit = {limit}"));
                let limited = roles.iter().map(|role| format!("ALTER ROLE {} IN DATABASE {} {limit}", identifier(role), identifier(database))).join("; ");
                self.configure(connection, database, async |session| Ok(execute(session, limited).await?)).await?;
            }
            DatabaseChange::ApplySchema(_) => (),
        }
        Ok(())
    }

    async fn configure(&self, connection: &mut PgConnection, database: &str, change: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>) -> Result<(), PostgresError> {
        let mut transaction = connection.begin().await?;
        change(&mut transaction).await?;
        OwnershipComment::update(&mut transaction, (database, self.owner), |mark| OwnershipComment { settings_pending: self.endpoints.pooler.is_some(), ..mark }).await?;
        Ok(transaction.commit().await?)
    }
}
