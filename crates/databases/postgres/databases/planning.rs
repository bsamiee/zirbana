use core::{mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::{Either, Itertools, chain};
use secrecy::SecretString;
use serde::Deserialize;

use super::observation::by_subject;
use super::{Acquisition, Claim, Database, DatabaseSpec, LiveState, Retirement, SchemaState, ServerSpec, Settings, Subject, Tenancy, Tenants};
use crate::extensions;
use crate::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use crate::roles::{Client, IssuedLogin, LoginState, Role, RoleChange, RoleUse, connection_limits::ConnectionLimits};
use crate::schema::{Declaration, Desired, execution::Approved};
#[cfg(feature = "docker")]
use crate::{docker::Existence, docker::SchemaRequest, extensions::ExtensionChange};
use crate::{errors::PostgresError, server::Server};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REFUSALS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Refusal {
    #[display("needs a pooled connection for its replicas, where the server leaves {available} for every database")]
    Connections { available: i32 },
    #[display("does not exist on the server")]
    Absent,
    #[display("is created or adopted by more than one declaration, where one alone can own it")]
    Repeated,
    #[display("needs the name `{name}`, which PostgreSQL cuts at {MAX_IDENTIFIER_LENGTH} bytes")]
    LongName { name: String },
    #[display("needs role `{role}`, which exists without this owner's comment{}", uses.iter().format_with("", |usage, write| write(&format_args!(", {usage}"))))]
    ForeignRole { role: String, uses: Vec<RoleUse> },
    #[display("belongs in part to `{role}`, for whom this administrator cannot act")]
    ForeignOwner { role: String },
    #[display("needs role `{role}`, for which no password is recorded")]
    MissingPassword { role: String },
    #[display("needs a name for login `{login}` that differs from the role it acts for")]
    OwnPrincipal { login: String },
    #[display("cannot gain or lose a declared schema once it holds objects")]
    SchemaManagement,
    #[display("declares `{}`, where a schema reads the `.sql` files at the top of its folder alone", path.display())]
    SchemaFile { path: PathBuf },
    #[display("declares `{statement}` in `{}`, where a schema changes no {effect}", path.display())]
    SchemaStatement { path: PathBuf, statement: String, effect: Effect },
}

impl Refusal {
    pub(crate) const fn of(self, subject: Subject) -> PostgresError { PostgresError::Refusal { subject, reason: self } }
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
#[expect(unevaluated_default_field_value, reason = "No default depends on the kind of schema")]
pub struct DatabasePlan<'spec, Schema = Approved> {
    pub changes: Vec<DatabaseChange<'spec>> = Vec::new(),
    pub schema: Option<Schema> = None,
    pub readers: Vec<&'spec RoleNames> = Vec::new(),
}

impl<Schema> DatabasePlan<'_, Schema> {
    pub const fn is_empty(&self) -> bool { self.changes.is_empty() && self.schema.is_none() && self.readers.is_empty() }

    pub fn is_created(&self) -> bool { self.changes.first().is_some_and(DatabaseChange::creates) }

    fn is_adopted(&self) -> bool { self.changes.iter().any(|change| matches!(change, DatabaseChange::Grant { former_owners: Some(_), .. })) }
}

