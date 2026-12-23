use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use sqlx::{Connection, FromRow, PgConnection};
use validated::Validated;

use crate::connection::{ADMINISTRATOR, execute_formatted, existing_databases, query_error};
use crate::errors::{OwnedObject, PostgresError};
use crate::extensions::{self, Extension, ExtensionChange, ExtensionRequest};
use crate::ownership::{Mark, RecordedSchema};
use crate::roles::connection_limits::{ConnectionLimits, required_roles};
use crate::roles::{self, Account, LoginProbe, LoginSpec, Role, RoleNames, RoleState, privileges};
use crate::schema::Comparison;
use crate::schema::definition::{DeclaredSchema, MisplacedFile};
use crate::server::{Capacity, LiveState, Server};
use crate::{database_settings, pgbouncer};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, Copy)]
pub struct DatabaseSpec<'spec> {
    pub name: &'spec str,
    pub roles: &'spec RoleNames,
    pub extensions: &'spec BTreeSet<Extension>,
    pub settings: &'spec BTreeMap<String, String>,
    pub schema: Option<DeclaredSchema<'spec>>,
    pub replicas: usize,
}

impl<'spec> DatabaseSpec<'spec> {
    const fn extension_request(&self) -> ExtensionRequest<'spec> { ExtensionRequest { extensions: self.extensions, settings: self.settings } }
}

