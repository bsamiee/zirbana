use core::{mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::{Either, Itertools, chain};
use nonempty_collections::NEVec;
use serde::Deserialize;

use super::observation::by_subject;
use super::{Acquisition, Claim, Database, DatabaseSpec, LiveState, Retirement, SchemaState, ServerSpec, Settings, Subject};
use crate::extensions;
use crate::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use crate::ownership::Principal;
use crate::roles::{self, Client, IssuedLogin, LoginState, MissingPassword, Role, RoleChange, RoleUse, connection_limits::ConnectionLimits};
use crate::schema::{Declaration, Desired, execution::Approved};
#[cfg(feature = "docker")]
use crate::{docker::Existence, docker::SchemaRequest, extensions::ExtensionChange};
use crate::{errors::PostgresError, server::Server};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REFUSALS]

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
    #[error("needs role `{role}`, which exists without this owner's comment")]
    ForeignRole { role: String },
    #[error("needs role `{role}`, which nobody marked and which {}", uses.iter().format(", "))]
    SharedRole { role: String, uses: NEVec<RoleUse> },
    #[error("belongs in part to `{role}`, for whom this administrator cannot act")]
    ForeignOwner { role: String },
    #[error("needs role `{role}`, for which no password is recorded")]
    MissingPassword { role: String },
    #[error("needs a name for login `{login}` that differs from the role it acts for")]
    OwnPrincipal { login: String },
    #[error("needs group `{group}`, which belongs to no declared or recorded database")]
    UnknownGroup { group: String },
    #[error("cannot gain or lose a declared schema once it holds objects")]
    SchemaManagement,
    #[error("declares `{}`, where a schema reads the `.sql` files at the top of its folder alone", path.display())]
    SchemaFile { path: PathBuf },
    #[error("declares `{statement}` in `{}`, where a schema changes no {effect}", path.display())]
    SchemaStatement { path: PathBuf, statement: String, effect: Effect },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Effect {
    Rows,
    Privileges,
    Settings,
}

// --- [DATABASES]

#[derive(Debug, Clone)]
pub struct DatabasePlan<'spec, Schema = Approved> {
    pub creation: Option<Creation<'spec>>,
    pub changes: DatabaseChanges<'spec>,
    pub schema: Option<Schema>,
    pub readers: Vec<&'spec RoleNames>,
}

impl<Schema> Default for DatabasePlan<'_, Schema> {
    fn default() -> Self { Self { creation: None, changes: DatabaseChanges::default(), schema: None, readers: Vec::new() } }
}

impl<Schema> DatabasePlan<'_, Schema> {
    #[must_use]
    pub fn is_empty(&self) -> bool { self.creation.is_none() && self.changes == DatabaseChanges::default() && self.schema.is_none() && self.readers.is_empty() }
}

