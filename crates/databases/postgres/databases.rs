use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::execute_formatted;
use crate::errors::PostgresError;
use crate::maintenance::refresh_collations;
use crate::ownership::{Mark, set_settings_pending};
use crate::pgbouncer::PoolerLimits;
use crate::roles::connection_limits::{ConnectionLimits, required_roles};
use crate::roles::{self, LoginSpec, Role, RoleNames, RoleState};
use crate::schema::Declaration;
use crate::schema::changes::{Catalog, HazardKind};
use crate::server::{LiveState, Server};
use crate::{database_settings, extensions};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, Copy)]
pub struct DatabaseSpec<'spec> {
    pub name: &'spec str,
    pub roles: &'spec RoleNames,
    pub extensions: &'spec BTreeMap<String, Option<String>>,
    pub settings: &'spec BTreeMap<String, String>,
    pub schema: Option<Declaration<'spec>>,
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

// --- [OBSERVATION]

#[derive(Debug, Clone, Default, FromRow)]
pub struct Database {
    pub owner: String,
    #[sqlx(skip)]
    pub is_marked: bool,
    #[sqlx(skip)]
    pub settings_drifted: bool,
    pub outdated_collation: Option<String>,
    #[sqlx(skip)]
    pub schema: SchemaState,
    #[sqlx(skip)]
    pub privileges_current: bool,
    pub temp_file_limits: Vec<Option<i32>>,
    #[sqlx(json)]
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
    RefreshCollation { database: String },
    GrantPrivileges { database: String, roles: RoleNames, declared_schema: bool },
    SetTempFileLimit { database: String, roles: Vec<String>, kibibytes: Option<i32> },
    UpdateExtensions { database: String, extensions: BTreeMap<String, Option<String>>, library_paths: BTreeMap<String, String> },
    Configure { database: String, settings: BTreeMap<String, String> },
    ApplySchema { database: String, roles: RoleNames, files: Vec<(PathBuf, Vec<u8>)>, allowed_hazards: BTreeSet<HazardKind>, digest: String, lock_timeout: Duration, desired: Option<Catalog> },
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
            | Self::RefreshCollation { database }
            | Self::GrantPrivileges { database, .. }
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

impl ServerPlan {
    #[must_use]
    pub fn without(self, spec: &ServerSpec<'_>, is_excluded: impl Fn(&str) -> bool) -> Self {
        let known = spec.databases.iter().map(|database| (database.name, database.roles)).chain(spec.recorded.iter().map(|(name, roles)| (name.as_str(), roles)));
        let excluded = known.filter(|(name, _)| is_excluded(name)).collect::<BTreeMap<_, _>>();
        let roles = excluded.values().flat_map(|roles| roles.iter()).collect::<BTreeSet<_>>();
        let changes = self.changes.into_iter().filter(|change| match change.target() {
            ChangeTarget::Database(database) => !excluded.contains_key(database),
            ChangeTarget::Role(role) => !roles.contains(role),
        });
        Self { changes: changes.collect(), pooler_limits: self.pooler_limits.filter(|_| excluded.is_empty()) }
    }

