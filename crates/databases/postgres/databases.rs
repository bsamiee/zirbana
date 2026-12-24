use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::{execute_formatted, existing_databases};
use crate::database_settings;
use crate::errors::PostgresError;
use crate::extensions::{self, ExtensionRequest};
use crate::ownership::{Mark, set_settings_pending};
use crate::pgbouncer::{self, PoolerLimits};
use crate::roles::connection_limits::{ConnectionLimits, required_roles};
use crate::roles::{self, LoginSpec, Role, RoleNames, RoleState};
use crate::schema::Comparison;
use crate::schema::definition::DeclaredSchema;
use crate::server::{LiveState, Server};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, Copy)]
pub struct DatabaseSpec<'spec> {
    pub name: &'spec str,
    pub roles: &'spec RoleNames,
    pub extensions: &'spec BTreeMap<String, Option<String>>,
    pub settings: &'spec BTreeMap<String, String>,
    pub schema: Option<DeclaredSchema<'spec>>,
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
    pub open_files: Option<u64> = None,
    pub free_bytes: Option<u64> = None,
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Default)]
pub struct Database {
    pub owner: String,
    pub is_marked: bool,
    pub settings_drifted: bool,
    pub schema: SchemaState,
    pub privileges_current: bool,
    pub temp_file_limits: Vec<Option<i32>>,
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
    LimitConnections { role: String, connections: i32 },
    CreateDatabase { database: String, owner: String },
    AlterOwner { database: String, owner: String },
    GrantPrivileges { database: String, roles: RoleNames, declared_schema: bool },
    SetTempFileLimit { database: String, roles: Vec<String>, kibibytes: Option<i32> },
    UpdateExtensions { database: String, extensions: BTreeMap<String, Option<String>>, library_paths: BTreeMap<String, String> },
    Configure { database: String, settings: BTreeMap<String, String> },
    ApplySchema { database: String, roles: RoleNames, schema: Comparison, digest: String, lock_timeout: Duration },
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
            | Self::Configure { database, .. }
            | Self::ApplySchema { database, .. } => ChangeTarget::Database(database),
        }
    }

    fn required_roles(&self) -> Vec<&str> {
        match self {
            Self::CreateDatabase { owner, .. } | Self::AlterOwner { owner, .. } => vec![owner],
            Self::GrantPrivileges { roles, .. } | Self::ApplySchema { roles, .. } => roles.iter().collect(),
            Self::SetTempFileLimit { roles, .. } => roles.iter().map(String::as_str).collect(),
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
    #[error("database {database} declares `{}`, where a schema reads the `.sql` files at the top of its folder alone", path.display())]
    SchemaFile { database: String, path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerPlan {
    pub changes: Vec<DatabaseChange>,
    pub pooler_limits: Option<PoolerLimits>,
}

#[derive(Debug)]
pub enum ApplyError {
    Blocked { role: String },
    Failed(PostgresError),
}

#[derive(Debug, Default)]
pub struct ChangeOutcome<'change> {
    pub completed: Vec<&'change DatabaseChange>,
    pub failure: Option<ApplyError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

impl<'spec> ServerSpec<'spec> {
    pub fn plan(&self, observed: &LiveState, concurrency: NonZero<usize>) -> Result<ServerPlan, NEVec<DatabaseRefusal>> {
        let limits = ConnectionLimits::divide(self, observed, concurrency);
        let unpooled = limits.pooled.iter().filter(|(_, connections)| *connections == 0);
        let connections = unpooled.map(|&(database, _)| DatabaseRefusal::Connections { database: database.to_owned(), available: limits.available });
        let (changes, refusals): (Vec<_>, Vec<_>) = self.databases.iter().map(|spec| spec.changes(observed, limits.temp_files.get(spec.name).copied())).unzip();
        NEVec::try_from_vec(connections.chain(refusals.into_iter().flatten()).collect()).map_or(Ok(()), Err)?;
        let changes = roles::changes(&limits.roles, &observed.roles).into_iter().chain(changes.into_iter().flatten()).collect();
        let is_active = self.open_files.is_none() || observed.pooler.as_ref().is_some_and(|active| active.includes(&limits.pooler));
        Ok(ServerPlan { changes, pooler_limits: (!is_active).then_some(limits.pooler) })
    }

    #[must_use]
    pub fn pooled_connections(&self, observed: &LiveState, concurrency: NonZero<usize>) -> BTreeMap<&'spec str, u64> {
        ConnectionLimits::divide(self, observed, concurrency).pooled.into_iter().collect()
    }
}

impl DatabaseSpec<'_> {
    fn changes(&self, observed: &LiveState, temp_file_limit: Option<i32>) -> (Vec<DatabaseChange>, Vec<DatabaseRefusal>) {
        let Self { name, roles, extensions, settings, schema, .. } = *self;
        let database = || name.to_owned();
        let found = observed.databases.get(name);
        let (files, misplaced): (Vec<_>, Vec<_>) = schema.into_iter().flat_map(DeclaredSchema::ordered).partition_map(|file| match file {
            Ok((path, bytes)) => Either::Left((path.clone(), bytes.clone())),
            Err(path) => Either::Right(DatabaseRefusal::SchemaFile { database: database(), path: path.clone() }),
        });
        let is_kept = found.is_none_or(|held| held.schema == SchemaState::Empty || held.schema.is_managed() == schema.is_some());
        let refusals = misplaced.into_iter().chain((!is_kept).then(|| DatabaseRefusal::SchemaManagement { database: database() })).collect();
        let owner = if schema.is_some() { &roles.owner } else { &roles.writer };
        let reowned = found.is_some_and(|held| held.owner != *owner && (held.schema == SchemaState::Empty || held.owner == roles.reader || held.schema.is_managed() == schema.is_some()));
        let extended = observed.extension_changes.get(name).is_some_and(|changes| !changes.is_empty());
        let configured = found.map_or(!settings.is_empty(), |held| held.settings_drifted) || extended && settings.keys().any(|setting| setting.contains('.'));
        let granted = reowned || extended || found.is_none_or(|held| !held.privileges_current || !held.is_marked);
        let limit = match self.setting("temp_file_limit") {
            Some(_) => Some(None),
            None => temp_file_limit.map(Some),
        };
        let limited = limit.filter(|limit| found.map_or(&[None][..], |held| &held.temp_file_limits) != [*limit]);
        let changes = [
            found.is_none().then(|| DatabaseChange::CreateDatabase { database: database(), owner: owner.clone() }),
            reowned.then(|| DatabaseChange::AlterOwner { database: database(), owner: owner.clone() }),
            extended.then(|| DatabaseChange::UpdateExtensions {
                database: database(),
                extensions: extensions.clone(),
                library_paths: extensions::PATHS
                    .into_iter()
                    .filter_map(|path| self.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone())))
                    .collect(),
            }),
            configured.then(|| DatabaseChange::Configure { database: database(), settings: settings.clone() }),
            granted.then(|| DatabaseChange::GrantPrivileges { database: database(), roles: roles.clone(), declared_schema: schema.is_some() }),
            limited.map(|kibibytes| DatabaseChange::SetTempFileLimit { database: database(), roles: roles.runtime().map(str::to_owned).to_vec(), kibibytes }),
            schema.map(|declared| DatabaseChange::ApplySchema {
                database: database(),
                roles: roles.clone(),
                schema: Comparison::Deferred { files, allowed_hazards: declared.allowed_hazards.clone() },
                digest: declared.digest(),
                lock_timeout: declared.lock_timeout,
            }),
        ];
        (changes.into_iter().flatten().collect(), refusals)
    }
}

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn observe(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<LiveState, NEVec<PostgresError>> {
        let required = required_roles(spec);
        let logins = spec.logins.iter().map(|login| (login.role, login)).collect::<BTreeMap<_, _>>();
        let requests = spec.databases.iter().map(|database| (database.name, database)).collect::<BTreeMap<_, _>>();
        let recorded = spec.recorded.iter().filter(|(name, _)| !logins.contains_key(name.as_str())).map(|(name, roles)| (name.as_str(), roles));
        let known = recorded.chain(spec.databases.iter().map(|database| (database.name, database.roles))).collect::<BTreeMap<_, _>>();
        let names = known.keys().copied().collect::<Vec<_>>();
        let wanted = known.values().flat_map(|roles| roles.iter()).chain(logins.keys().copied()).unique().collect::<Vec<_>>();
        let server = self.endpoints.with_session(self.endpoints.database, async |admin| {
            let (maximum, reserved) = sqlx::query_as::<_, (i32, i32)>(
                "SELECT current_setting('max_connections')::int, current_setting('superuser_reserved_connections')::int + current_setting('reserved_connections')::int",
            )
            .fetch_one(&mut *admin)
            .await?;
            let library_paths =
                sqlx::query_as("SELECT name, setting FROM pg_catalog.pg_settings WHERE name = ANY($1::text[])").bind(extensions::PATHS).fetch_all(&mut *admin).await?.into_iter().collect();
            let live = LiveState {
                administrator: Some(self.endpoints.administrator.to_owned()),
                max_connections: maximum.cast_unsigned(),
                reserved_connections: reserved.cast_unsigned(),
                library_paths,
                ..LiveState::default()
            };
            Ok((live, roles::accounts(&mut *admin, &wanted).await?, existing_databases(admin, &names).await?))
        });
        let (live, mut accounts, existing) = server.await?;
        let pooler = OptionFuture::from(self.endpoints.pooler.map(|port| pgbouncer::observe(port, self.endpoints.password))).await.transpose()?;
        let (pooler, connected) = pooler.map_or_else(|| (None, BTreeSet::new()), |(limits, roles)| (Some(limits), roles));
        accounts.iter_mut().for_each(|account| account.active |= connected.contains(&account.name));
        let extensions = requests.iter().map(|(&name, database)| (name, ExtensionRequest { extensions: database.extensions, settings: database.settings })).collect();
        let present = || known.iter().filter(|(name, _)| existing.contains(**name));
        let databases = stream::iter(present())
            .map(async |(&name, &roles)| self.database(name, roles, requests.get(name).map(|request| request.settings)).await.map(|database| (name.to_owned(), database)))
            .buffer_unordered(self.concurrency.get())
            .collect::<Vec<_>>();
        let (extension_changes, databases) = tokio::join!(self.extension_changes(&extensions), databases);
        let (mut databases, mut failures): (BTreeMap<_, _>, Vec<_>) = databases.into_iter().partition_result();
        let pools = logins.values().filter_map(|login| Some((login.role, login.pooled_clients.keys().copied().find(|database| existing.contains(*database))?)));
        let homes = pools.chain(present().flat_map(|(&name, roles)| roles.iter().map(move |role| (role, name)))).collect::<BTreeMap<_, _>>();
        let roles = stream::iter(&accounts)
            .map(async |account| {
                let role = account.name.as_str();
                let home = homes.get(role).copied();
                let drifted = home.and_then(|database| databases.get(database)).is_some_and(|database| database.settings_drifted);
                let login = (home.unwrap_or(self.endpoints.database), credentials.get(role).copied());
                self.role(account, login, required.contains(role), drifted).await.map(|state| (role.to_owned(), state))
            })
            .buffer_unordered(self.concurrency.get())
            .collect::<Vec<_>>()
            .await;
        let (roles, refused): (BTreeMap<_, _>, Vec<_>) = roles.into_iter().partition_result();
        failures.extend(refused);
        let extension_changes = extension_changes.map_err(|errors| failures.extend(errors)).unwrap_or_default();
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
        for (name, database) in &mut databases {
            let is_pending = known.get(name.as_str()).is_some_and(|held| database.owner == held.owner) && roles.get(&database.owner).is_some_and(|role| role.state.is_marked());
            if database.schema == SchemaState::Unmanaged && is_pending {
                database.schema = SchemaState::Pending;
            }
        }
        require_ownership(spec, &required, &roles, &databases)?;
        Ok(LiveState { pooler, extension_changes, roles, databases, ..live })
    }

    async fn database(&self, name: &str, roles: &RoleNames, settings: Option<&BTreeMap<String, String>>) -> Result<Database, PostgresError> {
        #[derive(FromRow)]
        struct Row {
            owner: String,
            comment: Option<String>,
            temp_file_limits: Vec<Option<i32>>,
            has_objects: bool,
        }
        self.endpoints
            .with_session(name, async |connection| {
                let query = sqlx::query_as::<_, Row>(include_str!("databases.sql")).bind(roles.runtime()).bind(self.reserved_schemas);
                let Row { owner, comment, temp_file_limits, has_objects } = query.fetch_one(&mut *connection).await?;
                let privileges_current = self.pending_privileges(&mut *connection, roles, &[]).await?.is_empty();
                let drifted = match settings {
                    Some(settings) => database_settings::pending(connection, name, settings).await?.is_some(),
                    None => false,
                };
                let mark = Mark::decode(comment.as_deref(), self.owner);
                Ok(Database {
                    owner,
                    is_marked: mark.is_some(),
                    settings_drifted: drifted || mark.as_ref().is_some_and(|mark| mark.settings_pending),
                    schema: mark.and_then(|mark| mark.schema).unwrap_or(if has_objects { SchemaState::Unmanaged } else { SchemaState::Empty }),
                    privileges_current,
                    temp_file_limits,
                })
            })
            .await
    }
}