impl DatabasePlan<'_> {
    pub(super) fn renews_sessions(&self) -> bool {
        let alters_schema = self.schema.as_ref().is_some_and(|schema| !schema.steps.is_empty());
        !self.is_created() && (alters_schema || self.changes.iter().any(DatabaseChange::alters_sessions))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseChange<'spec> {
    Create { owner: &'spec str },
    Copy { template: String, roles: &'spec RoleNames, declares_schema: bool },
    Transfer { owner: &'spec str, adopted_from: Option<String> },
    RefreshCollations,
    InstallWalPositions,
    UpdateExtensions { extensions: &'spec BTreeMap<String, Option<String>>, library_paths: BTreeMap<String, String> },
    Grant { roles: &'spec RoleNames, groups: Vec<&'spec str>, former_owners: Option<BTreeSet<String>> },
    Configure(Settings<'spec>),
    LimitTempFiles { roles: Vec<&'spec str>, kibibytes: Option<i32> },
}

impl DatabaseChange<'_> {
    pub(super) const fn creates(&self) -> bool { matches!(self, Self::Create { .. } | Self::Copy { .. }) }

    pub(super) const fn alters_sessions(&self) -> bool { matches!(self, Self::Configure(_) | Self::LimitTempFiles { .. }) }

    fn alters_settings_of(&self, role: &str) -> bool {
        match self {
            Self::Grant { .. } => true,
            Self::LimitTempFiles { roles, .. } => roles.contains(&role),
            Self::Create { .. } | Self::Copy { .. } | Self::Transfer { .. } | Self::RefreshCollations | Self::InstallWalPositions | Self::UpdateExtensions { .. } | Self::Configure(_) => false,
        }
    }
}

// --- [LOGINS]

#[derive(Debug, Clone)]
pub struct LoginPlan<'spec> {
    pub login: IssuedLogin<'spec>,
    pub changes: Vec<RoleChange<'spec>>,
}

impl LoginPlan<'_> {
    pub(super) fn is_removed(&self) -> bool { self.changes.contains(&RoleChange::Remove) }

    pub(super) fn is_own(&self) -> bool { self.login.principal.group().is_none() && !self.is_removed() }
}

// --- [SERVERS]

#[must_use = "A plan changes nothing until it is applied, and `refused` names what it leaves out"]
#[derive(Debug)]
#[expect(unevaluated_default_field_value, reason = "No default depends on the kind of schema")]
pub struct ServerPlan<'spec, Schema = Approved> {
    pub(super) credentials: &'spec BTreeMap<&'spec str, &'spec SecretString>,
    pub(super) tenancy: Tenancy<'spec>,
    pub observed: LiveState,
    pub limits: ConnectionLimits<'spec>,
    pub roles: BTreeMap<&'spec str, Vec<RoleChange<'spec>>>,
    pub databases: BTreeMap<&'spec str, DatabasePlan<'spec, Schema>>,
    pub logins: BTreeMap<&'spec str, LoginPlan<'spec>> = BTreeMap::new(),
    pub refused: BTreeMap<Subject, PostgresError> = BTreeMap::new(),
    pub defers: bool = false,
}

impl<'spec, Schema> ServerPlan<'spec, Schema> {
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty() && self.databases.values().all(DatabasePlan::is_empty) && self.logins.values().all(|login| login.changes.is_empty()) && self.refused.is_empty()
    }

    pub fn created(&self) -> impl Iterator<Item = &'spec str> { self.databases.iter().filter(|(_, plan)| plan.is_created()).map(|(database, _)| *database) }

    pub fn client_changes(&self, database: &str) -> impl Iterator<Item = (&'spec str, &[RoleChange<'spec>])> {
        let clients = self.logins.iter().filter(move |(_, plan)| plan.login.database == database && plan.login.principal.group().is_some());
        clients.map(|(&user, plan)| (user, plan.changes.as_slice())).filter(|(_, changes)| !changes.is_empty())
    }

    pub(super) fn adopter(&self, role: &str) -> Option<&'spec str> {
        let ends_login = self.roles.get(role)?.iter().any(RoleChange::ends_former_login);
        let database = *self.tenancy.roles.get(role)?.iter().exactly_one().ok()?;
        (ends_login && self.databases.get(database)?.is_adopted()).then_some(database)
    }

    pub(super) fn retires(&self, role: &str) -> bool { self.roles.get(role).is_some_and(|changes| changes.contains(&RoleChange::Disable)) }

    pub(super) fn permitted<'plan>(&self, role: &str, changes: &'plan [RoleChange<'spec>], lowers_limits: bool) -> Vec<&'plan RoleChange<'spec>> {
        let current = self.observed.role(role).map(|role| role.connection_limit.unwrap_or(i32::MAX));
        let is_lowering = |change: &&RoleChange<'_>| matches!(change, RoleChange::LimitConnections(connections) if current.is_some_and(|current| current > *connections));
        changes.iter().filter(|change| lowers_limits || !is_lowering(change)).collect()
    }

    pub fn without(mut self, is_excluded: impl Fn(&str) -> bool) -> Self {
        self.databases.retain(|database, _| !is_excluded(database));
        self.logins.retain(|_, plan| !is_excluded(plan.login.database));
        self.roles.retain(|role, _| {
            let users = self.tenancy.users(role);
            users.is_empty() || users.into_iter().any(|database| self.databases.contains_key(database))
        });
        self
    }

    fn without_refused(mut self, refused: impl IntoIterator<Item = (Subject, PostgresError)>) -> Self {
        self.refused.extend(refused);
        let is_refused = |role: &str| self.refused.contains_key(&Subject::Role(role.to_owned()));
        self.logins.retain(|user, _| !is_refused(user));
        self.roles.retain(|role, _| !is_refused(role));
        let databases = self.refused.keys().filter_map(|subject| match subject {
            Subject::Database(name) => Some(name.clone()),
            Subject::Role(_) | Subject::Pooler => None,
        });
        let databases = databases.collect::<BTreeSet<_>>();
        self.without(|database| databases.contains(database))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATION]