impl DatabasePlan<'_> {
    pub(super) fn renews_sessions(&self) -> bool {
        let alters_schema = self.schema.as_ref().is_some_and(|schema| !schema.steps.is_empty());
        self.creation.is_none() && (self.changes.settings.is_some() || self.changes.temp_file_limit.is_some() || alters_schema)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Creation<'spec> {
    New { owner: &'spec str },
    Copy { template: String, roles: &'spec RoleNames, declares_schema: bool },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatabaseChanges<'spec> {
    pub owner: Option<&'spec str> = None,
    pub outdated_collation: bool = false,
    pub missing_wal_positions: bool = false,
    pub extensions: Option<ExtensionUpdate<'spec>> = None,
    pub privileges: Option<Grant<'spec>> = None,
    pub settings: Option<Settings<'spec>> = None,
    pub temp_file_limit: Option<TempFileChange<'spec>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionUpdate<'spec> {
    pub extensions: &'spec BTreeMap<String, Option<String>>,
    pub library_paths: BTreeMap<String, String>,
}

impl DatabaseChanges<'_> {
    fn alters_settings_of(&self, role: &str) -> bool { self.privileges.is_some() || self.temp_file_limit.as_ref().is_some_and(|change| change.roles.contains(&role)) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant<'spec> {
    pub roles: &'spec RoleNames,
    pub former_owners: Option<BTreeSet<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TempFileChange<'spec> {
    pub roles: Vec<&'spec str>,
    pub kibibytes: Option<i32>,
}

// --- [LOGINS]

#[derive(Debug, Clone)]
pub struct LoginPlan<'spec> {
    pub(super) login: &'spec IssuedLogin<'spec>,
    pub(super) principal: Principal<'spec>,
    pub(super) connections: i32,
    pub changes: Vec<LoginChange<'spec>>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum LoginChange<'spec> {
    #[display("gets rights on the tables of {}", _0.writer)]
    GrantGroup(&'spec RoleNames),
    Role(RoleChange<'spec>),
    #[display("becomes a member of its role")]
    GrantPrincipal,
    #[display("takes over the settings of its role")]
    CopySettings,
}

// --- [SERVERS]

#[must_use = "A plan changes nothing until it is applied, and `refused` names what it leaves out"]
#[derive(Debug)]
pub struct ServerPlan<'spec, Schema = Approved> {
    pub(super) spec: &'spec ServerSpec<'spec>,
    pub observed: LiveState,
    pub limits: ConnectionLimits<'spec>,
    pub roles: BTreeMap<&'spec str, Vec<RoleChange<'spec>>>,
    pub databases: BTreeMap<&'spec str, DatabasePlan<'spec, Schema>>,
    pub logins: BTreeMap<&'spec str, LoginPlan<'spec>>,
    pub retired_logins: BTreeMap<&'spec str, Vec<&'spec str>>,
    pub refused: BTreeMap<Subject, PostgresError>,
    pub defers: bool,
}

impl<'spec, Schema> ServerPlan<'spec, Schema> {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let settles_logins = self.logins.values().all(|login| login.changes.is_empty()) && self.retired_logins.is_empty();
        self.roles.is_empty() && self.databases.values().all(DatabasePlan::is_empty) && settles_logins && self.refused.is_empty()
    }

    pub fn created(&self) -> impl Iterator<Item = &'spec str> { self.databases.iter().filter(|(_, plan)| plan.creation.is_some()).map(|(database, _)| *database) }

    pub fn client_changes(&self, database: &str) -> impl Iterator<Item = (&'spec str, &[LoginChange<'spec>])> {
        let clients = self.logins.iter().filter(move |(_, plan)| plan.login.database == database && matches!(plan.principal, Principal::Inherited(_)));
        clients.map(|(&user, plan)| (user, plan.changes.as_slice())).filter(|(_, changes)| !changes.is_empty())
    }

    pub fn without(mut self, is_excluded: impl Fn(&str) -> bool) -> Self {
        self.databases.retain(|database, _| !is_excluded(database));
        self.retired_logins.retain(|database, _| !is_excluded(database));
        self.logins.retain(|_, plan| !is_excluded(plan.login.database));
        self.roles.retain(|role, _| {
            let users = self.spec.users(role);
            users.is_empty() || users.into_iter().any(|database| self.databases.contains_key(database))
        });
        self
    }

    fn without_refused(mut self, refused: BTreeMap<Subject, PostgresError>) -> Self {
        self.refused.extend(refused);
        let is_refused = |role: &str| self.refused.contains_key(&Subject::Role(role.to_owned()));
        self.logins.retain(|user, _| !is_refused(user));
        self.roles.retain(|role, _| !is_refused(role));
        let databases = self.refused.keys().filter_map(|subject| match subject {
            Subject::Database(name) => Some(name.clone()),
            Subject::Role(_) => None,
        });
        let databases = databases.collect::<BTreeSet<_>>();
        self.without(|database| databases.contains(database))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATION]

impl<'spec> ServerSpec<'spec> {
    pub fn plan(&'spec self, mut observed: LiveState, concurrency: NonZero<usize>) -> ServerPlan<'spec, Declaration<'spec>> {
        let limits = ConnectionLimits::divide(self, observed.capacity, concurrency);
        let changed = self.known_roles().filter_map(|role| match self.role_changes(role, &limits, &observed) {
            Ok(changes) => (!changes.is_empty()).then_some(Ok((role, changes))),
            Err(refusal) => Some(Err((role, refusal))),
        });
        let (roles, unusable): (Vec<_>, Vec<_>) = changed.partition_result();
        let databases = self.known_databases().filter(|name| self.settles(name)).map(|name| (name, self.database_plan(name, &limits, &observed))).collect::<BTreeMap<_, _>>();
        let (logins, unissued): (BTreeMap<_, _>, Vec<_>) = self.login_plans(&databases, &limits, &observed).partition_result();
        let refused_roles = unusable.into_iter().flat_map(|(role, refusal)| self.refused_role(role, &refusal));
        let refused = by_subject(mem::take(&mut observed.unread).into_iter().chain(self.refused_databases(&limits, &observed)).chain(refused_roles).chain(unissued));
        let refused = refused.into_iter().filter(|(subject, _)| !matches!(subject, Subject::Database(name) if !self.settles(name))).collect();

        let active = self.databases.iter().flat_map(|database| database.roles.runtime()).chain(self.logins.iter().map(|login| login.role)).collect::<BTreeSet<_>>();
        let leaving = self.issued.iter().filter(|login| !active.contains(login.principal) && observed.login(login.user).is_some()).collect::<Vec<_>>();
        let (roles, retired_logins, defers) = match self.retirement {
            Retirement::Due => {
                let retired = leaving.into_iter().filter(|login| self.settles(login.database)).map(|login| (login.database, login.user)).into_group_map();
                (roles.into_iter().collect(), retired.into_iter().collect(), false)
            }
            Retirement::Deferred => {
                let is_admitted = leaving.iter().any(|login| observed.login(login.user) != Some(LoginState::Disabled));
                let defers = is_admitted || roles.iter().flat_map(|(_, changes)| changes).any(RoleChange::retires);
                (roles.into_iter().filter_map(|(role, changes)| Some((role, RoleChange::before_retirement(changes)?))).collect(), BTreeMap::new(), defers)
            }
        };
        let plan = ServerPlan { spec: self, observed, limits, roles, databases, logins, retired_logins, refused: BTreeMap::new(), defers };
        plan.without_refused(refused)
    }

    fn database_plan(&self, name: &str, limits: &ConnectionLimits<'_>, observed: &LiveState) -> DatabasePlan<'spec, Declaration<'spec>> {
        let readers = self.readers(name).filter(|roles| !observed.grants(name, roles)).collect();
        let Some(manager) = self.manager(name) else { return DatabasePlan { readers, ..DatabasePlan::default() } };
        let creation = (!observed.databases.contains_key(name)).then(|| Creation::New { owner: manager.database_owner() });
        let temp_file_limit = limits.temp_files.get(manager.roles.writer.as_str()).copied();
        DatabasePlan { creation, changes: manager.changes(observed, temp_file_limit), schema: manager.declaration(), readers }
    }

    // --- [ROLES]

    fn role_changes(&self, role: &'spec str, limits: &ConnectionLimits<'_>, observed: &LiveState) -> Result<Vec<RoleChange<'spec>>, Refusal> {
        let (current, connections) = (observed.roles.get(role), limits.roles.get(role).copied());
        (current.is_some() || role.len() <= MAX_IDENTIFIER_LENGTH).ok_or_else(|| Refusal::LongName { name: role.to_owned() })?;
        let is_administrator = observed.administrator.as_deref() == Some(role);
        match (current, connections, self.password(role)) {
            (Some(Role::Unmanaged), Some(_), _) if !is_administrator => Err(Refusal::ForeignRole { role: role.to_owned() }),
            (Some(Role::Shared(uses)), Some(_), _) => Err(Refusal::SharedRole { role: role.to_owned(), uses: uses.clone() }),
            (_, Some(_), None) if !is_administrator => Err(Refusal::MissingPassword { role: role.to_owned() }),
            (_, _, password) => roles::changes(current, connections, password).map_err(|MissingPassword| Refusal::MissingPassword { role: role.to_owned() }),
        }
    }

    fn refused_role(&self, role: &str, refusal: &Refusal) -> Vec<(Subject, PostgresError)> {
        let users = self.users(role);
        if users.is_empty() {
            return vec![refused_login(role, refusal)];
        }
        users.into_iter().map(|database| refused_database(database, refusal.clone())).collect()
    }

    // --- [LOGINS]

    fn login_plans(
        &self,
        databases: &BTreeMap<&str, DatabasePlan<'spec, Declaration<'spec>>>,
        limits: &ConnectionLimits<'_>,
        observed: &LiveState,
    ) -> impl Iterator<Item = Result<(&'spec str, LoginPlan<'spec>), (Subject, PostgresError)>> {
        let required = self.required_roles();
        let crowded = self.clients.iter().filter(|client| limits.pooled.get(client.login.user) == Some(&0)).flat_map(Client::logins).map(|login| login.user).collect::<BTreeSet<_>>();
        self.issued_logins().filter_map(move |(login, principal)| {
            let (sharing, is_served) = match principal {
                Principal::Assumed(role) => (role, required.contains(role) && databases.contains_key(login.database)),
                Principal::Inherited(_) => (login.user, true),
            };
            let connections = limits.roles.get(sharing).copied().filter(|_| is_served)?;
            let served = (!crowded.contains(login.user)).ok_or(Refusal::Connections { available: limits.available });
            let changes = served.and_then(|()| self.login_changes(login, principal, connections, databases.get(login.database).map(|plan| &plan.changes), observed));
            let refused = |refusal| match principal {
                Principal::Assumed(_) => refused_database(login.database, refusal),
                Principal::Inherited(_) => refused_login(login.user, &refusal),
            };
            Some(changes.map(|changes| (login.user, LoginPlan { login, principal, connections, changes })).map_err(refused))
        })
    }

    fn login_changes(
        &self,
        &IssuedLogin { user, password, database, .. }: &'spec IssuedLogin<'spec>,
        principal: Principal<'spec>,
        connections: i32,
        changes: Option<&DatabaseChanges<'_>>,
        observed: &LiveState,
    ) -> Result<Vec<LoginChange<'spec>>, Refusal> {
        let current = observed.issued.get(user);
        (user != principal.role()).ok_or_else(|| Refusal::OwnPrincipal { login: user.to_owned() })?;
        (current.is_some() || user.len() <= MAX_IDENTIFIER_LENGTH).ok_or_else(|| Refusal::LongName { name: user.to_owned() })?;
        let managed = current.map(|role| role.managed().ok_or_else(|| Refusal::ForeignRole { role: user.to_owned() })).transpose()?;
        let group = match principal {
            Principal::Assumed(_) => None,
            Principal::Inherited(group) => self.group_change(group, database, observed)?,
        };
        let role = roles::changes(current, Some(connections), Some(password)).map_err(|MissingPassword| Refusal::MissingPassword { role: user.to_owned() })?;
        let gains_principal = managed.is_none_or(|role| role.login == LoginState::MembershipMismatch);
        let takes_settings = managed.is_none_or(|role| role.settings_drifted) || group.is_some() || changes.is_some_and(|changes| changes.alters_settings_of(principal.role()));
        let role = group.into_iter().chain(role.into_iter().map(LoginChange::Role));
        Ok(role.chain(gains_principal.then_some(LoginChange::GrantPrincipal)).chain(takes_settings.then_some(LoginChange::CopySettings)).collect())
    }

    fn group_change(&self, group: &str, database: &str, observed: &LiveState) -> Result<Option<LoginChange<'spec>>, Refusal> {
        let roles = self.roles_of_group(group).ok_or_else(|| Refusal::UnknownGroup { group: group.to_owned() })?;
        match observed.roles.get(group) {
            Some(Role::Unmanaged | Role::Shared(_)) => Err(Refusal::ForeignRole { role: group.to_owned() }),
            Some(Role::Managed(_)) if observed.grants(database, roles) => Ok(None),
            Some(Role::Managed(_)) | None => Ok(Some(LoginChange::GrantGroup(roles))),
        }
    }

    // --- [DATABASES]

    fn refused_databases(&self, limits: &ConnectionLimits<'_>, observed: &LiveState) -> impl Iterator<Item = (Subject, PostgresError)> {
        let repeated = self.databases.iter().filter(|database| database.is_managed()).map(|database| database.name).duplicates().map(|name| (name, Refusal::Repeated));
        let unfit = self.selected().flat_map(|database| database.refusals(self, limits, observed.databases.get(database.name)).into_iter().map(|refusal| (database.name, refusal)));
        repeated.chain(unfit).map(|(name, refusal)| refused_database(name, refusal))
    }
}

fn refused_login(name: &str, reason: &Refusal) -> (Subject, PostgresError) { (Subject::Role(name.to_owned()), PostgresError::refused(format_args!("login `{name}`"), reason)) }

fn refused_database(name: &str, reason: Refusal) -> (Subject, PostgresError) { (Subject::Database(name.to_owned()), DatabaseRefusal { database: name.to_owned(), reason }.into()) }

impl<'spec> DatabaseSpec<'spec> {
    fn database_owner(&self) -> &'spec str { self.roles.database_owner(self.schema.is_some()) }

    fn adopts(&self, current: &Database) -> bool {
        let is_own = current.claim == Claim::Own && self.roles.iter().any(|role| role == current.owner);
        current.adopted_from.is_some() || self.acquisition == Acquisition::Adopt && !is_own
    }

    fn refusals(&self, server: &ServerSpec<'_>, limits: &ConnectionLimits<'_>, current: Option<&Database>) -> Vec<Refusal> {
        let schema = self.schema.filter(|_| self.is_managed());
        let is_created = server.databases.iter().any(|spec| spec.name == self.name && spec.acquisition == Acquisition::Create);
        let keeps_management = |current: &Database| !self.is_managed() || self.adopts(current) || current.schema == SchemaState::Empty || current.schema.is_managed() == schema.is_some();
        let state = match current {
            None => (!is_created || matches!(schema, Some(Desired::Unchanged))).then_some(Refusal::Absent),
            Some(current) => (!keeps_management(current)).then_some(Refusal::SchemaManagement),
        };
        let unserved = (limits.pooled.get(self.roles.writer.as_str()) == Some(&0)).then_some(Refusal::Connections { available: limits.available });
        let long = (self.name.len() > MAX_IDENTIFIER_LENGTH).then(|| Refusal::LongName { name: self.name.to_owned() });
        let misplaced = self.declaration().into_iter().flat_map(Declaration::ordered).filter_map(Result::err).map(|path| Refusal::SchemaFile { path: path.clone() });
        let owners = current.filter(|current| self.adopts(current)).into_iter().flat_map(|current| &current.owners);
        let foreign = owners.filter(|(_, is_represented)| !**is_represented).map(|(role, _)| Refusal::ForeignOwner { role: role.clone() });
        chain!(unserved, long, state, misplaced, foreign).collect()
    }

    fn changes(&self, observed: &LiveState, temp_file_limit: Option<i32>) -> DatabaseChanges<'spec> {
        let Self { name, roles, extensions, settings, undeclared_settings, .. } = *self;
        let owner = self.database_owner();
        let new = Database { owner: owner.to_owned(), settings_drifted: !settings.is_empty(), ..Database::default() };
        let current = observed.databases.get(name).unwrap_or(&new);
        let is_reowned = current.owner != owner;
        let former_owners = self.adopts(current).then(|| current.owners.keys().chain(&current.adopted_from).filter(|former| roles.iter().all(|role| role != **former)).cloned().collect());
        let is_extended = observed.extension_changes.get(name).is_some_and(|changes| !changes.is_empty());
        let is_granted = current.claim == Claim::Own && current.granted_writers.contains(&roles.writer);
        let library_path = |path: &str| self.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone()));
        let desired_limit = match self.setting("temp_file_limit") {
            Some(_) => Some(None),
            None => temp_file_limit.map(Some),
        };
        let groups = roles.groups().into_iter().filter(|group| observed.roles.get(*group).and_then(Role::managed).is_some());
        DatabaseChanges {
            owner: is_reowned.then_some(owner),
            outdated_collation: current.outdated_collation.is_some(),
            missing_wal_positions: current.lacks_wal_positions,
            extensions: is_extended.then(|| ExtensionUpdate { extensions, library_paths: extensions::PATHS.into_iter().filter_map(library_path).collect() }),
            privileges: (is_reowned || is_extended || !is_granted || former_owners.is_some()).then_some(Grant { roles, former_owners }),
            settings: (current.settings_drifted || is_extended && settings.keys().any(|setting| setting.contains('.'))).then_some(Settings { declared: settings, undeclared: undeclared_settings }),
            temp_file_limit: desired_limit
                .filter(|&limit| !current.temp_file_limit.satisfies(limit))
                .map(|kibibytes| TempFileChange { roles: roles.runtime().into_iter().chain(groups).collect(), kibibytes }),
        }
    }
}

