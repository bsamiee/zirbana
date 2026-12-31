use core::{mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::{Either, Itertools, chain};
use serde::Deserialize;

use super::observation::by_subject;
use super::{Acquisition, Claim, Contents, Database, DatabaseSpec, LiveState, Retirement, SchemaState, ServerSpec, Settings, Subject, Tenancy, Tenants};
use crate::extensions::{self, ExtensionChange};
use crate::installation::{MAX_IDENTIFIER_LENGTH, RoleNames};
use crate::roles::{Client, IssuedLogin, LoginState, Role, RoleChange, RoleUse, connection_limits::ConnectionLimits, privileges::Grantees, privileges::PrivilegeScope};
use crate::schema::{Declaration, Desired, execution::Approved};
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
pub struct DatabasePlan<'spec, Schema = Approved<'spec>> {
    pub changes: Vec<DatabaseChange<'spec>> = Vec::new(),
    pub preparation: Vec<String> = Vec::new(),
    pub schema: Option<Schema> = None,
    pub grants: Vec<Grantees<'spec>> = Vec::new(),
}

impl<Schema> DatabasePlan<'_, Schema> {
    pub const fn is_empty(&self) -> bool { self.changes.is_empty() && self.preparation.is_empty() && self.schema.is_none() && self.grants.is_empty() }

    pub fn is_created(&self) -> bool { self.changes.first().is_some_and(DatabaseChange::creates) }
}