impl<'spec> ServerSpec<'spec> {
    pub fn plan(&'spec self, mut observed: LiveState, concurrency: NonZero<usize>) -> ServerPlan<'spec, Declaration<'spec>> {
        let (limits, tenancy) = (ConnectionLimits::divide(self, observed.capacity, concurrency), Tenancy::new(self));
        let settled = tenancy.databases.iter().filter(|(_, tenants)| tenants.is_settled);
        let databases = settled.map(|(&name, tenants)| (name, tenants.plan(name, &limits, &observed))).collect::<BTreeMap<_, _>>();

        let is_supplied = |role: &str| observed.administrator.as_deref() == Some(role) && matches!(observed.roles.get(role), Some(Err(_)));
        let changing = tenancy.roles.keys().filter(|role| !is_supplied(role)).map(|&role| {
            let planned = RoleChange::between(role, observed.roles.get(role), limits.roles.get(role).copied(), self.credentials.get(role).copied());
            planned.map(|changes| (role, changes)).map_err(|refusal| (role, refusal))
        });
        let (roles, unusable): (Vec<_>, Vec<_>) = changing.partition_result();
        let (logins, unissued): (Vec<_>, Vec<_>) = self.login_plans(&tenancy, &databases, &limits, &observed).partition_result();

        let is_deferred = self.retirement == Retirement::Deferred;
        let withheld = |changes: &[RoleChange<'_>], change: &RoleChange<'_>| is_deferred && (matches!(change, RoleChange::LeaveDatabase(_)) || changes.contains(&RoleChange::Disable));
        let is_admitted = |login: &IssuedLogin<'_>| !limits.roles.contains_key(login.sharing()) && observed.role(login.user).is_some_and(|role| role.login != LoginState::Disabled);
        let defers = is_deferred && self.issued.iter().any(is_admitted) || roles.iter().any(|(_, changes)| changes.iter().any(|change| withheld(changes, change)));
        let roles = roles.into_iter().map(|(role, changes)| (role, changes.iter().filter(|change| !withheld(&changes, change)).cloned().collect::<Vec<_>>()));
        let roles = roles.filter(|(_, changes)| !changes.is_empty()).collect();

        let unusable = unusable.into_iter().flat_map(|(role, refusal)| {
            let users = tenancy.users(role).into_iter().map(|database| Subject::Database(database.to_owned()));
            users.pad_using(1, |_| Subject::Role(role.to_owned())).map(move |subject| (subject, refusal.clone())).collect::<Vec<_>>()
        });
        let refused = chain!(self.refused_databases(&tenancy, &limits, &observed), unusable, unissued).map(|(subject, refusal)| (subject.clone(), refusal.of(subject))).collect::<Vec<_>>();
        let refused = mem::take(&mut observed.unread).into_iter().chain(refused);
        let refused = refused.filter(|(subject, _)| !matches!(subject, Subject::Database(name) if !tenancy.settles(name)));
        let refused = by_subject(refused);
        let logins = logins.into_iter().map(|plan| (plan.login.user, plan)).collect();
        ServerPlan { credentials: &self.credentials, tenancy, observed, limits, roles, databases, logins, defers, .. }.without_refused(refused)
    }

    // --- [LOGINS]

    fn login_plans(
        &self,
        tenancy: &Tenancy<'spec>,
        databases: &BTreeMap<&str, DatabasePlan<'spec, Declaration<'spec>>>,
        limits: &ConnectionLimits<'_>,
        observed: &LiveState,
    ) -> impl Iterator<Item = Result<LoginPlan<'spec>, (Subject, Refusal)>> {
        let crowded = self.clients.iter().filter(|client| limits.pooled.get(client.login.user) == Some(&0)).flat_map(Client::logins).map(|login| login.user).collect::<BTreeSet<_>>();
        self.issued_logins().filter_map(move |&login| {
            let IssuedLogin { user, principal, database, .. } = login;
            let Some(connections) = limits.roles.get(login.sharing()).copied() else {
                let is_leaving = observed.role(user).is_some() && self.retirement == Retirement::Due && tenancy.settles(database);
                return is_leaving.then(|| Ok(LoginPlan { login, changes: vec![RoleChange::Remove] }));
            };
            let is_served = principal.group().is_some() || !tenancy.preserved.contains(principal.role()) && databases.contains_key(database);
            let planned = is_served.then(|| {
                (!crowded.contains(user)).ok_or(Refusal::Connections { available: limits.available })?;
                let changes = login_changes(&login, connections, databases.get(database).map_or(&[][..], |plan| plan.changes.as_slice()), observed)?;
                Ok::<_, Refusal>(LoginPlan { login, changes })
            })?;
            let subject = || principal.group().map_or_else(|| Subject::Database(database.to_owned()), |_| Subject::Role(user.to_owned()));
            Some(planned.map_err(|refusal| (subject(), refusal)))
        })
    }