impl LiveState {
    fn grants(&self, database: &str, roles: &RoleNames) -> bool { self.databases.get(database).is_some_and(|current| current.granted_writers.contains(&roles.writer)) }

    fn login(&self, user: &str) -> Option<LoginState> { self.issued.get(user).and_then(Role::managed).map(|role| role.login) }
}

// --- [COMPARISON]

impl Server<'_> {
    pub async fn plan<'spec>(&self, spec: &'spec ServerSpec<'spec>, observed: LiveState) -> ServerPlan<'spec> {
        let ServerPlan { observed, limits, roles, databases, logins, retired_logins, refused, defers, .. } = spec.plan(observed, self.concurrency);
        let mut proposed = cfg_select! {
            feature = "docker" => {{
                let requests = databases.iter().filter_map(|(&database, plan)| schema_request(spec.manager(database)?, plan, observed.extension_changes.get(database)));
                Box::pin(self.propose(requests.collect(), observed.capacity.free_bytes)).await
            }}
            _ => {{
                let unevaluated = |database: &str| {
                    PostgresError::refused(format_args!("the schema of database `{database}`"), "is compared on a temporary server, which takes the feature `docker` of zirbana-postgres")
                };
                let declared = databases.iter().filter(|(_, plan)| plan.schema.is_some()).map(|(&database, _)| (database, Err(unevaluated(database))));
                declared.collect::<BTreeMap<&str, Result<Option<Approved>, PostgresError>>>()
            }}
        };
        let compared = databases.into_iter().map(|(database, plan)| (database, plan, proposed.remove(database).transpose()));
        let (databases, unapproved): (Vec<_>, Vec<_>) = compared.partition_map(|(database, DatabasePlan { creation, changes, readers, .. }, compared)| match compared {
            Ok(schema) => {
                let schema = schema.flatten();
                let readers = if schema.is_some() { spec.readers(database).collect() } else { readers };
                Either::Left((database, DatabasePlan { creation, changes, schema, readers }))
            }
            Err(failure) => Either::Right((Subject::Database(database.to_owned()), failure)),
        });
        let plan = ServerPlan { spec, observed, limits, roles, databases: databases.into_iter().collect(), logins, retired_logins, refused, defers };
        plan.without_refused(unapproved.into_iter().collect())
    }
}

#[cfg(feature = "docker")]
fn schema_request<'plan>(manager: &'plan DatabaseSpec<'plan>, plan: &DatabasePlan<'plan, Declaration<'plan>>, extensions: Option<&'plan Vec<ExtensionChange>>) -> Option<SchemaRequest<'plan>> {
    let Some(Desired::Declared { declaration, evaluation }) = manager.schema else { return None };
    let existence = match (&plan.creation, manager.acquisition) {
        (Some(_), _) => Existence::New,
        (None, Acquisition::Adopt) => Existence::Adopted,
        (None, _) => Existence::Managed,
    };
    let (owner, roles) = (manager.roles.owner.as_str(), manager.roles.iter().collect());
    Some(SchemaRequest { database: manager.name, existence, evaluation, owner, roles, declaration, extensions: extensions.map_or_default(Vec::as_slice), settings: plan.changes.settings })
}
