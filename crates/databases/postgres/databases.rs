use core::{iter, mem, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use self::observation::by_database;
use crate::errors::PostgresError;
use crate::extensions::{self, ExtensionChange};
use crate::hazards::HazardKind;
use crate::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use crate::ownership::unowned;
use crate::roles::connection_limits::{ConnectionLimits, Demand};
use crate::roles::{self, Budget, IssuedLogin, LoginSpec, Role, RoleChange, RoleState};
use crate::schema::{Comparison, Declaration, Desired, Pending, SchemaRequest};
use crate::{pgbouncer::PoolerLimits, server::Server};

// --- [MODULES] -------------------------------------------------------------------------

mod execution;
mod observation;
pub(crate) mod settings;
mod templates;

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
    pub demand: Demand,
    pub temp_file_percent: Option<NonZero<u8>> = None,
}

impl<'spec> DatabaseSpec<'spec> {
    const fn is_retained(&self) -> bool { matches!(self.acquisition, Acquisition::Retain { .. }) }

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
        let is_ample = |limit: Option<i32>| match (limit, found.map_or(&[None][..], |held| &held.temp_file_limits)) {
            (None, [None]) => true,
            (Some(kibibytes), [Some(allowed)]) => allowed.parse::<i32>().is_ok_and(|allowed| [kibibytes, kibibytes / 2].contains(&allowed)),
            _ => false,
        };
        let limited = limit.filter(|&limit| !is_ample(limit));
        let editor = observed.roles.get(&roles.editor).filter(|role| role.state != RoleState::Unmanaged).map(|_| roles.editor.as_str());
        let library_path = |path: &str| self.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone()));
        let changes = [
            found.is_none().then(|| DatabaseChange::Create { owner: owner.to_owned() }),
            reowned.then(|| DatabaseChange::AlterOwner { owner: owner.to_owned() }),
            found.is_some_and(|held| held.outdated_collation.is_some()).then_some(DatabaseChange::RefreshCollation),
            extended.then(|| DatabaseChange::UpdateExtensions { extensions: extensions.clone(), library_paths: extensions::PATHS.into_iter().filter_map(library_path).collect() }),
            granted.then(|| DatabaseChange::GrantPrivileges { roles: roles.clone(), declared_schema: schema.is_some(), adopts: found.is_some_and(|held| self.adopts(held)) }),
            configured.then(|| DatabaseChange::Configure { settings: settings.clone() }),
            limited.map(|kibibytes| DatabaseChange::SetTempFileLimit { roles: roles.runtime().into_iter().chain(editor).map(str::to_owned).collect(), kibibytes }),
            self.declared().map(|declaration| DatabaseChange::ApplySchema(declaration.declared(roles.clone()))),
        ];
        changes.into_iter().flatten()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Retirement {
    #[default]
    Due,
    Deferred,
}

#[derive(Debug, Clone, Copy)]
pub struct ServerSpec<'spec> {
    pub databases: &'spec [DatabaseSpec<'spec>] = &[],
    pub logins: &'spec [LoginSpec<'spec>] = &[],
    pub issued: &'spec [IssuedLogin<'spec>] = &[],
    pub credentials: &'spec BTreeMap<String, &'spec SecretString> = const { &BTreeMap::new() },
    pub recorded: &'spec [(String, RoleNames)] = &[],
    pub recorded_logins: &'spec [&'spec str] = &[],
    pub revoked: &'spec BTreeSet<String> = const { &BTreeSet::new() },
    pub retirement: Retirement = Retirement::Due,
}

impl<'spec> ServerSpec<'spec> {
    // --- [DATABASES]

    fn selected(&self) -> impl Iterator<Item = &'spec DatabaseSpec<'spec>> { self.databases.iter().filter(|database| !database.is_retained()) }

    fn known(&self) -> impl Iterator<Item = (&str, &RoleNames)> {
        let declared = self.databases.iter().map(|database| (database.name, database.roles));
        declared.chain(self.recorded.iter().map(|(name, roles)| (name.as_str(), roles)))
    }

    fn settles(&self, database: &str) -> bool {
        let mut declared = self.databases.iter().filter(|spec| spec.name == database).peekable();
        match declared.peek() {
            Some(_) => declared.any(|spec| !spec.is_retained()),
            None => self.retirement == Retirement::Due,
        }
    }