fn require_ownership(spec: &ServerSpec<'_>, required: &BTreeSet<&str>, roles: &BTreeMap<String, Role>, databases: &BTreeMap<String, Database>) -> Result<(), NEVec<PostgresError>> {
    let foreign = required.iter().filter(|role| roles.get(**role).is_some_and(|held| held.state == RoleState::Foreign)).map(|role| format!("role `{role}`"));
    let unowned = spec.databases.iter().filter(|database| {
        databases.get(database.name).is_some_and(|held| {
            let expected = [&database.roles.writer, &database.roles.owner].contains(&&held.owner);
            let controlled = roles.get(&held.owner).is_some_and(|role| role.state.is_marked() || role.state == RoleState::Unmanaged);
            !(held.is_marked || expected && controlled)
        })
    });
    let failures = foreign.chain(unowned.map(|database| format!("database `{}`", database.name))).map(|subject| PostgresError::refused(subject, "exists without this owner's mark"));
    NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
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
        let retired = changes.iter().filter(|change| matches!(change, DatabaseChange::DisableRole { .. })).map(DatabaseChange::target).collect::<BTreeSet<_>>();
        let failed = outcomes
            .iter()
            .filter_map(|(target, outcome)| match (target, &outcome.failure) {
                (ChangeTarget::Role(role), Some(ApplyError::Failed(_))) if !retired.contains(target) => Some(*role),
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
        let changes = changes.into_iter().filter(|change| !matches!(change, DatabaseChange::ApplySchema { .. })).collect::<Vec<_>>();
        let mut completed = Vec::with_capacity(changes.len());
        let session = |change: &'change DatabaseChange| match (change, change.target()) {
            (DatabaseChange::CreateDatabase { .. } | DatabaseChange::AlterOwner { .. }, _) | (_, ChangeTarget::Role(_)) => self.endpoints.database,
            (_, ChangeTarget::Database(database)) => database,
        };
        for steps in changes.chunk_by(|left, right| session(left) == session(right)) {
            let within = steps.first().map_or(self.endpoints.database, |change| session(change));
            let applied = self.endpoints.with_session(within, async |connection| {
                for change in steps {
                    self.apply_change(connection, change, credential).await?;
                    completed.push(*change);
                }
                Ok(())
            });
            if let Err(error) = applied.await {
                return ChangeOutcome { completed, failure: Some(ApplyError::Failed(error)) };
            }
        }
        ChangeOutcome { completed, failure: None }
    }

    async fn apply_change<'credentials>(
        &self,
        connection: &mut PgConnection,
        change: &DatabaseChange,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
    ) -> Result<(), PostgresError> {
        let password = |role: &str| credential(role).ok_or_else(|| PostgresError::refused(format_args!("role `{role}`"), "has no recorded password"));
        match change {
            DatabaseChange::CreateRole { role } => self.set_login(connection, "CREATE", role, password(role)?).await?,
            DatabaseChange::ResetPassword { role } | DatabaseChange::EnableLogin { role } => self.set_login(connection, "ALTER", role, password(role)?).await?,
            DatabaseChange::DisableRole { role } => self.disable(connection, role).await?,
            DatabaseChange::LimitConnections { role, connections } => self.limit_connections(connection, role, *connections).await?,
            DatabaseChange::CreateDatabase { database, owner } => {
                roles::assume(connection, &[owner]).await?;
                execute_formatted(connection, sqlx::query_scalar("SELECT format('CREATE DATABASE %I OWNER %I', $1::text, $2::text)").bind(database).bind(owner)).await?;
            }
            DatabaseChange::AlterOwner { database, owner } => {
                roles::assume(connection, &[owner]).await?;
                execute_formatted(connection, sqlx::query_scalar("SELECT format('ALTER DATABASE %I OWNER TO %I', $1::text, $2::text)").bind(database).bind(owner)).await?;
            }
            DatabaseChange::GrantPrivileges { database, roles, declared_schema } => self.grant_privileges(connection, database, roles, *declared_schema).await?,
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
        match self.endpoints.pooler {
            Some(port) => {
                set_settings_pending(&mut transaction, database, self.owner, true).await?;
                transaction.commit().await?;
                pgbouncer::reconnect(port, self.endpoints.password, Some(database)).await?;
                Ok(set_settings_pending(connection, database, self.owner, false).await?)
            }
            None => Ok(transaction.commit().await?),
        }
    }
}
