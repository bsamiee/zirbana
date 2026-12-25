use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{Connection, FromRow, PgConnection};

use crate::connection::{execute, identifier};
use crate::errors::PostgresError;
use crate::maintenance::refresh_collations;
use crate::ownership::{Mark, set_settings_pending, unowned};
use crate::pgbouncer::PoolerLimits;
use crate::roles::connection_limits::{ConnectionLimits, required_roles};
use crate::roles::privileges::Reach;
use crate::roles::{self, LoginSpec, Role, RoleNames, RoleState};
use crate::schema::changes::HazardKind;
use crate::schema::{Comparison, Declaration, Desired};
use crate::server::{LiveState, Server};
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

// --- [OBSERVATION]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Claim {
    #[default]
    Nobody,
    Own,
    Another,
}

#[derive(Debug, Clone, Default, FromRow)]
pub struct Database {
    pub owner: String,
    #[sqlx(skip)]
    pub claim: Claim,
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
            Self::CreateRole { role } | Self::ResetPassword { role } | Self::EnableLogin { role } | Self::DisableRole { role } | Self::LimitConnections { role, .. } => ChangeTarget::Role(role),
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
        let (Self::Absent { database } | Self::Connections { database, .. } | Self::SchemaManagement { database } | Self::SchemaFile { database, .. } | Self::SchemaChanged { database, .. }) = self;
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
        let unpooled = limits.pooled.iter().filter(|(_, connections)| *connections == 0);
        let connections = unpooled.map(|&(database, _)| DatabaseRefusal::Connections { database: database.to_owned(), available: limits.available });
        let (changes, refusals): (Vec<_>, Vec<_>) = self.databases.iter().map(|spec| spec.changes(observed, limits.temp_files.get(spec.name).copied())).unzip();
        let refusals = connections.chain(refusals.into_iter().flatten()).collect::<Vec<_>>();
        let changes = roles::changes(&limits.roles, &observed.roles).into_iter().chain(changes.into_iter().flatten()).collect();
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
    fn changes(&self, observed: &LiveState, temp_file_limit: Option<i32>) -> (Vec<DatabaseChange>, Vec<DatabaseRefusal>) {
        let Self { name, acquisition, roles, extensions, settings, schema, .. } = *self;
        let database = || name.to_owned();
        let found = observed.databases.get(name);
        let declared = match (acquisition, schema, found) {
            (Acquisition::Adopt | Acquisition::Read, _, None) | (Acquisition::Create, Some(Desired::Applied(_)), None) => return (Vec::new(), vec![DatabaseRefusal::Absent { database: database() }]),
            (Acquisition::Read, _, Some(held)) =>
                return ((!held.privileges_current).then(|| DatabaseChange::GrantAccess { database: database(), roles: roles.clone() }).into_iter().collect(), Vec::new()),
            (_, Some(Desired::Applied(expected)), Some(held)) if held.schema.digest() != Some(expected) => {
                return (Vec::new(), vec![DatabaseRefusal::SchemaChanged { database: database(), expected: expected.to_owned(), found: held.schema.digest().map(str::to_owned) }]);
            }
            (Acquisition::Create | Acquisition::Adopt, Some(Desired::Declared(declared)), _) => Some(declared),
            (Acquisition::Create | Acquisition::Adopt, Some(Desired::Applied(_)) | None, _) => None,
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
            configured.then(|| DatabaseChange::Configure { database: database(), settings: settings.clone() }),
            granted.then(|| DatabaseChange::GrantPrivileges { database: database(), roles: roles.clone(), declared_schema: schema.is_some(), adopts }),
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
            drop(result.err().and_then(|failure| failed.lock().unwrap_or_else(PoisonError::into_inner).insert(database.to_owned(), failure)));
        };
        let left = self.apply(&plan, &BTreeSet::new(), &|role| credentials.get(role).copied(), async |_, _| Ok(()), settled).await;
        let failed = failed.into_inner().unwrap_or_else(PoisonError::into_inner);
        let created = plan.created().into_iter().filter(|database| !failed.contains_key(database)).collect();
        NEVec::try_from_vec(failed.into_values().chain(left).collect()).map_or(Ok(created), |failures| Err(PostgresError::independent(failures)))
    }
}

// --- [OBSERVATION]