    // --- [ROLES]

    fn required_roles(&self) -> impl Iterator<Item = &'spec str> {
        let own = self.selected().flat_map(|database| database.roles.runtime().into_iter().chain(database.schema_owner()));
        own.chain(self.logins.iter().map(|login| login.role))
    }

    fn preserved_roles(&self) -> BTreeSet<&str> {
        let writers = self.databases.iter().filter(|database| database.is_retained()).map(|database| database.roles.writer.as_str()).collect::<BTreeSet<_>>();
        self.known().filter(|(_, roles)| writers.contains(roles.writer.as_str())).flat_map(|(_, roles)| roles.iter()).collect()
    }

    fn known_roles(&self) -> impl Iterator<Item = &str> {
        let preserved = self.preserved_roles();
        let declared = self.databases.iter().flat_map(|database| database.roles.iter()).chain(self.logins.iter().map(|login| login.role));
        let recorded = self.recorded.iter().flat_map(|(_, roles)| {
            let is_withdrawn = self.revoked.contains(&roles.writer);
            roles.iter().filter(move |role| !is_withdrawn || roles.additional.iter().any(|further| further == *role))
        });
        declared.chain(recorded).chain(self.recorded_logins.iter().copied()).filter(move |role| !preserved.contains(role) && !self.revoked.contains(*role)).unique()
    }

    fn users(&self, role: &str) -> BTreeSet<&str> {
        let named = self.known().filter(|(_, roles)| roles.iter().any(|known| known == role)).map(|(name, _)| name);
        named.chain(self.logins.iter().filter(|login| login.role == role).flat_map(|login| login.pooled_clients.keys().copied())).collect()
    }

    fn served_roles(&self) -> BTreeSet<&'spec str> {
        let preserved = self.preserved_roles();
        self.required_roles().filter(|role| !preserved.contains(role)).collect()
    }

    fn served_logins(&self) -> impl Iterator<Item = &'spec IssuedLogin<'spec>> {
        let served = self.served_roles();
        self.issued.iter().filter(move |login| login.budget == Budget::Principal && served.contains(login.principal))
    }

    fn roles_with(&self, role: &str) -> Option<&RoleNames> { self.known().map(|(_, roles)| roles).find(|roles| roles.iter().any(|known| known == role)) }

    // --- [PLAN]

    #[must_use]
    pub fn plan(&self, observed: &LiveState, concurrency: NonZero<usize>) -> (ServerPlan, Vec<DatabaseRefusal>) {
        let limits = ConnectionLimits::divide(self, observed, concurrency);
        let (reading, managing): (Vec<&DatabaseSpec<'_>>, Vec<_>) = self.selected().partition(|spec| spec.acquisition == Acquisition::Read);
        let unpooled = self.selected().filter(|spec| limits.pooled.get(spec.roles.writer.as_str()) == Some(&0));
        let unpooled = unpooled.map(|spec| (spec.name, Refusal::Connections { available: limits.available }));
        let repeated = managing.iter().map(|spec| spec.name).duplicates().map(|name| (name, Refusal::Repeated));
        let unfit = self.selected().flat_map(|spec| spec.refusals(self, observed.databases.get(spec.name)).map(move |reason| (spec.name, reason)));
        let refusals = unpooled.chain(repeated).chain(unfit).map(|(name, reason)| DatabaseRefusal { database: name.to_owned(), reason }).collect::<Vec<_>>();

        let is_declared = |name: &str| managing.iter().any(|spec| spec.name == name && spec.declared().is_some());
        let reading = reading.into_iter().filter(|spec| is_declared(spec.name) || !observed.grants(spec.name, spec.roles));
        let reading = reading.map(|spec| (spec.name, DatabaseChange::GrantAccess { roles: spec.roles.clone() }));
        let managed = managing.iter().flat_map(|spec| spec.changes(observed, limits.temp_files.get(spec.roles.writer.as_str()).copied()).map(move |change| (spec.name, change)));
        let mut changes = managed.chain(reading).into_group_map();
        let databases = self.known().map(|(name, _)| name).unique().map(|name| (name.to_owned(), changes.remove(name).unwrap_or_default())).collect();

        let active = self.databases.iter().flat_map(|database| database.roles.runtime()).chain(self.logins.iter().map(|login| login.role)).collect::<BTreeSet<_>>();
        let leaving = self.issued.iter().filter(|login| login.budget == Budget::Principal && !active.contains(login.principal) && observed.has_login(login.user));
        let retired_logins = leaving.map(|login| (login.database.to_owned(), login.user.to_owned())).into_group_map().into_iter().collect();
        let pooler_limits = self.pooler_limits(limits.pooler, observed);
        let is_active = observed.open_files.is_none() || observed.pooler.as_ref().is_some_and(|active| active.includes(&pooler_limits));
        let roles = roles::changes(self.known_roles(), &limits.roles, &observed.roles);
        let own = self.issued.iter().filter(|login| login.budget != Budget::Principal);
        let logins = own.map(|login| (login.user.to_owned(), limits.roles.get(login.user).copied().filter(|_| limits.pooled.get(login.user) != Some(&0)))).collect::<BTreeMap<_, _>>();
        let pooler_limits = (!is_active && logins.values().all(Option::is_some)).then_some(pooler_limits);
        let plan = ServerPlan { roles, databases, logins, retired_logins, pooler_limits, defers: false };
        let plan = match self.retirement {
            Retirement::Due => plan,
            Retirement::Deferred => plan.before_retirement(observed),
        };
        let plan = plan.of(self, |database| self.settles(database));
        (plan.without(self, |database| refusals.iter().any(|refusal| refusal.database == database)), refusals)
    }

    fn pooler_limits(&self, PoolerLimits { clients, users }: PoolerLimits, observed: &LiveState) -> PoolerLimits {
        let own = self.issued.iter().filter(|login| login.budget != Budget::Principal).map(|login| login.user);
        let served = own.chain(self.served_roles()).collect::<BTreeSet<_>>();
        let live = observed.pooler.as_ref().map(|pooler| &pooler.users);
        let divided = users.into_iter().map(|(user, limits)| {
            let retained = live.and_then(|live| live.get(&user)).filter(|_| !served.contains(user.as_str()));
            let limits = retained.map_or(limits, |active| limits.narrowed(*active));
            (user, limits)
        });
        let divided = divided.collect::<BTreeMap<_, _>>();
        let sharing = self.issued.iter().filter(|login| login.budget == Budget::Principal);
        let shared = sharing.filter_map(|login| Some((login.user.to_owned(), *divided.get(login.principal)?)));
        let unknown = live.into_iter().flatten().filter(|_| self.retirement == Retirement::Deferred);
        let users = unknown.chain(&divided).map(|(user, limits)| (user.clone(), *limits)).chain(shared).collect();
        PoolerLimits { clients, users }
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
    pub issued: BTreeMap<String, Role>,
    pub databases: BTreeMap<String, Database>,
}

impl LiveState {
    fn grants(&self, database: &str, roles: &RoleNames) -> bool { self.databases.get(database).is_some_and(|held| held.granted_writers.contains(&roles.writer)) }

    fn is_pooled(&self, user: &str) -> bool { self.pooler.as_ref().is_some_and(|pooler| pooler.users.contains_key(user)) }

    fn has_login(&self, user: &str) -> bool { self.is_pooled(user) || self.issued.get(user).is_some_and(|login| login.state != RoleState::Unmanaged) }

    fn admits(&self, user: &str) -> bool { self.is_pooled(user) || self.issued.get(user).is_some_and(|login| !matches!(login.state, RoleState::Disabled | RoleState::Unmanaged)) }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseChange {
    Create { owner: String },
    Copy { template: String, roles: RoleNames, declared_schema: bool },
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
            Self::Copy { roles, .. } | Self::GrantPrivileges { roles, .. } | Self::GrantAccess { roles } | Self::ApplySchema(DeclaredSchema { roles, .. }) => roles.iter().any(|held| held == role),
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
    pub logins: BTreeMap<String, Option<i32>>,
    pub retired_logins: BTreeMap<String, Vec<String>>,
    pub pooler_limits: Option<PoolerLimits>,
    pub defers: bool,
}

impl ServerPlan {
    #[must_use]
    pub fn without(self, spec: &ServerSpec<'_>, is_excluded: impl Fn(&str) -> bool) -> Self {
        let is_whole = !spec.known().any(|(name, _)| is_excluded(name));
        let plan = self.of(spec, |database| !is_excluded(database));
        Self { pooler_limits: plan.pooler_limits.filter(|_| is_whole), ..plan }
    }

    fn of(mut self, spec: &ServerSpec<'_>, is_selected: impl Fn(&str) -> bool) -> Self {
        let (kept, excluded): (Vec<_>, Vec<_>) = spec.known().partition(|(name, _)| is_selected(name));
        let holds = |databases: &[(&str, &RoleNames)], role: &str| databases.iter().any(|(_, roles)| roles.iter().any(|known| known == role));
        self.roles.retain(|role, _| holds(&kept, role) || !holds(&excluded, role));
        self.databases.retain(|database, _| is_selected(database));
        self.retired_logins.retain(|database, _| is_selected(database));
        self
    }

    fn before_retirement(self, observed: &LiveState) -> Self {
        let defers = self.retired_logins.values().flatten().any(|user| observed.admits(user)) || self.roles.values().flatten().any(RoleChange::retires);
        let roles = self.roles.into_iter().filter_map(|(role, changes)| Some((role, RoleChange::before_retirement(changes)?))).collect();
        Self { roles, retired_logins: BTreeMap::new(), defers, ..self }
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
        let unmanaged =
            spec.logins.iter().map(|login| login.role).unique().filter(|role| *role != self.administrator.user && observed.roles.get(*role).is_some_and(|held| held.state == RoleState::Unmanaged));
        let unavailable = unmanaged.flat_map(|role| spec.users(role).into_iter().map(move |database| (database, role)));
        let mut failures = by_database(refusals.into_iter().map(|refusal| (refusal.database.clone(), refusal.into())).chain(unread));
        unavailable.for_each(|(database, role)| {
            failures.entry(database.to_owned()).or_insert_with(|| unowned("role", role));
        });
        failures.retain(|database, _| spec.settles(database));
        let mut plan = plan.without(spec, |database| failures.contains_key(database));
        let compared = self.compared_changes(mem::take(&mut plan.databases), observed).await;
        let (databases, uncompared): (BTreeMap<String, Vec<DatabaseChange>>, Vec<_>) = compared.into_iter().partition_result();
        failures.extend(uncompared);
        (ServerPlan { databases, ..plan }.without(spec, |database| failures.contains_key(database)), failures)
    }

    async fn compared_changes(&self, databases: BTreeMap<String, Vec<DatabaseChange>>, observed: &LiveState) -> Vec<Result<(String, Vec<DatabaseChange>), (String, PostgresError)>> {
        let requests = databases.iter().filter_map(|(database, changes)| {
            let schema = changes.iter().find_map(|change| if let DatabaseChange::ApplySchema(schema) = change { Some(schema.clone()) } else { None })?;
            let settings = changes.iter().find_map(|change| if let DatabaseChange::Configure { settings } = change { Some(settings) } else { None });
            let extensions = observed.extension_changes.get(database).map_or_default(Vec::as_slice);
            let is_early = settings.is_some()
                || changes.iter().any(|change| matches!(change, DatabaseChange::GrantPrivileges { .. } | DatabaseChange::AlterOwner { .. } | DatabaseChange::UpdateExtensions { .. }));
            let live = observed.databases.get(database);
            Some(SchemaRequest { database, schema, live, pending: Pending { creating: live.is_none(), extensions, settings }, is_early })
        });
        let mut compared = Box::pin(self.plan_schemas(requests.collect())).await;
        let resolved = databases.into_iter().map(|(database, changes)| {
            let mut altered = compared.remove(&database).transpose().map_err(|failure| (database.clone(), failure))?.flatten();
            let is_altered = altered.is_some();
            let changes = changes.into_iter().filter_map(|change| match change {
                DatabaseChange::ApplySchema(_) => altered.take().map(DatabaseChange::ApplySchema),
                DatabaseChange::GrantAccess { roles } if !is_altered && observed.grants(&database, &roles) => None,
                change => Some(change),
            });
            let changes = changes.collect();
            Ok((database, changes))
        });
        resolved.collect()
    }
}