    // --- [DATABASES]

    fn refused_databases(&self, tenancy: &Tenancy<'_>, limits: &ConnectionLimits<'_>, observed: &LiveState) -> impl Iterator<Item = (Subject, Refusal)> {
        let repeated = self.databases.iter().filter(|database| database.is_managed()).map(|database| database.name).duplicates().map(|name| (name, Refusal::Repeated));
        let unfit = self.selected().flat_map(|database| {
            let is_created = tenancy.databases.get(database.name).and_then(|tenants| tenants.manager).is_some_and(|manager| manager.acquisition == Acquisition::Create);
            database.refusals(is_created, limits, observed.databases.get(database.name)).into_iter().map(|refusal| (database.name, refusal))
        });
        repeated.chain(unfit).map(|(name, refusal)| (Subject::Database(name.to_owned()), refusal))
    }
}

fn login_changes<'spec>(login: &IssuedLogin<'spec>, connections: i32, changes: &[DatabaseChange<'_>], observed: &LiveState) -> Result<Vec<RoleChange<'spec>>, Refusal> {
    let IssuedLogin { user, principal, database, .. } = *login;
    let own = login.changes(observed.roles.get(user), connections)?;
    let group = match (principal.group(), observed.roles.get(principal.role())) {
        (Some(_), Some(Err(foreign))) => return Err(foreign.clone()),
        (Some(roles), group) => (group.is_none() || !observed.grants(database, roles)).then_some(RoleChange::GrantGroup(roles)),
        (None, _) => None,
    };
    let current = observed.role(user);
    let gains_principal = current.is_none_or(|role| role.login == LoginState::MembershipMismatch).then_some(RoleChange::GrantPrincipal);
    let takes_settings = current.is_none_or(|role| role.settings_drifted) || group.is_some() || changes.iter().any(|change| change.alters_settings_of(principal.role()));
    Ok(chain!(group, own, gains_principal, takes_settings.then_some(RoleChange::CopySettings)).collect())
}

impl<'spec> Tenants<'spec> {
    fn plan(&self, name: &str, limits: &ConnectionLimits<'_>, observed: &LiveState) -> DatabasePlan<'spec, Declaration<'spec>> {
        DatabasePlan {
            changes: self.manager.map_or_default(|manager| manager.changes(limits, observed)),
            schema: self.manager.and_then(DatabaseSpec::declaration),
            readers: self.readers.iter().copied().filter(|roles| !observed.grants(name, roles)).collect(),
        }
    }
}

impl<'spec> DatabaseSpec<'spec> {
    fn database_owner(&self) -> &'spec str { self.roles.database_owner(self.schema.is_some()) }

    fn adopts(&self, current: &Database) -> bool {
        let is_own = current.claim == Claim::Own && self.roles.iter().any(|role| role == current.owner);
        current.adopted_from.is_some() || self.acquisition == Acquisition::Adopt && !is_own
    }

    fn refusals(&self, is_created: bool, limits: &ConnectionLimits<'_>, current: Option<&Database>) -> Vec<Refusal> {
        let schema = self.schema.filter(|_| self.is_managed());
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

    fn changes(&self, limits: &ConnectionLimits<'_>, observed: &LiveState) -> Vec<DatabaseChange<'spec>> {
        let Self { name, roles, extensions, settings, undeclared_settings, .. } = *self;
        let owner = self.database_owner();
        let new = Database { owner: owner.to_owned(), settings_drifted: !settings.is_empty(), ..Database::default() };
        let live = observed.databases.get(name);
        let current = live.unwrap_or(&new);
        let is_reowned = current.owner != owner;
        let adopted_from = self.adopts(current).then(|| current.adopted_from.as_ref().unwrap_or(&current.owner).clone());
        let former_owners = self.adopts(current).then(|| current.owners.keys().chain(&current.adopted_from).filter(|former| roles.iter().all(|role| role != **former)).cloned().collect());
        let is_extended = observed.extension_changes.get(name).is_some_and(|changes| !changes.is_empty());
        let is_granted = current.claim == Claim::Own && current.granted_writers.contains(&roles.writer);
        let library_path = |path: &str| self.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone()));
        let temp_files = match self.setting("temp_file_limit") {
            Some(_) => Some(None),
            None => limits.temp_files.get(roles.writer.as_str()).copied().map(Some),
        };
        let groups = observed.groups(roles);
        let changes = [
            live.is_none().then_some(DatabaseChange::Create { owner }),
            is_reowned.then_some(DatabaseChange::Transfer { owner, adopted_from }),
            current.outdated_collation.as_ref().map(|_| DatabaseChange::RefreshCollations),
            current.lacks_wal_positions.then_some(DatabaseChange::InstallWalPositions),
            is_extended.then(|| DatabaseChange::UpdateExtensions { extensions, library_paths: extensions::PATHS.into_iter().filter_map(library_path).collect() }),
            (is_reowned || is_extended || !is_granted || former_owners.is_some()).then(|| DatabaseChange::Grant { roles, groups: groups.clone(), former_owners }),
            (current.settings_drifted || is_extended && settings.keys().any(|setting| setting.contains('.')))
                .then_some(DatabaseChange::Configure(Settings { declared: settings, undeclared: undeclared_settings })),
            temp_files
                .filter(|&limit| !current.temp_file_limit.satisfies(limit))
                .map(|kibibytes| DatabaseChange::LimitTempFiles { roles: roles.runtime().into_iter().chain(groups.iter().copied()).collect(), kibibytes }),
        ];
        changes.into_iter().flatten().collect()
    }
}

impl LiveState {
    fn grants(&self, database: &str, roles: &RoleNames) -> bool { self.databases.get(database).is_some_and(|current| current.granted_writers.contains(&roles.writer)) }

    pub(super) fn groups<'names>(&self, roles: &'names RoleNames) -> Vec<&'names str> { roles.groups().into_iter().filter(|group| self.role(group).is_some()).collect() }

    pub fn role(&self, name: &str) -> Option<&Role> { self.roles.get(name)?.as_ref().ok() }
}