    #[must_use]
    pub fn created(&self) -> BTreeSet<String> { created(&self.changes) }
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
        let is_active = observed.open_files.is_none() || observed.pooler.as_ref().is_some_and(|active| active.includes(&limits.pooler));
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
        let (files, misplaced): (Vec<_>, Vec<_>) = schema.into_iter().flat_map(Declaration::ordered).partition_map(|file| match file {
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
            found.is_some_and(|held| held.outdated_collation.is_some()).then(|| DatabaseChange::RefreshCollation { database: database() }),
            extended.then(|| DatabaseChange::UpdateExtensions {
                database: database(),
                extensions: extensions.clone(),
                library_paths: extensions::PATHS.into_iter().filter_map(|path| self.setting(path).or_else(|| observed.library_paths.get(path)).map(|value| (path.to_owned(), value.clone()))).collect(),
            }),
            configured.then(|| DatabaseChange::Configure { database: database(), settings: settings.clone() }),
            granted.then(|| DatabaseChange::GrantPrivileges { database: database(), roles: roles.clone(), declared_schema: schema.is_some() }),
            limited.map(|kibibytes| DatabaseChange::SetTempFileLimit { database: database(), roles: roles.runtime().map(str::to_owned).to_vec(), kibibytes }),
            schema.map(|declared| DatabaseChange::ApplySchema {
                database: database(),
                roles: roles.clone(),
                files,
                allowed_hazards: declared.allowed_hazards.clone(),
                digest: declared.digest(),
                lock_timeout: declared.lock_timeout,
                desired: None,
            }),
        ];
        (changes.into_iter().flatten().collect(), refusals)
    }
}

impl Server<'_> {
    pub async fn plan(&self, spec: &ServerSpec<'_>, observed: &LiveState) -> Result<(ServerPlan, BTreeMap<String, PostgresError>), NEVec<DatabaseRefusal>> {
        let ServerPlan { changes, pooler_limits } = spec.plan(observed, self.concurrency)?;
        let prepares = |change: &DatabaseChange| {
            matches!(change, DatabaseChange::GrantPrivileges { .. } | DatabaseChange::AlterOwner { .. } | DatabaseChange::UpdateExtensions { .. } | DatabaseChange::Configure { .. })
        };
        let changing = changes.iter().filter(|change| prepares(change)).filter_map(|change| change.database().map(str::to_owned)).collect::<BTreeSet<_>>();
        let comparing = stream::iter(changes).map(async |change| {
            let database = change.database().unwrap_or_default().to_owned();
            let held = observed.databases.get(&database).filter(|_| !changing.contains(&database));
            Box::pin(self.compared(change, (held.is_some(), held.and_then(|held| held.schema.digest())))).await.map_err(|failure| (database, Box::new(failure)))
        });
        let (compared, failures): (Vec<_>, Vec<_>) = comparing.buffered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        let failures = failures.into_iter().map(|(database, failure)| (database, *failure)).collect::<BTreeMap<_, _>>();
        let planned = ServerPlan { changes: compared.into_iter().flatten().collect(), pooler_limits };
        Ok((planned.without(spec, |database| failures.contains_key(database)), failures))
    }