#[derive(Debug, Clone, Copy)]
pub struct ServerSpec<'spec> {
    pub databases: &'spec [DatabaseSpec<'spec>],
    pub logins: &'spec [LoginSpec<'spec>],
    pub recorded: &'spec BTreeMap<String, RoleNames>,
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Default)]
pub struct Database {
    pub owner: String,
    pub schema: SchemaState,
    pub is_marked: bool,
    pub settings_drifted: bool,
    pub extension_path: Option<String>,
    pub privileges_current: bool,
    pub temp_file_limit: Option<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    LimitConnections { role: String, connections: i32 },
    CreateDatabase { database: String, owner: String },
    AlterOwner { database: String, owner: String },
    GrantPrivileges { database: String, roles: RoleNames, declared_schema: bool },
    SetTempFileLimit { database: String, roles: Vec<String>, kibibytes: i32 },
    UpdateExtensions { database: String, extensions: BTreeSet<Extension> },
    SetExtensionPath { database: String, path: Option<String> },
    Configure { database: String, roles: Vec<String>, settings: BTreeMap<String, String> },
    ApplySchema { database: String, roles: RoleNames, schema: Comparison, digest: String },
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
            Self::CreateRole { role } | Self::ResetPassword { role } | Self::EnableLogin { role } | Self::DisableRole { role } | Self::LimitConnections { role, .. } => ChangeTarget::Role(role),
            Self::CreateDatabase { database, .. }
            | Self::AlterOwner { database, .. }
            | Self::GrantPrivileges { database, .. }
            | Self::SetTempFileLimit { database, .. }
            | Self::UpdateExtensions { database, .. }
            | Self::SetExtensionPath { database, .. }
            | Self::Configure { database, .. }
            | Self::ApplySchema { database, .. } => ChangeTarget::Database(database),
        }
    }

    fn required_roles(&self) -> Vec<&str> {
        match self {
            Self::CreateDatabase { owner, .. } | Self::AlterOwner { owner, .. } => vec![owner],
            Self::GrantPrivileges { roles, .. } | Self::ApplySchema { roles, .. } => roles.iter().collect(),
            Self::SetTempFileLimit { roles, .. } | Self::Configure { roles, .. } => roles.iter().map(String::as_str).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DatabaseRefusal {
    #[error("database {database} needs a pooled connection for its replicas, where the server leaves {available} for every database")]
    Connections { database: String, available: i32 },
    #[error("database {database} cannot gain or lose a declared schema once it holds objects")]
    SchemaManagement { database: String },
    #[error("database {database} declares `{}` {problem}", path.display())]
    SchemaFile { database: String, path: PathBuf, problem: MisplacedFile },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerPlan {
    pub changes: Vec<DatabaseChange>,
    pub pooler_limits: Option<Vec<u8>>,
}

#[derive(Debug)]
pub enum ApplyError<'change> {
    Blocked { role: String },
    Close(PostgresError),
    Failed { change: &'change DatabaseChange, errors: NEVec<PostgresError> },
}

#[derive(Debug, Default)]
pub struct ChangeOutcome<'change> {
    pub completed: Vec<&'change DatabaseChange>,
    pub failure: Option<ApplyError<'change>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

impl ServerSpec<'_> {
    pub fn plan(&self, observed: &LiveState, pooler_limits: Option<&[u8]>, concurrency: core::num::NonZero<usize>) -> Result<ServerPlan, NEVec<DatabaseRefusal>> {
        let limits = ConnectionLimits::divide(self, observed.capacity, observed.free_bytes, observed.databases.len(), concurrency);
        let connections = limits.unpooled.iter().map(|&database| DatabaseRefusal::Connections { database: database.to_owned(), available: limits.available });
        let (changes, refusals): (Vec<_>, Vec<_>) = self.databases.iter().map(|spec| spec.changes(observed, limits.temporary_file_kibibytes)).unzip();
        let refusals = connections.chain(refusals.into_iter().flatten()).collect();
        NEVec::try_from_vec(refusals).map_or(Ok(()), Err)?;
        let changes = roles::changes(&limits.roles, &observed.roles).into_iter().chain(changes.into_iter().flatten()).collect();
        Ok(ServerPlan { changes, pooler_limits: (pooler_limits != Some(limits.pooler.as_slice())).then_some(limits.pooler) })
    }
}

impl DatabaseSpec<'_> {
    fn changes(&self, observed: &LiveState, temp_file_limit: Option<i32>) -> (Vec<DatabaseChange>, Vec<DatabaseRefusal>) {
        let Self { name, roles, extensions, settings, schema, .. } = *self;
        let database = || name.to_owned();
        let runtime = || roles.runtime().map(str::to_owned).to_vec();
        let found = observed.databases.get(name);
        let (files, mut refusals): (Vec<_>, Vec<_>) = schema
            .into_iter()
            .flat_map(DeclaredSchema::ordered)
            .map(|file| file.map(|(path, bytes)| (path.clone(), bytes.clone())).map_err(|(path, problem)| DatabaseRefusal::SchemaFile { database: database(), path: path.clone(), problem }))
            .partition_result();
        let applied = match (schema, found.map(|held| &held.schema)) {
            (declared, None | Some(SchemaState::Empty)) | (declared @ Some(_), Some(SchemaState::Pending | SchemaState::Applied(_))) | (declared @ None, Some(SchemaState::Unmanaged)) => Ok(declared),
            _ => Err(DatabaseRefusal::SchemaManagement { database: database() }),
        };
        let applied = applied.unwrap_or_else(|refusal| {
            refusals.push(refusal);
            None
        });
        let owner = if schema.is_some() { &roles.owner } else { &roles.writer };
        let reowned = found.is_some_and(|held| held.owner != *owner && (held.schema == SchemaState::Empty || held.owner == roles.reader || held.schema.is_managed() == schema.is_some()));
        let configured = found.map_or(!settings.is_empty(), |held| held.settings_drifted);
        let extended = !extensions.is_empty() && (configured || observed.extension_changes.get(name).map_or(found.is_none(), |changes| !changes.is_empty()));
        let path = self.extension_request().path();
        let redirected = extended && found.and_then(|held| held.extension_path.as_ref()) != path.as_ref();
        let granted = reowned || extended || found.is_none_or(|held| !held.privileges_current || !held.is_marked);
        let limited = temp_file_limit
            .filter(|&limit| found.and_then(|held| held.temp_file_limit) != Some(limit))
            .filter(|_| !settings.keys().any(|setting| setting.eq_ignore_ascii_case(database_settings::TEMP_FILE_LIMIT)));
        let changes = [
            found.is_none().then(|| DatabaseChange::CreateDatabase { database: database(), owner: owner.clone() }),
            reowned.then(|| DatabaseChange::AlterOwner { database: database(), owner: owner.clone() }),
            redirected.then(|| DatabaseChange::SetExtensionPath { database: database(), path }),
            extended.then(|| DatabaseChange::UpdateExtensions { database: database(), extensions: extensions.clone() }),
            configured.then(|| DatabaseChange::Configure { database: database(), roles: runtime(), settings: settings.clone() }),
            granted.then(|| DatabaseChange::GrantPrivileges { database: database(), roles: roles.clone(), declared_schema: schema.is_some() }),
            limited.map(|kibibytes| DatabaseChange::SetTempFileLimit { database: database(), roles: runtime(), kibibytes }),
            applied.map(|declared| DatabaseChange::ApplySchema {
                database: database(),
                roles: roles.clone(),
                schema: Comparison::Deferred { files, allowed_hazards: declared.allowed_hazards.clone() },
                digest: declared.digest(),
            }),
        ];
        (changes.into_iter().flatten().collect(), refusals)
    }
}

// --- [OBSERVATION]

struct Inspection<'spec> {
    name: &'spec str,
    login_database: &'spec str,
    roles: Vec<&'spec str>,
    existing: Option<(&'spec RoleNames, Option<&'spec DatabaseSpec<'spec>>)>,
}

impl Server<'_> {
    pub async fn observe(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>, open_files: u64, free_bytes: Option<u64>) -> Result<LiveState, NEVec<PostgresError>> {
        let failed = query_error(ADMINISTRATOR, ADMINISTRATOR);
        let required = required_roles(spec);
        let logins = spec.logins.iter().map(|login| (login.role, login)).collect::<BTreeMap<_, _>>();
        let requests = spec.databases.iter().map(|database| (database.name, database)).collect::<BTreeMap<_, _>>();
        let recorded = spec.recorded.iter().map(|(name, roles)| (name.as_str(), roles));
        let mut known = recorded.chain(spec.databases.iter().map(|database| (database.name, database.roles))).collect::<BTreeMap<_, _>>();
        known.retain(|name, _| !logins.contains_key(name));
        let names = known.keys().copied().collect::<Vec<_>>();
        let wanted_roles = known.values().flat_map(|roles| roles.iter()).chain(logins.keys().copied()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        let (capacity, mut accounts, existing, catalogs) = self
            .endpoints
            .with_session(ADMINISTRATOR, async |admin| {
                let capacity = Capacity::read(&mut *admin, open_files).await.map_err(&failed)?;
                let accounts = roles::accounts(&mut *admin, &wanted_roles).await.map_err(&failed)?;
                let existing = existing_databases(&mut *admin, &names).await.map_err(&failed)?;
                let catalogs = extensions::catalog::ExtensionCatalogs::read(&mut *admin).await.map_err(&failed)?;
                Ok((capacity, accounts, existing, catalogs))
            })
            .await?;
        let missing = spec.databases.iter().filter(|database| !database.extensions.is_empty() && !existing.contains(database.name));
        let proposed = self.changes_for_new_databases(&catalogs, missing.map(|database| (database.name, database.extension_request())).collect()).await;
        let disabled = accounts.iter().any(|account| !account.enabled && account.is_marked(self.owner));
        let pooled = OptionFuture::from(disabled.then(|| pgbouncer::connected_roles(self.endpoints))).await.transpose()?.unwrap_or_default();
        accounts.iter_mut().for_each(|account| account.active |= pooled.contains(&account.name));
        let accounts = accounts.iter().map(|account| (account.name.as_str(), account)).collect::<BTreeMap<_, _>>();
        let database_roles = known.values().flat_map(|roles| roles.iter()).collect::<BTreeSet<_>>();
        let grouped = known.iter().map(|(&name, &roles)| {
            let existing = existing.contains(name).then(|| (roles, requests.get(name).copied()));
            Inspection { name, login_database: if existing.is_some() { name } else { ADMINISTRATOR }, roles: roles.iter().collect(), existing }
        });
        let separate = logins.values().filter(|login| !database_roles.contains(login.role)).map(|login| {
            let database = login.pooled_clients.keys().copied().find(|database| existing.contains(*database)).unwrap_or(ADMINISTRATOR);
            Inspection { name: login.role, login_database: database, roles: vec![login.role], existing: None }
        });
        let inspected = stream::iter(grouped.chain(separate))
            .map(|inspection| {
                let probes = inspection.roles.iter().filter_map(|role| Some((*accounts.get(role)?, required.contains(role)))).collect::<Vec<_>>();
                self.inspect(inspection, probes, credentials, &catalogs)
            })
            .buffer_unordered(self.concurrency.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Validated<Vec<_>, _>>();
        let (inspected, mut extension_changes) = inspected.map2(proposed, |inspected, proposed| (inspected, proposed)).ok()?;
        let mut roles = BTreeMap::new();
        let mut databases = BTreeMap::new();
        for (name, held_roles, found) in inspected {
            roles.extend(held_roles);
            if let Some((database, changes)) = found {
                databases.insert(name.clone(), database);
                (!changes.is_empty()).then(|| extension_changes.insert(name, changes));
            }
        }
        for (name, database) in &mut databases {
            let pending = known.get(name.as_str()).is_some_and(|held| database.owner == held.owner) && roles.get(&database.owner).is_some_and(|role| role.state.is_marked());
            if database.schema == SchemaState::Unmanaged && pending {
                database.schema = SchemaState::Pending;
            }
        }
        require_ownership(spec, &required, &roles, &databases)?;
        Ok(LiveState { free_bytes, capacity, extension_changes, roles, databases })
    }

    async fn inspect(
        &self,
        inspection: Inspection<'_>,
        probes: Vec<(&Account, bool)>,
        credentials: &BTreeMap<String, &SecretString>,
        catalogs: &extensions::catalog::ExtensionCatalogs,
    ) -> Validated<(String, BTreeMap<String, Role>, Option<(Database, Vec<ExtensionChange>)>), PostgresError> {
        let Inspection { name, login_database, existing, .. } = inspection;
        let found = OptionFuture::from(existing.map(|(roles, spec)| self.database(name, roles, spec, catalogs))).await.transpose();
        let libraries_drifted = found.as_ref().is_ok_and(|held| held.as_ref().is_some_and(|(_, _, drifted)| *drifted));
        let roles = stream::iter(probes)
            .then(async |(account, required)| {
                let probe = LoginProbe { database: login_database, password: credentials.get(&account.name).copied(), required, libraries_drifted };
                self.role(account, probe).await.map(|role| (account.name.clone(), role))
            })
            .collect::<Vec<_>>()
            .await;
        roles.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().map2(Validated::from(found), |roles, held| (name.to_owned(), roles, held.map(|(database, changes, _)| (database, changes))))
    }

    async fn database(
        &self,
        name: &str,
        roles: &RoleNames,
        spec: Option<&DatabaseSpec<'_>>,
        catalogs: &extensions::catalog::ExtensionCatalogs,
    ) -> Result<(Database, Vec<ExtensionChange>, bool), PostgresError> {
        #[derive(FromRow)]
        struct Row {
            owner: String,
            comment: Option<String>,
            temp_file_limit: Option<i32>,
            has_objects: bool,
        }
        let failed = query_error(ADMINISTRATOR, name);
        let idle = format!("idle_in_transaction_session_timeout={}", database_settings::IDLE_IN_TRANSACTION_TIMEOUT);
        self.endpoints
            .with_session(name, async |connection| {
                let query = sqlx::query_as::<_, Row>(include_str!("databases.sql")).bind(roles.runtime()).bind(idle).bind(self.reserved_schemas);
                let Row { owner, comment, temp_file_limit, has_objects } = query.fetch_one(&mut *connection).await.map_err(&failed)?;
                let privileges_current = privileges::pending(&mut *connection, name, roles, self.privilege_scope()).await.map_err(&failed)?.is_empty();
                let changes = match spec.filter(|spec| !spec.extensions.is_empty()) {
                    Some(spec) => catalogs.installed_changes(&mut *connection, name, spec.extension_request()).await?,
                    None => Vec::new(),
                };
                let (drifted, extension_path) = match spec {
                    Some(spec) => database_settings::observe(&mut *connection, name, &roles.runtime(), spec.settings).await?,
                    None => (false, None),
                };
                let mark = Mark::decode(comment.as_deref(), self.owner);
                let namespaced = || spec.is_some_and(|spec| spec.settings.keys().any(|setting| setting.contains('.')));
                let settings_drifted = mark.as_ref().is_some_and(|mark| mark.settings_pending) || drifted || !changes.is_empty() && namespaced();
                let is_marked = mark.is_some();
                let schema = match mark.and_then(|mark| mark.schema) {
                    Some(RecordedSchema::Pending) => SchemaState::Pending,
                    Some(RecordedSchema::Applied(digest)) => SchemaState::Applied(digest),
                    None if has_objects => SchemaState::Unmanaged,
                    None => SchemaState::Empty,
                };
                Ok((Database { owner, schema, is_marked, settings_drifted, extension_path, privileges_current, temp_file_limit }, changes, drifted))
            })
            .await
    }
}

fn require_ownership(spec: &ServerSpec<'_>, required: &BTreeSet<&str>, roles: &BTreeMap<String, Role>, databases: &BTreeMap<String, Database>) -> Result<(), NEVec<PostgresError>> {
    let foreign = roles::foreign(required.iter().copied(), roles).into_iter().map(|role| PostgresError::Unowned { kind: OwnedObject::Role, name: role.to_owned() });
    let unowned = spec.databases.iter().filter(|database| {
        databases.get(database.name).is_some_and(|held| {
            let expected = [&database.roles.writer, &database.roles.owner].contains(&&held.owner);
            let controlled = roles.get(&held.owner).is_some_and(|role| role.state.is_marked() || role.state == RoleState::Unmanaged);
            !(held.is_marked || expected && controlled)
        })
    });
    let failures = foreign.chain(unowned.map(|database| PostgresError::Unowned { kind: OwnedObject::Database, name: database.name.to_owned() })).collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}

// --- [EXECUTION]

impl Server<'_> {
    pub async fn apply<'change, 'credentials>(
        &self,
        changes: &'change [DatabaseChange],
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
    ) -> BTreeMap<ChangeTarget<'change>, ChangeOutcome<'change>> {
        let targets = changes.iter().into_group_map_by(|change| change.target());
        let (roles, databases): (Vec<_>, Vec<_>) = targets.into_iter().sorted_by_key(|(target, _)| *target).partition(|(target, _)| matches!(target, ChangeTarget::Role(_)));
        let limit = self.concurrency.get();
        let mut outcomes = stream::iter(roles).map(async |(role, steps)| (role, self.apply_target(steps, credential).await)).buffer_unordered(limit).collect::<BTreeMap<_, _>>().await;
        let failed = outcomes
            .iter()
            .filter_map(|(target, outcome)| match (target, &outcome.failure) {
                (ChangeTarget::Role(role), Some(ApplyError::Failed { change, .. })) if !matches!(change, DatabaseChange::DisableRole { .. }) => Some(*role),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let databases = stream::iter(databases).map(async |(target, steps)| {
            let blocked = steps.iter().flat_map(|change| change.required_roles()).find(|role| failed.contains(role)).map(str::to_owned);
            let outcome = match blocked {
                Some(role) => ChangeOutcome { completed: Vec::new(), failure: Some(ApplyError::Blocked { role }) },
                None => self.apply_target(steps, credential).await,
            };
            (target, outcome)
        });
        outcomes.extend(databases.buffer_unordered(limit).collect::<Vec<_>>().await);
        outcomes
    }

    async fn apply_target<'change, 'credentials>(&self, changes: Vec<&'change DatabaseChange>, credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync)) -> ChangeOutcome<'change> {
        let mut completed = Vec::<&DatabaseChange>::with_capacity(changes.len());
        let mut session = None::<(&str, PgConnection)>;
        for change in changes.into_iter().filter(|change| !matches!(change, DatabaseChange::ApplySchema { .. })) {
            let within = match (change, change.target()) {
                (DatabaseChange::CreateDatabase { .. } | DatabaseChange::AlterOwner { .. }, _) | (_, ChangeTarget::Role(_)) => ADMINISTRATOR,
                (_, ChangeTarget::Database(database)) => database,
            };
            let outcome = async {
                let mut connection = match session.take() {
                    Some((name, connection)) if name == within && !matches!(completed.last().copied(), Some(DatabaseChange::SetExtensionPath { .. })) => connection,
                    held => {
                        close(held).await?;
                        self.endpoints.connect(within).await?
                    }
                };
                let outcome = self.apply_change(&mut connection, within, change, credential).await;
                session = Some((within, connection));
                outcome
            }
            .await;
            match outcome {
                Ok(()) => completed.push(change),
                Err(error) => {
                    let mut errors = NEVec::new(error);
                    errors.extend(close(session).await.err());
                    return ChangeOutcome { completed, failure: Some(ApplyError::Failed { change, errors }) };
                }
            }
        }
        ChangeOutcome { completed, failure: close(session).await.err().map(ApplyError::Close) }
    }

    async fn apply_change<'credentials>(
        &self,
        connection: &mut PgConnection,
        within: &str,
        change: &DatabaseChange,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
    ) -> Result<(), PostgresError> {
        let password = |role: &str| credential(role).ok_or_else(|| PostgresError::MissingPassword { role: role.to_owned() });
        let failed = query_error(ADMINISTRATOR, within);
        match change {
            DatabaseChange::CreateRole { role } => roles::create(connection, role, password(role)?, self.owner).await.map_err(failed),
            DatabaseChange::ResetPassword { role } | DatabaseChange::EnableLogin { role } => roles::enable(connection, role, password(role)?, self.owner).await.map_err(failed),
            DatabaseChange::DisableRole { role } => self.disable(connection, role, within).await,
            DatabaseChange::LimitConnections { role, connections } => self.limit_connections(connection, role, *connections).await.map_err(failed),
            DatabaseChange::CreateDatabase { database, owner } => {
                let statement = sqlx::query_scalar("SELECT format('CREATE DATABASE %I OWNER %I', $1::text, $2::text)").bind(database).bind(owner);
                execute_formatted(connection, statement).await.map_err(failed)
            }
            DatabaseChange::AlterOwner { database, owner } => {
                let statement = sqlx::query_scalar("SELECT format('ALTER DATABASE %I OWNER TO %I', $1::text, $2::text)").bind(database).bind(owner);
                execute_formatted(connection, statement).await.map_err(failed)
            }
            DatabaseChange::GrantPrivileges { database, roles, declared_schema } => self.grant_privileges(connection, database, roles, *declared_schema).await.map_err(failed),
            DatabaseChange::SetTempFileLimit { database, roles, kibibytes } => database_settings::set_temp_file_limit(connection, database, roles, *kibibytes).await.map_err(failed),
            DatabaseChange::UpdateExtensions { database, extensions } => extensions::apply(connection, database, extensions).await,
            DatabaseChange::SetExtensionPath { database, path } => database_settings::set_extension_path(connection, database, self.owner, path.as_deref()).await.map_err(failed),
            DatabaseChange::Configure { database, roles, settings } => {
                if database_settings::apply(connection, database, roles, self.owner, settings).await? {
                    pgbouncer::reconnect(self.endpoints.pooler, self.endpoints.password, Some(database)).await?;
                    crate::ownership::set_settings_pending(connection, database, self.owner, false).await.map_err(failed)?;
                }
                Ok(())
            }
            DatabaseChange::ApplySchema { .. } => Ok(()),
        }
    }
}

async fn close(held: Option<(&str, PgConnection)>) -> Result<(), PostgresError> {
    match held {
        Some((database, connection)) => connection.close().await.map_err(query_error(ADMINISTRATOR, database)),
        None => Ok(()),
    }
}