// --- [COMPARISON]

impl Server<'_> {
    pub async fn plan<'spec>(&self, spec: &'spec ServerSpec<'spec>, observed: LiveState) -> ServerPlan<'spec> {
        let plan = spec.plan(observed, self.concurrency);
        let mut proposed = cfg_select! {
            feature = "docker" => {{
                let requests = plan.databases.iter().filter_map(|(&database, planned)| {
                    let manager = plan.tenancy.databases.get(database)?.manager?;
                    schema_request(manager, planned, plan.observed.extension_changes.get(database))
                });
                Box::pin(self.propose(requests.collect(), plan.observed.capacity.free_bytes)).await
            }}
            _ => {{
                let unevaluated = |database: &str| {
                    PostgresError::refused(format_args!("the schema of database `{database}`"), "is compared on a temporary server, which takes the feature `docker` of zirbana-postgres")
                };
                let declared = plan.databases.iter().filter(|(_, planned)| planned.schema.is_some()).map(|(&database, _)| (database, Err(unevaluated(database))));
                declared.collect::<BTreeMap<&str, Result<Option<Approved>, PostgresError>>>()
            }}
        };
        let compared = plan.databases.into_iter().map(|(database, planned)| (database, planned, proposed.remove(database).transpose()));
        let (databases, unapproved): (Vec<_>, Vec<_>) = compared.partition_map(|(database, planned, compared)| match compared {
            Ok(schema) => {
                let schema = schema.flatten();
                let readers = schema.as_ref().and_then(|_| plan.tenancy.databases.get(database)).map(|tenants| tenants.readers.clone());
                Either::Left((database, DatabasePlan { changes: planned.changes, schema, readers: readers.unwrap_or(planned.readers) }))
            }
            Err(failure) => Either::Right((Subject::Database(database.to_owned()), failure)),
        });
        ServerPlan { databases: databases.into_iter().collect(), ..plan }.without_refused(unapproved)
    }
}

#[cfg(feature = "docker")]
fn schema_request<'plan>(manager: &'plan DatabaseSpec<'plan>, plan: &DatabasePlan<'plan, Declaration<'plan>>, extensions: Option<&'plan Vec<ExtensionChange>>) -> Option<SchemaRequest<'plan>> {
    let Some(Desired::Declared { declaration, evaluation }) = manager.schema else { return None };
    let existence = match (plan.is_created(), manager.acquisition) {
        (true, _) => Existence::New,
        (false, Acquisition::Adopt) => Existence::Adopted,
        (false, _) => Existence::Managed,
    };
    let settings = plan.changes.iter().find_map(|change| if let DatabaseChange::Configure(settings) = change { Some(*settings) } else { None });
    let (owner, roles) = (manager.roles.owner.as_str(), manager.roles.iter().collect());
    Some(SchemaRequest { database: manager.name, existence, evaluation, owner, roles, declaration, extensions: extensions.map_or_default(Vec::as_slice), settings })
}