    pub async fn reconcile(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<BTreeSet<String>, PostgresError> {
        let observed = self.observe(spec, credentials).await.map_err(PostgresError::independent)?;
        let planned = self.plan(spec, &observed).await;
        let (plan, refused) = planned.map_err(|refusals| PostgresError::independent(refusals.into_nonempty_iter().map(PostgresError::from).collect()))?;
        let (created, failed) = self.apply(&plan, &|role| credentials.get(role).copied(), async |_| Vec::<(_, PostgresError)>::new()).await;
        NEVec::try_from_vec(refused.into_values().chain(failed.into_iter().map(|(_, failure)| failure)).collect()).map_or(Ok(created), |failures| Err(PostgresError::independent(failures)))
    }
}

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn observe(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<LiveState, NEVec<PostgresError>> {
        let required = required_roles(spec);
        let logins = spec.logins.iter().map(|login| (login.role, login)).collect::<BTreeMap<_, _>>();
        let settings = spec.databases.iter().map(|database| (database.name, database.settings)).collect::<BTreeMap<_, _>>();
        let recorded = spec.recorded.iter().filter(|(name, _)| !logins.contains_key(name.as_str())).map(|(name, roles)| (name.as_str(), roles));
        let known = recorded.chain(spec.databases.iter().map(|database| (database.name, database.roles))).collect::<BTreeMap<_, _>>();
        let wanted = known.values().flat_map(|roles| roles.iter()).chain(logins.keys().copied()).unique().collect::<Vec<_>>();
        let server = self.endpoints.with_session(self.endpoints.database, async |admin| {
            let (maximum, reserved, Json(library_paths), existing) = sqlx::query_as::<_, (i32, i32, Json<BTreeMap<String, String>>, Vec<String>)>(
                "SELECT current_setting('max_connections')::int, current_setting('superuser_reserved_connections')::int + current_setting('reserved_connections')::int,
                        (SELECT coalesce(jsonb_object_agg(name, setting), '{}') FROM pg_catalog.pg_settings WHERE name = ANY($1::text[])),
                        ARRAY(SELECT datname::text FROM pg_catalog.pg_database WHERE datname::text = ANY($2))",
            )
            .bind(extensions::PATHS)
            .bind(known.keys().copied().collect::<Vec<_>>())
            .fetch_one(&mut *admin)
            .await?;
            let live = LiveState {
                administrator: Some(self.endpoints.administrator.to_owned()),
                max_connections: maximum.cast_unsigned(),
                reserved_connections: reserved.cast_unsigned(),
                library_paths,
                ..self.measured().await?
            };
            Ok((live, roles::accounts(admin, &wanted).await?, existing.into_iter().collect::<BTreeSet<_>>()))
        });
        let (live, mut accounts, existing) = server.await?;
        let (pooler, connected) = self.endpoints.observe_pooler().await?.unzip();
        accounts.iter_mut().for_each(|account| account.active |= connected.as_ref().is_some_and(|roles| roles.contains(&account.name)));
        let present = || known.iter().filter(|(name, _)| existing.contains(**name));
        let databases = stream::iter(present())
            .map(async |(&name, &roles)| self.database(name, roles, settings.get(name).copied()).await.map(|database| (name.to_owned(), database)))
            .buffer_unordered(self.concurrency.get())
            .collect::<Vec<_>>();
        let (databases, mut failures): (Vec<_>, Vec<_>) = databases.await.into_iter().partition_result();
        let (mut databases, refusals): (BTreeMap<_, _>, Vec<_>) = databases.into_iter().map(|(name, (database, refusal))| ((name, database), refusal)).unzip();
        failures.extend(refusals.into_iter().flatten());
        let extension_changes = self.extension_changes(spec.databases, &databases).await.map_err(|errors| failures.extend(errors)).unwrap_or_default();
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

    async fn database(&self, name: &str, roles: &RoleNames, settings: Option<&BTreeMap<String, String>>) -> Result<(Database, Option<PostgresError>), PostgresError> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            held: Database,
            comment: Option<String>,
            has_objects: bool,
        }
        self.endpoints
            .with_session(name, async |connection| {
                let query = sqlx::query_as::<_, Row>(include_str!("databases.sql")).bind(roles.runtime()).bind(self.reserved_schemas);
                let Row { held, comment, has_objects } = query.fetch_one(&mut *connection).await?;
                let privileges_current = self.pending_privileges(&mut *connection, roles, &[]).await?.is_empty();
                let drifted = OptionFuture::from(settings.map(|settings| database_settings::pending(connection, name, settings))).await.transpose();
                let (drifted, refusal) = drifted.map_or_else(|failure| (false, Some(failure.within(self.endpoints.administrator, name))), |changes| (changes.flatten().is_some(), None));
                let mark = Mark::decode(comment.as_deref(), self.owner);
                let database = Database {
                    is_marked: mark.is_some(),
                    settings_drifted: drifted || mark.as_ref().is_some_and(|mark| mark.settings_pending),
                    schema: mark.and_then(|mark| mark.schema).unwrap_or(if has_objects { SchemaState::Unmanaged } else { SchemaState::Empty }),
                    privileges_current,
                    ..held
                };
                Ok((database, refusal))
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
    pub async fn apply<'credentials, E: From<PostgresError>>(
        &self,
        plan: &ServerPlan,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
        before_schemas: impl AsyncFnOnce(&(dyn Fn(ChangeTarget<'_>) -> bool + Sync)) -> Vec<(Option<String>, E)>,
    ) -> (BTreeSet<String>, Vec<(Option<String>, E)>) {
        let targets = plan.changes.iter().into_group_map_by(|change| change.target());
        let (roles, databases): (Vec<_>, Vec<_>) = targets.into_iter().sorted_by_key(|(target, _)| *target).partition(|(target, _)| matches!(target, ChangeTarget::Role(_)));
        let settling = async |(target, steps)| {
            let (created, outcome) = self.apply_target(steps, credential).await;
            (created, outcome.map_err(|failure| (target, failure)))
        };
        let limit = self.concurrency.get();
        let roles = stream::iter(roles).map(settling).buffered(limit).filter_map(async |(_, outcome)| outcome.err()).collect::<Vec<_>>().await;
        let retired = plan.changes.iter().filter(|change| matches!(change, DatabaseChange::DisableRole { .. })).map(DatabaseChange::target).collect::<BTreeSet<_>>();
        let failed = roles.iter().map(|(target, _)| *target).filter(|target| !retired.contains(target)).collect::<BTreeSet<_>>();
        let (ready, withheld): (Vec<_>, Vec<_>) =
            databases.into_iter().partition(|(_, steps)| !steps.iter().flat_map(|change| change.required_roles()).any(|role| failed.contains(&ChangeTarget::Role(role))));
        let (created, outcomes): (Vec<_>, Vec<_>) = stream::iter(ready).map(settling).buffered(limit).collect::<Vec<_>>().await.into_iter().unzip();
        let failures = roles.into_iter().chain(outcomes.into_iter().filter_map(Result::err)).collect::<Vec<_>>();
        let stopped = failures.iter().map(|(target, _)| *target).chain(withheld.iter().map(|(target, _)| *target)).collect::<BTreeSet<_>>();
        let is_ready = |target: ChangeTarget<'_>| !stopped.contains(&target);
        let mut raised = before_schemas(&is_ready).await;
        let accepted = plan.changes.iter().filter(|change| is_ready(change.target()));
        let schemas = stream::iter(accepted).map(async |change| Some((change.database(), self.apply_schema(change, credential).await.err()?))).buffered(limit).collect::<Vec<_>>().await;
        let pooled = OptionFuture::from(plan.pooler_limits.as_ref().map(|limits| self.limit_pooler(limits))).await.and_then(Result::err);
        let requiring = |role: &str| plan.changes.iter().filter(|change| change.required_roles().contains(&role)).filter_map(DatabaseChange::database).unique().exactly_one().ok();
        let failures = failures.into_iter().map(|(target, failure)| match target {
            ChangeTarget::Database(database) => (Some(database), failure),
            ChangeTarget::Role(role) => (requiring(role), failure),
        });
        let failures = failures.chain(schemas.into_iter().flatten()).chain(pooled.map(|failure| (None, failure)));
        raised.extend(failures.map(|(database, failure)| (database.map(str::to_owned), E::from(failure))));
        (created.into_iter().flatten().collect(), raised)
    }

    async fn apply_target<'credentials>(
        &self,
        changes: Vec<&DatabaseChange>,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
    ) -> (BTreeSet<String>, Result<(), PostgresError>) {
        fn session<'change>(maintenance: &'change str, change: &'change DatabaseChange) -> &'change str {
            match (change, change.target()) {
                (DatabaseChange::CreateDatabase { .. } | DatabaseChange::AlterOwner { .. }, _) | (_, ChangeTarget::Role(_)) => maintenance,
                (_, ChangeTarget::Database(database)) => database,
            }
        }
        let maintenance = self.endpoints.database;
        let changes = changes.into_iter().filter(|change| !matches!(change, DatabaseChange::ApplySchema { .. })).collect::<Vec<_>>();
        let mut completed = Vec::with_capacity(changes.len());
        let applied = async {
            for steps in changes.chunk_by(|left, right| session(maintenance, left) == session(maintenance, right)) {
                let within = steps.first().map_or(maintenance, |change| session(maintenance, change));
                let applying = self.endpoints.with_session(within, async |connection| {
                    for change in steps {
                        self.apply_change(connection, change, credential).await?;
                        completed.push(*change);
                    }
                    Ok(())
                });
                applying.await?;
            }
            Ok(())
        };
        let outcome = applied.await;
        (created(completed), outcome)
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
            DatabaseChange::RefreshCollation { .. } => refresh_collations(connection).await?,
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
        set_settings_pending(&mut transaction, database, self.owner, self.endpoints.pooler.is_some()).await?;
        transaction.commit().await?;
        let is_drained = self.endpoints.reconnect_pooler(Some(database), self.drain).await?;
        Ok(OptionFuture::from(is_drained.then(|| set_settings_pending(connection, database, self.owner, false))).await.unwrap_or(Ok(()))?)
    }
}

impl Server<'_> {
    #[cfg_attr(not(feature = "docker"), expect(clippy::unused_async, reason = "Only a container is measured"))]
    async fn measured(&self) -> Result<LiveState, PostgresError> {
        #[cfg(feature = "docker")]
        if let Some(container) = self.endpoints.container {
            let (open_files, free_bytes) = tokio::join!(OptionFuture::from(self.endpoints.pooler.map(|_| container.open_files())), container.free_bytes());
            return Ok(LiveState { open_files: open_files.transpose()?, free_bytes: free_bytes?, ..LiveState::default() });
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

fn created<'change>(changes: impl IntoIterator<Item = &'change DatabaseChange>) -> BTreeSet<String> {
    let created = changes.into_iter().filter_map(|change| match change {
        DatabaseChange::CreateDatabase { database, .. } => Some(database.clone()),
        _ => None,
    });
    created.collect()
}