impl<'spec> DatabasePlan<'spec, Declaration<'spec>> {
    fn approved(self, name: &str, schema: Option<Approved<'spec>>, tenants: Option<&Tenants<'spec>>, observed: &LiveState) -> DatabasePlan<'spec> {
        let is_owned = tenants.and_then(|tenants| tenants.manager).is_some_and(|manager| manager.owned().is_some());
        let alters_sessions = schema.as_ref().is_some_and(|schema| !schema.steps.is_empty()) || self.changes.iter().any(DatabaseChange::alters_sessions);
        let renewal = (is_owned && !self.is_created() && alters_sessions).then_some(DatabaseChange::RenewSessions);
        let sharing = tenants.into_iter().flat_map(|tenants| tenants.sharing(observed.databases.get(name)));
        let grants = schema.as_ref().map(|_| sharing.map(|(roles, scope)| observed.grantees(roles, scope)).collect());
        DatabasePlan { changes: self.changes.into_iter().chain(renewal).collect(), schema, grants: grants.unwrap_or(self.grants), ..self }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseChange<'spec> {
    Create { owner: &'spec str },
    Copy { template: String, owner: &'spec str, roles: &'spec RoleNames },
    Transfer { owner: &'spec str, adopted_from: Option<String> },
    RefreshCollations,
    InstallWalPositions,
    UpdateExtensions { extensions: &'spec BTreeMap<String, Option<String>>, library_paths: BTreeMap<String, String> },
    Grant { grantees: Grantees<'spec>, former_owners: BTreeSet<String> },
    Configure(Settings<'spec>),
    LimitTempFiles { roles: Vec<&'spec str>, kibibytes: Option<i32> },
    RenewSessions,
}

impl DatabaseChange<'_> {
    pub(super) const fn creates(&self) -> bool { matches!(self, Self::Create { .. } | Self::Copy { .. }) }

    pub(super) const fn alters_sessions(&self) -> bool { matches!(self, Self::Configure(_) | Self::LimitTempFiles { .. } | Self::RenewSessions) }
}

// --- [ROLES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage<'spec> {
    First,
    During(&'spec str),
    Last,
}

#[derive(Debug, Clone)]
pub struct RolePlan<'spec> {
    pub stage: Stage<'spec>,
    pub changes: Vec<RoleChange<'spec>>,
    pub login: Option<IssuedLogin<'spec>> = None,
}

// --- [SERVERS]

#[must_use = "A plan changes nothing until it is applied, and `refused` names what it leaves out"]
#[derive(Debug)]
#[expect(unevaluated_default_field_value, reason = "No default depends on the kind of schema")]
pub struct ServerPlan<'spec, Schema = Approved<'spec>> {
    pub(super) tenancy: Tenancy<'spec>,
    pub observed: LiveState,
    pub limits: ConnectionLimits<'spec>,
    pub roles: BTreeMap<&'spec str, RolePlan<'spec>>,
    pub databases: BTreeMap<&'spec str, DatabasePlan<'spec, Schema>>,
    pub refused: BTreeMap<Subject, PostgresError> = BTreeMap::new(),
    pub defers: bool = false,
}

impl<'spec, Schema> ServerPlan<'spec, Schema> {
    pub fn is_empty(&self) -> bool { self.databases.values().all(DatabasePlan::is_empty) && self.roles.values().all(|role| role.changes.is_empty()) && self.refused.is_empty() }

    pub fn created(&self) -> impl Iterator<Item = &'spec str> { self.databases.iter().filter(|(_, plan)| plan.is_created()).map(|(database, _)| *database) }

    pub fn client_changes(&self, database: &str) -> impl Iterator<Item = (&'spec str, &[RoleChange<'spec>])> {
        let clients = self.roles.iter().filter(move |(_, plan)| plan.login.is_some_and(|login| login.database == database && login.principal.group().is_some()));
        clients.map(|(&user, plan)| (user, plan.changes.as_slice())).filter(|(_, changes)| !changes.is_empty())
    }

    pub fn without(mut self, is_excluded: impl Fn(&str) -> bool) -> Self {
        self.databases.retain(|database, _| !is_excluded(database));
        self.roles.retain(|role, plan| match (plan.login, self.tenancy.users(role)) {
            (Some(login), _) => !is_excluded(login.database),
            (None, users) => users.is_empty() || users.into_iter().any(|database| self.databases.contains_key(database)),
        });
        self
    }

    fn without_refused(mut self, refused: impl IntoIterator<Item = (Subject, PostgresError)>) -> Self {
        self.refused.extend(refused);
        let is_refused = |role: &str| self.refused.contains_key(&Subject::Role(role.to_owned()));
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
        let is_supplied = |role: &str| observed.administrator.as_deref() == Some(role) && matches!(observed.roles.get(role), Some(Err(_)));
        let changing = tenancy.roles.keys().filter(|role| !is_supplied(role)).map(|&role| {
            let planned = RoleChange::between(role, observed.roles.get(role), limits.roles.get(role).copied(), self.credentials.get(role).copied());
            planned.map(|changes| (role, changes)).map_err(|refusal| (role, refusal))
        });
        let (changed, unusable): (Vec<_>, Vec<_>) = changing.partition_result();
        let is_deferred = self.retirement == Retirement::Deferred;
        let is_due = |(role, change): &(&str, RoleChange<'_>)| !is_deferred || limits.roles.contains_key(role) && !matches!(change, RoleChange::LeaveDatabase(_));
        let (due, later): (Vec<_>, Vec<_>) = changed.into_iter().flat_map(|(role, changes)| changes.into_iter().map(move |change| (role, change))).partition(is_due);
        let is_admitted = |login: &IssuedLogin<'_>| !limits.roles.contains_key(login.sharing()) && observed.role(login.user).is_some_and(|role| role.login != LoginState::Disabled);
        let defers = !later.is_empty() || is_deferred && self.issued.iter().any(is_admitted);

        let adopter = |role: &str, changes: &[RoleChange<'_>]| {
            let database = *tenancy.roles.get(role)?.iter().exactly_one().ok()?;
            let is_adopted = tenancy.manager(database)?.adopts(observed.databases.get(database)?);
            (is_adopted && changes.iter().any(RoleChange::ends_former_login)).then_some(database)
        };
        let settled = tenancy.databases.iter().filter(|(_, tenants)| tenants.is_settled);
        let databases = settled.map(|(&name, tenants)| (name, tenants.plan(name, &limits, &observed))).collect::<BTreeMap<_, _>>();
        let (logins, unissued): (Vec<_>, Vec<_>) = self.login_plans(&tenancy, &databases, &limits, &observed).partition_result();
        let roles = due.into_iter().into_group_map().into_iter().map(|(role, changes)| (role, RolePlan { stage: adopter(role, &changes).map_or(Stage::First, Stage::During), changes, .. }));
        let roles = roles.chain(logins).collect();

        let unusable = unusable.into_iter().flat_map(|(role, refusal)| {
            let users = tenancy.users(role).into_iter().map(|database| Subject::Database(database.to_owned()));
            users.pad_using(1, |_| Subject::Role(role.to_owned())).map(move |subject| (subject, refusal.clone())).collect::<Vec<_>>()
        });
        let refused = chain!(self.refused_databases(&tenancy, &limits, &observed), unusable, unissued).map(|(subject, refusal)| (subject.clone(), refusal.of(subject))).collect::<Vec<_>>();
        let refused = mem::take(&mut observed.unread).into_iter().chain(refused);
        let refused = refused.filter(|(subject, _)| !matches!(subject, Subject::Database(name) if !tenancy.settles(name)));
        let refused = by_subject(refused);
        ServerPlan { tenancy, observed, limits, roles, databases, defers, .. }.without_refused(refused)
    }

    // --- [LOGINS]

    fn login_plans(
        &self,
        tenancy: &Tenancy<'spec>,
        databases: &BTreeMap<&str, DatabasePlan<'spec, Declaration<'spec>>>,
        limits: &ConnectionLimits<'_>,
        observed: &LiveState,
    ) -> impl Iterator<Item = Result<(&'spec str, RolePlan<'spec>), (Subject, Refusal)>> {
        let crowded = self.clients.iter().filter(|client| limits.pooled.get(client.login.user) == Some(&0)).flat_map(Client::logins).map(|login| login.user).collect::<BTreeSet<_>>();
        self.issued_logins().filter_map(move |&login| {
            let IssuedLogin { user, principal, database, .. } = login;
            let Some(connections) = limits.roles.get(login.sharing()).copied() else {
                let is_leaving = observed.role(user).is_some() && self.retirement == Retirement::Due && tenancy.settles(database);
                return is_leaving.then(|| Ok((user, RolePlan { stage: Stage::Last, changes: vec![RoleChange::Remove], login: Some(login) })));
            };
            let is_served = principal.group().is_some() || !tenancy.preserved.contains(principal.role()) && databases.contains_key(database);
            let planned = is_served.then(|| {
                (!crowded.contains(user)).ok_or(Refusal::Connections { available: limits.available })?;
                let changes = login_changes(&login, connections, databases.get(database).map_or(&[][..], |plan| plan.changes.as_slice()), observed)?;
                Ok::<_, Refusal>((user, RolePlan { stage: principal.group().map_or(Stage::During(database), |_| Stage::Last), changes, login: Some(login) }))
            })?;
            let subject = || principal.group().map_or_else(|| Subject::Database(database.to_owned()), |_| Subject::Role(user.to_owned()));
            Some(planned.map_err(|refusal| (subject(), refusal)))
        })
    }

    // --- [DATABASES]

    fn refused_databases(&self, tenancy: &Tenancy<'_>, limits: &ConnectionLimits<'_>, observed: &LiveState) -> impl Iterator<Item = (Subject, Refusal)> {
        let repeated = self.databases.iter().filter(|database| database.contents().is_some()).map(|database| database.name).duplicates().map(|name| (name, Refusal::Repeated));
        let selected = self.databases.iter().filter(|database| !matches!(database.acquisition, Acquisition::Retain { .. }));
        let unfit = selected.flat_map(|database| {
            let (DatabaseSpec { name, roles, .. }, current) = (*database, observed.databases.get(database.name));
            let schema = database.contents().and_then(|contents| contents.schema);
            let state = match (current, database.owned()) {
                (None, _) => {
                    let is_created = tenancy.manager(name).is_some_and(|manager| matches!(manager.acquisition, Acquisition::Create(_)));
                    (!is_created || matches!(schema, Some(Desired::Unchanged))).then_some(Refusal::Absent)
                }
                (Some(Database { schema: SchemaState::Empty, .. }), _) | (Some(_), None) => None,
                (Some(current), Some(_)) => (!database.adopts(current) && current.schema.is_managed() != schema.is_some()).then_some(Refusal::SchemaManagement),
            };
            let unserved = (limits.pooled.get(roles.writer.as_str()) == Some(&0)).then_some(Refusal::Connections { available: limits.available });
            let long = (name.len() > MAX_IDENTIFIER_LENGTH).then(|| Refusal::LongName { name: name.to_owned() });
            let visitor = schema.filter(|_| database.owned().is_none()).map(|_| roles.owner.as_str());
            let unsigned = visitor.filter(|owner| !self.credentials.contains_key(owner)).map(|owner| Refusal::MissingPassword { role: owner.to_owned() });
            let misplaced = schema.and_then(Desired::declaration).into_iter().flat_map(Declaration::ordered).filter_map(Result::err).map(|path| Refusal::SchemaFile { path: path.clone() });
            let owners = current.filter(|current| database.adopts(current)).into_iter().flat_map(|current| &current.owners);
            let foreign = owners.filter(|(_, is_represented)| !**is_represented).map(|(role, _)| Refusal::ForeignOwner { role: role.clone() });
            chain!(unserved, long, state, unsigned, misplaced, foreign).map(|refusal| (name, refusal)).collect::<Vec<_>>()
        });
        repeated.chain(unfit).map(|(name, refusal)| (Subject::Database(name.to_owned()), refusal))
    }
}

fn login_changes<'spec>(login: &IssuedLogin<'spec>, connections: i32, changes: &[DatabaseChange<'_>], observed: &LiveState) -> Result<Vec<RoleChange<'spec>>, Refusal> {
    let IssuedLogin { user, principal, database, .. } = *login;
    let own = login.changes(observed.roles.get(user), connections)?;
    let group = match (principal.group(), observed.roles.get(principal.role())) {
        (Some(_), Some(Err(foreign))) => return Err(foreign.clone()),
        (Some(roles), group) => (group.is_none() || !observed.grants(database, roles)).then_some(RoleChange::GrantGroup { database, roles, group: principal.role() }),
        (None, _) => None,
    };
    let current = observed.role(user);
    let gains_principal = current.is_none_or(|role| role.login == LoginState::MembershipMismatch).then_some(RoleChange::GrantPrincipal);
    let is_limited = |change: &DatabaseChange<'_>| matches!(change, DatabaseChange::LimitTempFiles { roles, .. } if roles.contains(&principal.role()));
    let is_altered = changes.iter().any(|change| matches!(change, DatabaseChange::Grant { .. }) || is_limited(change));
    let takes_settings = current.is_none_or(|role| role.settings_drifted) || group.is_some() || is_altered;
    Ok(chain!(group, own, gains_principal, takes_settings.then_some(RoleChange::CopySettings)).collect())
}

impl<'spec> Tenants<'spec> {
    fn plan(&self, name: &str, limits: &ConnectionLimits<'_>, observed: &LiveState) -> DatabasePlan<'spec, Declaration<'spec>> {
        let owned = self.manager.and_then(|manager| Some((manager, manager.owned()?)));
        DatabasePlan {
            changes: owned.map_or_default(|(manager, contents)| manager.changes(contents, limits, observed)),
            preparation: self.manager.filter(|_| owned.is_none()).map_or_default(|_| observed.preparation(name)),
            schema: self.manager.and_then(|manager| manager.contents()?.schema?.declaration()),
            grants: self.readers.iter().filter(|roles| !observed.grants(name, roles)).map(|roles| observed.grantees(roles, PrivilegeScope::Access)).collect(),
        }
    }
}

impl<'spec> DatabaseSpec<'spec> {
    fn adopts(&self, current: &Database) -> bool {
        let is_own = current.claim == Claim::Own && self.roles.iter().any(|role| role == current.owner);
        match self.acquisition {
            Acquisition::Create(_) => current.adopted_from.is_some(),
            Acquisition::Adopt(_) => current.adopted_from.is_some() || !is_own,
            Acquisition::Contents(_) | Acquisition::Read | Acquisition::Retain { .. } => false,
        }
    }

    fn changes(&self, contents: &Contents<'spec>, limits: &ConnectionLimits<'_>, observed: &LiveState) -> Vec<DatabaseChange<'spec>> {
        let (Self { name, roles, .. }, Contents { extensions, settings, schema, .. }) = (*self, *contents);
        let owner = roles.database_owner(schema.is_some());
        let new = Database { owner: owner.to_owned(), settings_drifted: !settings.is_empty(), ..Database::default() };
        let live = observed.databases.get(name);
        let current = live.unwrap_or(&new);
        let is_reowned = current.owner != owner;
        let is_adopted = self.adopts(current);
        let adopted_from = is_adopted.then(|| current.adopted_from.as_ref().unwrap_or(&current.owner).clone());
        let former_owners = current.owners.keys().chain(&current.adopted_from).filter(|former| is_adopted && roles.iter().all(|role| role != **former)).cloned().collect();
        let is_extended = observed.extension_changes.get(name).is_some_and(|changes| !changes.is_empty());
        let is_granted = current.claim == Claim::Own && current.granted_writers.contains(&roles.writer);
        let library_path = |path: &str| contents.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone()));
        let temp_files = match contents.setting("temp_file_limit") {
            Some(_) => Some(None),
            None => limits.temp_files.get(roles.writer.as_str()).copied().map(Some),
        };
        let grantees = observed.grantees(roles, if is_adopted { PrivilegeScope::Adopted } else { PrivilegeScope::Managed });
        let limited = chain!(roles.runtime(), grantees.groups.iter().copied()).collect();
        let changes = [
            live.is_none().then_some(DatabaseChange::Create { owner }),
            is_reowned.then_some(DatabaseChange::Transfer { owner, adopted_from }),
            current.outdated_collation.as_ref().map(|_| DatabaseChange::RefreshCollations),
            current.lacks_wal_positions.then_some(DatabaseChange::InstallWalPositions),
            is_extended.then(|| DatabaseChange::UpdateExtensions { extensions, library_paths: extensions::PATHS.into_iter().filter_map(library_path).collect() }),
            (is_reowned || is_extended || !is_granted || is_adopted).then_some(DatabaseChange::Grant { grantees, former_owners }),
            (current.settings_drifted || is_extended && settings.keys().any(|setting| setting.contains('.'))).then_some(DatabaseChange::Configure(contents.configuration())),
            temp_files.filter(|&limit| !current.temp_file_limit.satisfies(limit)).map(|kibibytes| DatabaseChange::LimitTempFiles { roles: limited, kibibytes }),
        ];
        changes.into_iter().flatten().collect()
    }
}

impl LiveState {
    fn grants(&self, database: &str, roles: &RoleNames) -> bool { self.databases.get(database).is_some_and(|current| current.granted_writers.contains(&roles.writer)) }

    fn grantees<'names>(&self, roles: &'names RoleNames, scope: PrivilegeScope) -> Grantees<'names> {
        Grantees { roles, groups: roles.groups().into_iter().filter(|group| self.role(group).is_some()).collect(), scope }
    }

    fn preparation(&self, database: &str) -> Vec<String> {
        let extensions = self.extension_changes.get(database).into_iter().flatten().map(ExtensionChange::statement);
        extensions.chain(self.databases.get(database).and_then(|current| current.setting_changes.clone())).collect()
    }

    pub fn role(&self, name: &str) -> Option<&Role> { self.roles.get(name)?.as_ref().ok() }
}