impl Server<'_> {
    pub async fn observe(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<(LiveState, BTreeMap<String, PostgresError>), PostgresError> {
        let required = required_roles(spec);
        let logins = spec.logins.iter().map(|login| (login.role, login)).collect::<BTreeMap<_, _>>();
        let acquired = |by: Acquisition| spec.databases.iter().filter(move |database| database.acquisition == by);
        let reads = acquired(Acquisition::Read).map(|database| database.name).collect::<BTreeSet<_>>();
        let taken = acquired(Acquisition::Adopt).flat_map(|database| database.roles.iter()).filter(|role| *role != self.endpoints.administrator).collect::<BTreeSet<_>>();
        let settings = spec.databases.iter().filter(|database| !reads.contains(database.name)).map(|database| (database.name, database.settings)).collect::<BTreeMap<_, _>>();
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
            .map(async |(&name, &roles)| (name.to_owned(), self.database(name, (roles, reads.contains(name)), settings.get(name).copied()).await))
            .buffer_unordered(self.concurrency.get())
            .collect::<Vec<_>>();
        let (mut databases, mut failures) = databases.await.into_iter().fold((BTreeMap::new(), Vec::new()), |(mut held, mut failures), (name, read)| {
            match read {
                Ok((database, refusal)) => {
                    failures.extend(refusal.map(|failure| (name.clone(), failure)));
                    held.insert(name, database);
                }
                Err(failure) => failures.push((name, failure)),
            }
            (held, failures)
        });
        let readable = spec
            .databases
            .iter()
            .filter(|database| !reads.contains(database.name))
            .filter(|database| !existing.contains(database.name) || databases.contains_key(database.name))
            .copied()
            .collect::<Vec<_>>();
        let (extension_changes, refused) = self.extension_changes(&readable, &databases).await?;
        failures.extend(refused);
        let pools = logins.values().filter_map(|login| Some((login.role, login.pooled_clients.keys().copied().find(|database| existing.contains(*database))?)));
        let homes = pools.chain(present().flat_map(|(&name, roles)| roles.iter().map(move |role| (role, name)))).collect::<BTreeMap<_, _>>();
        let roles = stream::iter(&accounts)
            .map(async |account| {
                let role = account.name.as_str();
                let home = homes.get(role).copied();
                let drifted = home.and_then(|database| databases.get(database)).is_some_and(|database| database.settings_drifted);
                let login = (home.unwrap_or(self.endpoints.database), credentials.get(role).copied());
                let read = self.role(account, login, required.contains(role), drifted).await;
                (role.to_owned(), read.map(|held| if held.state == RoleState::Foreign && taken.contains(role) { Role { state: RoleState::PasswordMismatch, ..held } } else { held }))
            })
            .buffer_unordered(self.concurrency.get())
            .collect::<Vec<_>>()
            .await;
        let users = |role: &str| {
            let named = known.iter().filter(|(_, names)| names.iter().any(|held| held == role)).map(|(name, _)| *name);
            named.chain(logins.get(role).into_iter().flat_map(|login| login.pooled_clients.keys().copied())).map(str::to_owned).collect::<BTreeSet<_>>()
        };
        let (roles, unusable): (BTreeMap<_, _>, Vec<_>) = roles
            .into_iter()
            .map(|(role, read)| {
                let failure = match &read {
                    Ok(held) => (held.state == RoleState::Foreign && required.contains(role.as_str())).then(|| unowned("role", &role)),
                    Err(_) => None,
                };
                let (held, unread) = read.map_or_else(|unread| (Role { state: RoleState::Foreign, connection_limit: None }, Some(unread)), |held| (held, None));
                ((role.clone(), held), unread.or(failure).map(|failure| (role, failure)))
            })
            .unzip();
        for (role, failure) in unusable.into_iter().flatten() {
            let mut users = users(&role).into_iter();
            let first = users.next();
            failures.extend(users.map(|database| (database, unowned("role", &role))));
            match first {
                Some(database) => failures.push((database, failure)),
                None => return Err(failure),
            }
        }
        for (name, database) in &mut databases {
            let is_pending = known.get(name.as_str()).is_some_and(|held| database.owner == held.owner) && roles.get(&database.owner).is_some_and(|role| role.state.is_marked());
            if database.schema == SchemaState::Unmanaged && is_pending && database.claim != Claim::Another {
                database.schema = SchemaState::Pending;
            }
        }
        failures.extend(spec.unowned(&roles, &databases));
        Ok((LiveState { pooler, extension_changes, roles, databases, ..live }, by_database(failures)))
    }

    async fn database(&self, name: &str, (roles, reads): (&RoleNames, bool), settings: Option<&BTreeMap<String, String>>) -> Result<(Database, Option<PostgresError>), PostgresError> {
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
                let privileges_current = self.pending_privileges(&mut *connection, roles, if reads { Reach::Access } else { Reach::Managed(&[]) }).await?.is_empty();
                let drifted = OptionFuture::from(settings.map(|settings| database_settings::pending(connection, name, settings))).await.transpose();
                let (drifted, refusal) = drifted.map_or_else(|failure| (false, Some(failure.within(self.endpoints.administrator, name))), |changes| (changes.flatten().is_some(), None));
                let (claim, mark) = Mark::decode(comment.as_deref(), self.owner);
                let database = Database {
                    claim,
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

impl ServerSpec<'_> {
    fn unowned(&self, roles: &BTreeMap<String, Role>, databases: &BTreeMap<String, Database>) -> impl Iterator<Item = (String, PostgresError)> {
        let refused = self.databases.iter().filter(|database| {
            databases.get(database.name).is_some_and(|held| {
                let expected = [&database.roles.writer, &database.roles.owner].contains(&&held.owner);
                let controlled = roles.get(&held.owner).is_some_and(|role| role.state.is_marked() || role.state == RoleState::Unmanaged);
                match database.acquisition {
                    Acquisition::Create => !(held.claim == Claim::Own || expected && controlled),
                    Acquisition::Adopt => held.claim == Claim::Another,
                    Acquisition::Read => false,
                }
            })
        });
        refused.map(|database| (database.name.to_owned(), unowned("database", database.name)))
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
        let dropping = self.endpoints.with_session(self.endpoints.database, async |connection| {
            let accounts = roles::accounts(&mut *connection, &roles.iter().collect::<Vec<_>>()).await?;
            let (own, foreign): (Vec<_>, Vec<_>) = accounts.iter().partition(|account| account.is_marked(self.owner));
            let held = sqlx::query_as::<_, (String, Option<String>)>("SELECT pg_get_userbyid(datdba)::text, shobj_description(oid, 'pg_database') FROM pg_catalog.pg_database WHERE datname = $1");
            let refused = held.bind(database).fetch_optional(&mut *connection).await?.filter(|(owner, comment)| match Mark::decode(comment.as_deref(), self.owner).0 {
                Claim::Own => false,
                Claim::Nobody => own.iter().all(|account| account.name != *owner),
                Claim::Another => true,
            });
            let refusals = foreign.into_iter().map(|account| unowned("role", &account.name)).chain(refused.map(|_| unowned("database", database)));
            NEVec::try_from_vec(refusals.collect()).map_or(Ok(()), |refusals| Err(PostgresError::independent(refusals)))?;
            execute(connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?;
            let dropped = own.iter().map(|account| format!("DROP ROLE IF EXISTS {}", identifier(&account.name))).join("; ");
            Ok(execute(connection, dropped).await?)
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
        let roles = stream::iter(roles).map(async |(role, steps)| Some((role, self.apply_target(&steps, credential).await.err()?))).buffered(limit).collect::<Vec<_>>().await;
        let retired = plan.changes.iter().filter_map(|change| if let DatabaseChange::DisableRole { role } = change { Some(role.as_str()) } else { None }).collect::<BTreeSet<_>>();
        let (unretired, failed): (Vec<_>, BTreeMap<_, _>) =
            roles.into_iter().flatten().partition_map(|(role, failure)| if retired.contains(role) { Either::Left(failure) } else { Either::Right((role, Mutex::new(Some(failure)))) });
        let is_ready = |role: &str| !failed.contains_key(role);
        let pooled = OptionFuture::from(plan.pooler_limits.as_ref().map(|limits| self.limit_pooler(limits))).await.and_then(Result::err);
        let targets = databases.iter().map(|&database| (database, Vec::new())).chain(changing).collect::<BTreeMap<_, _>>();
        let settling = stream::iter(targets).map(async |(database, steps)| {
            let applied = async {
                steps.iter().flat_map(|change| change.required_roles()).find_map(|role| Some((role, failed.get(role)?))).map_or(Ok(()), |(role, failure)| {
                    let failure = failure.lock().unwrap_or_else(PoisonError::into_inner).take();
                    Err(failure.unwrap_or_else(|| PostgresError::refused(format_args!("role `{role}`"), "could not be prepared for another database")))
                })?;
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
        let unclaimed = failed.into_values().filter_map(|failure| failure.into_inner().unwrap_or_else(PoisonError::into_inner));
        unretired.into_iter().chain(unclaimed).chain(pooled).map(E::from).collect()
    }

    async fn apply_target<'credentials>(&self, changes: &[&DatabaseChange], credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync)) -> Result<(), PostgresError> {
        fn session<'change>(maintenance: &'change str, change: &'change DatabaseChange) -> &'change str {
            match (change, change.target()) {
                (DatabaseChange::CreateDatabase { .. } | DatabaseChange::AlterOwner { .. }, _) | (_, ChangeTarget::Role(_)) => maintenance,
                (_, ChangeTarget::Database(database)) => database,
            }
        }
        let maintenance = self.endpoints.database;
        let changes = changes.iter().copied().filter(|change| !matches!(change, DatabaseChange::ApplySchema { .. })).collect::<Vec<_>>();
        for steps in changes.chunk_by(|left, right| session(maintenance, left) == session(maintenance, right)) {
            let within = steps.first().map_or(maintenance, |change| session(maintenance, change));
            let applying = self.endpoints.with_session(within, async |connection| {
                for change in steps {
                    self.apply_change(connection, change, credential).await?;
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
            DatabaseChange::LimitConnections { role, connections } => self.limit_connections(connection, role, *connections).await?,
            DatabaseChange::CreateDatabase { database, owner } => {
                roles::assume(connection, &[owner]).await?;
                execute(connection, format!("CREATE DATABASE {} OWNER {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::AlterOwner { database, owner } => {
                roles::assume(connection, &[owner]).await?;
                execute(connection, format!("ALTER DATABASE {} OWNER TO {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::RefreshCollation { .. } => refresh_collations(connection).await?,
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