// --- [COMPARISON]

impl Server<'_> {
    pub async fn plan<'spec>(&self, spec: &'spec ServerSpec<'spec>) -> Result<ServerPlan<'spec>, PostgresError> { Ok(self.propose(spec, self.observe(spec).await?).await) }

    pub async fn propose<'spec>(&self, spec: &'spec ServerSpec<'spec>, observed: LiveState) -> ServerPlan<'spec> {
        let plan = spec.plan(observed, self.concurrency);
        let mut proposed = cfg_select! {
            feature = "docker" => Box::pin(self.compare_schemas(spec, &plan)).await,
            _ => {{
                let unevaluated = |database: &str| {
                    PostgresError::refused(format_args!("the schema of database `{database}`"), "is compared on a temporary server, which takes the feature `docker` of zirbana-postgres")
                };
                let declared = plan.databases.iter().filter(|(_, planned)| planned.schema.is_some()).map(|(&database, _)| (database, Err(unevaluated(database))));
                declared.collect::<BTreeMap<&str, Result<Option<Approved<'_>>, PostgresError>>>()
            }}
        };
        let (databases, unapproved): (BTreeMap<_, _>, Vec<_>) = plan.databases.into_iter().partition_map(|(database, planned)| match proposed.remove(database).transpose() {
            Ok(schema) => Either::Left((database, planned.approved(database, schema.flatten(), plan.tenancy.databases.get(database), &plan.observed))),
            Err(failure) => Either::Right((Subject::Database(database.to_owned()), failure)),
        });
        ServerPlan { databases, ..plan }.without_refused(unapproved)
    }
}
