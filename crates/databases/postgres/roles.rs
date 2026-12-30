use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::{borrow::Cow, io};

use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection, types::Json};
use tokio::task::spawn_blocking;

use self::connection_limits::Demand;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, MAX_IDENTIFIER_LENGTH};
use crate::ownership::{Claim, OwnershipComment, Principal, RoleEntry, StoredPassword, Verifier, database_owner, lock_names};
use crate::server::{LOCAL_COMMIT, Server, execute, execute_formatted, identifier, poll};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connection_limits;
pub mod privileges;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSpec<'spec> {
    pub role: &'spec str,
    pub direct_connections: u64,
    pub pooled_clients: BTreeMap<&'spec str, u64>,
    pub poolers: u32 = 1,
}

#[derive(Debug, Clone, Copy)]
pub struct IssuedLogin<'spec> {
    pub user: &'spec str,
    pub principal: &'spec str,
    pub password: &'spec SecretString,
    pub database: &'spec str,
}

#[derive(Debug, Clone, Copy)]
pub struct Client<'spec> {
    pub login: IssuedLogin<'spec>,
    pub reader: Option<IssuedLogin<'spec>>,
    pub demand: Demand,
}

impl<'spec> Client<'spec> {
    pub fn logins(&self) -> impl Iterator<Item = &IssuedLogin<'spec>> { iter::once(&self.login).chain(&self.reader) }
}

#[derive(Debug, Clone, Copy)]
pub struct Login<'record> {
    pub user: &'record str,
    pub password: &'record SecretString,
}

#[derive(Debug, Clone)]
pub struct ClientLogin<'record> {
    pub login: Login<'record>,
    pub principal: Cow<'record, str>,
    pub acts_as_principal: bool,
}

#[derive(Debug, Clone)]
pub struct ValidLogins<'record> {
    pub administrator: Login<'record>,
    pub former_administrator: Option<Login<'record>> = None,
    pub roles: Vec<Login<'record>> = Vec::new(),
    pub clients: Vec<ClientLogin<'record>> = Vec::new(),
    pub replication: Vec<Login<'record>> = Vec::new(),
    pub router: Vec<Login<'record>> = Vec::new(),
}

impl ValidLogins<'_> {
    pub fn users(&self) -> impl Iterator<Item = &str> {
        let clients = self.clients.iter().map(|client| &client.login);
        chain!([&self.administrator], &self.former_administrator, &self.roles, &self.replication, &self.router, clients).map(|login| login.user)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RoleDeclaration<'spec> {
    pub(crate) password: Option<&'spec SecretString>,
    pub(crate) principal: Option<(Principal<'spec>, Option<&'spec RoleEntry>)> = None,
    pub(crate) databases: &'spec BTreeSet<&'spec str> = const { &BTreeSet::new() },
    pub(crate) is_adopted: bool = false,
}

// --- [OBSERVATION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    Unmanaged,
    Shared(NEVec<RoleUse>),
    Managed(ManagedRole),
}

impl Role {
    #[must_use]
    pub const fn managed(&self) -> Option<&ManagedRole> {
        match self {
            Self::Unmanaged | Self::Shared(_) => None,
            Self::Managed(role) => Some(role),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRole {
    pub login: LoginState,
    pub connection_limit: Option<i32>,
    pub excess: Vec<Excess> = Vec::new(),
    pub undeclared_databases: Vec<String> = Vec::new(),
    pub settings_drifted: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginState {
    Active,
    Unclaimed,
    PasswordMismatch,
    MembershipMismatch,
    Terminating,
    Disabled,
}

// --- [CHANGES]

#[derive(Debug, Clone, derive_more::Display, derive_more::PartialEq, derive_more::Eq)]
pub enum RoleChange<'spec> {
    #[display("is created")]
    Create(#[eq(skip)] &'spec SecretString),
    #[display("gets the recorded password")]
    ResetLogin(#[eq(skip)] &'spec SecretString),
    #[display("can no longer log in")]
    Disable,
    #[display("may open {_0} connections")]
    LimitConnections(i32),
    #[display("loses {_0}")]
    Revoke(Excess),
    #[display("loses its rights in database {_0}")]
    LeaveDatabase(String),
}

impl RoleChange<'_> {
    pub(crate) const fn retires(&self) -> bool {
        match self {
            Self::Disable | Self::LeaveDatabase(_) => true,
            Self::Create(_) | Self::ResetLogin(_) | Self::LimitConnections(_) | Self::Revoke(_) => false,
        }
    }

    pub(crate) fn before_retirement(changes: Vec<Self>) -> Option<Vec<Self>> {
        let is_leaving = changes.contains(&Self::Disable);
        let immediate = changes.into_iter().filter(|change| !is_leaving && !change.retires()).collect::<Vec<_>>();
        (!immediate.is_empty()).then_some(immediate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MissingPassword;

impl ManagedRole {
    fn changes<'spec>(&self, connections: Option<i32>, password: Option<&'spec SecretString>) -> Result<Vec<RoleChange<'spec>>, MissingPassword> {
        let login = match (self.login, connections) {
            (LoginState::Active | LoginState::MembershipMismatch, Some(_)) | (LoginState::Disabled, None) => None,
            (LoginState::Unclaimed | LoginState::PasswordMismatch | LoginState::Terminating | LoginState::Disabled, Some(_)) => Some(RoleChange::ResetLogin(password.ok_or(MissingPassword)?)),
            (LoginState::Active | LoginState::Unclaimed | LoginState::PasswordMismatch | LoginState::MembershipMismatch | LoginState::Terminating, None) => Some(RoleChange::Disable),
        };
        let limit = connections.filter(|&connections| self.connection_limit != Some(connections)).map(RoleChange::LimitConnections);
        let revoked = self.excess.iter().filter(|excess| excess.is_revocable()).cloned().map(RoleChange::Revoke);
        Ok(login.into_iter().chain(limit).chain(revoked).chain(self.undeclared_databases.iter().cloned().map(RoleChange::LeaveDatabase)).collect())
    }
}

// --- [POOLERS]

#[must_use = "Poolers keep former sessions and logins until these changes reach them"]
#[derive(Debug, Clone, Default)]
pub struct PoolerChanges {
    pub databases: BTreeSet<String>,
    pub logins: BTreeMap<String, PooledLogin>,
}

#[derive(Debug, Clone)]
pub enum PooledLogin {
    Admitted { principal: String, secret: SecretString },
    Reset { secret: SecretString },
    Disconnected { replacement: Option<SecretString> },
    Removed,
}

impl PoolerChanges {
    pub(crate) fn database(name: &str) -> Self { Self { databases: BTreeSet::from([name.to_owned()]), ..Self::default() } }

    fn login(user: &str, login: PooledLogin) -> Self { Self { logins: BTreeMap::from([(user.to_owned(), login)]), ..Self::default() } }
}

impl FromIterator<Self> for PoolerChanges {
    fn from_iter<T: IntoIterator<Item = Self>>(changes: T) -> Self {
        let (databases, logins): (Vec<_>, Vec<_>) = changes.into_iter().map(|Self { databases, logins }| (databases, logins)).unzip();
        Self { databases: itertools::concat(databases), logins: itertools::concat(logins) }
    }
}

// --- [SESSIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenTransactions {
    Await,
    End,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Server<'_> {
    pub(crate) async fn role(&self, name: &str, entry: &RoleEntry, declaration: RoleDeclaration<'_>) -> Result<Role, PostgresError> {
        let RoleDeclaration { password, principal, databases, is_adopted } = declaration;
        let (claim, comment) = entry.ownership_comment(self.owner);
        let login = match (claim, password) {
            (Claim::Nobody, _) if is_adopted => match entry.uses_beyond(databases) {
                Some(uses) => return Ok(Role::Shared(uses)),
                None => LoginState::Unclaimed,
            },
            (Claim::Nobody | Claim::Another, _) => return Ok(Role::Unmanaged),
            (Claim::Own, _) if !entry.can_login && entry.has_sessions => LoginState::Terminating,
            (Claim::Own, _) if !entry.can_login || principal.is_some() && entry.connection_limit == Some(0) => LoginState::Disabled,
            (Claim::Own, Some(password)) if !self.accepts(name, password, &entry.password).await? => LoginState::PasswordMismatch,
            (Claim::Own, _) if principal.is_some_and(|(principal, _)| !entry.has_principal(principal)) => LoginState::MembershipMismatch,
            (Claim::Own, _) => LoginState::Active,
        };
        Ok(Role::Managed(ManagedRole {
            login,
            connection_limit: entry.connection_limit,
            excess: entry.excess(principal.map(|(principal, _)| principal)),
            undeclared_databases: entry.databases.iter().filter(|database| !databases.contains(database.as_str())).cloned().collect(),
            settings_drifted: comment.settings_pending || principal.is_some_and(|(principal, source)| source.is_some_and(|source| !entry.has_settings_of(principal, source))),
        }))
    }

    async fn accepts(&self, role: &str, password: &SecretString, stored: &StoredPassword) -> Result<bool, PostgresError> {
        match stored {
            StoredPassword::Missing => Ok(false),
            StoredPassword::Scram(verifier) => {
                let (verifier, password) = (verifier.clone(), password.clone());
                Ok(spawn_blocking(move || verifier.accepts(&password)).await.map_err(io::Error::from)?)
            }
            StoredPassword::Hidden => match self.verify_login(role, password, self.administrator.database).await {
                Ok(()) => Ok(true),
                Err(failure) => match failure.code() {
                    Some("28P01") => Ok(false),
                    Some("42501" | "53300") => Ok(true),
                    _ => Err(failure),
                },
            },
        }
    }
}

// --- [PLANNING]

pub(crate) fn changes<'spec>(observed: Option<&Role>, connections: Option<i32>, password: Option<&'spec SecretString>) -> Result<Vec<RoleChange<'spec>>, MissingPassword> {
    match (observed, connections) {
        (Some(Role::Managed(role)), _) => role.changes(connections, password),
        (None, Some(connections)) => Ok(vec![RoleChange::Create(password.ok_or(MissingPassword)?), RoleChange::LimitConnections(connections)]),
        (Some(Role::Unmanaged | Role::Shared(_)), _) | (None, None) => Ok(Vec::new()),
    }
}

// --- [STATEMENTS]

pub(crate) fn random_password() -> SecretString { Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32).into() }

pub(crate) fn login_statement(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let (name, password, comment) = (identifier(role), Verifier::new(role, password).literal(), OwnershipComment::new(owner).statement("ROLE", role));
    format!("{verb} ROLE {name} LOGIN PASSWORD {password} VALID UNTIL 'infinity'; {comment}")
}

pub(crate) async fn assume(connection: &mut PgConnection, roles: &[&str]) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', rolname, current_user), '; ') FROM pg_catalog.pg_roles
         WHERE rolname = ANY($1) AND NOT (pg_has_role(oid, 'SET') AND pg_has_role(oid, 'USAGE')) HAVING count(*) > 0",
    );
    execute_formatted(connection, statement.bind(roles)).await
}

fn absent(role: &str) -> PostgresError { PostgresError::refused(format_args!("role `{role}`"), "does not exist") }

impl Server<'_> {
    // --- [ISSUE]

    pub async fn issue(&self, login: &IssuedLogin<'_>) -> Result<PoolerChanges, PostgresError> {
        let changes = self.configure_login(login, Principal::Assumed(login.principal), None).await?;
        self.verify_login(login.user, login.password, login.database).await?;
        Ok(changes)
    }

    pub(crate) async fn configure_login(&self, login: &IssuedLogin<'_>, membership: Principal<'_>, connections: Option<i32>) -> Result<PoolerChanges, PostgresError> {
        const SESSIONS: &str = "SELECT DISTINCT datname::text FROM pg_catalog.pg_stat_activity WHERE $2 AND usename = $1 AND datname IS NOT NULL";
        let (IssuedLogin { user, password, .. }, principal) = (*login, membership.role());
        (user != principal && user.len() <= MAX_IDENTIFIER_LENGTH).ok_or_else(|| PostgresError::refused(format_args!("role `{user}`"), "must be a different PostgreSQL login name"))?;
        self.with_cluster(self.administrator.database, None, async |connection| {
            let source = self.own_role(&mut *connection, principal).await?.ok_or_else(|| absent(principal))?;
            let prior = self.own_role(&mut *connection, user).await?;
            let (secret, statement) = match &prior {
                Some(entry) if entry.can_login && self.accepts(user, password, &entry.password).await? => (entry.password.secret().unwrap_or_else(|| password.clone()), None),
                prior => (Verifier::new(user, password).secret(), Some(login_statement(prior.as_ref().map_or("CREATE", |_| "ALTER"), user, password, self.owner))),
            };
            let databases = prior.as_ref().map_or_default(|entry| entry.databases.as_slice());
            for database in databases {
                self.leave_database(database, user).await?;
            }
            let excess = prior.iter().flat_map(|entry| entry.excess(Some(membership))).filter(Excess::is_revocable).map(|excess| excess.revocation(user));
            let repairs = statement.into_iter().chain(excess).collect::<Vec<_>>();

            let mut transaction = connection.begin().await?;
            execute(&mut transaction, format!("{LOCAL_COMMIT}; {}", repairs.join("; "))).await?;
            let settings = sqlx::query_scalar::<_, String>(include_str!("roles/login.sql")).bind(principal).bind(user);
            let settings = settings.bind(connections.or(source.connection_limit).unwrap_or(-1)).bind(matches!(membership, Principal::Assumed(_))).fetch_optional(&mut *transaction).await?;
            let is_outdated = prior.as_ref().is_some_and(|entry| !repairs.is_empty() || !databases.is_empty() || settings.is_some() || entry.ownership_comment(self.owner).1.settings_pending);
            let pending = is_outdated.then(|| OwnershipComment { settings_pending: true, ..OwnershipComment::new(self.owner) }.statement("ROLE", user));
            execute(&mut transaction, settings.into_iter().chain(pending).join("; ")).await?;
            transaction.commit().await?;

            let databases = sqlx::query_scalar::<_, String>(SESSIONS).bind(user).bind(is_outdated).fetch_all(connection).await?.into_iter().collect();
            let admission = match membership {
                Principal::Assumed(principal) => PooledLogin::Admitted { principal: principal.to_owned(), secret },
                Principal::Inherited(_) => PooledLogin::Reset { secret },
            };
            Ok(PoolerChanges { databases, ..PoolerChanges::login(user, admission) })
        })
        .await
    }

    pub async fn confirm_renewal(&self, PoolerChanges { databases, logins }: PoolerChanges) -> Result<(), PostgresError> {
        let databases = databases.iter().map(String::as_str).collect::<Vec<_>>();
        let logins = logins.iter().filter(|(_, login)| matches!(login, PooledLogin::Admitted { .. } | PooledLogin::Reset { .. })).map(|(user, _)| user.as_str()).collect::<Vec<_>>();
        if databases.is_empty() && logins.is_empty() {
            return Ok(());
        }
        let confirming = self.with_cluster(self.administrator.database, None, async |connection| {
            let renewals = self.catalog(&mut *connection, &databases, &logins).await?.renewals(self.owner).join("; ");
            Ok(execute(connection, renewals).await?)
        });
        confirming.await
    }

    pub async fn login_secrets(&self, logins: &[&str]) -> Result<BTreeMap<String, SecretString>, PostgresError> {
        self.hosting.is_superuser().ok_or_else(|| PostgresError::refused("server", "belongs to a supplier, which shows nobody the secrets of its logins"))?;
        let reading = self.with_cluster(self.administrator.database, None, async |connection| Ok(self.catalog(connection, &[], logins).await?.roles));
        Ok(reading.await?.into_iter().filter_map(|(login, entry)| Some((login, entry.password.secret()?))).collect())
    }

    // --- [RETIREMENT]

    pub async fn retire_login(&self, role: &str, replacement: Option<&SecretString>) -> Result<PoolerChanges, PostgresError> {
        let replacement = replacement.map(|password| Verifier::new(role, password));
        let retiring = self.with_cluster(self.administrator.database, None, async |connection| match self.own_role(&mut *connection, role).await? {
            Some(_) => self.retire(connection, role, replacement.as_ref(), OpenTransactions::Await).await,
            None if replacement.is_none() => Ok(()),
            None => Err(absent(role)),
        });
        retiring.await?;
        Ok(PoolerChanges::login(role, PooledLogin::Disconnected { replacement: replacement.map(|verifier| verifier.secret()) }))
    }

    pub async fn retire_login_pair(&self, principal: &str, former: &str, standby: Option<&SecretString>) -> Result<PoolerChanges, PostgresError> {
        let retired = self.retire_login(principal, standby).await?;
        let removed = if principal == former { None } else { Some(self.remove_login(former).await?) };
        Ok(iter::once(retired).chain(removed).collect())
    }

    pub async fn end_other_logins(&self, valid: &BTreeSet<&str>) -> Result<BTreeSet<String>, PostgresError> {
        self.with_cluster(self.administrator.database, None, async |connection| {
            let Json(roles) = sqlx::query_scalar::<_, Json<BTreeMap<String, RoleEntry>>>(AssertSqlSafe(RoleEntry::others("pg_roles"))).fetch_one(&mut *connection).await?;
            let ended = RoleEntry::ending(&roles, valid, self.owner);
            let mut failures = Vec::new();
            for role in &ended {
                failures.extend(self.retire(&mut *connection, role, None, OpenTransactions::End).await.err());
            }
            PostgresError::all(failures).map(|()| ended)
        })
        .await
    }

    pub async fn remove_login(&self, user: &str) -> Result<PoolerChanges, PostgresError> { self.remove(user, OpenTransactions::Await).await }

    pub async fn end_client(&self, user: &str) -> Result<PoolerChanges, PostgresError> { self.remove(user, OpenTransactions::End).await }

    async fn remove(&self, user: &str, transactions: OpenTransactions) -> Result<PoolerChanges, PostgresError> {
        const HOLDINGS: &str = "
            SELECT DISTINCT datname::text, datdba = refobjid
            FROM pg_catalog.pg_shdepend JOIN pg_catalog.pg_database d ON d.oid = dbid OR d.oid = objid AND classid = 'pg_catalog.pg_database'::regclass AND deptype = 'o'
            WHERE refclassid = 'pg_catalog.pg_authid'::regclass AND refobjid = to_regrole(quote_ident($1))";
        let removing = self.with_cluster(self.administrator.database, None, async |connection| {
            if self.own_role(&mut *connection, user).await?.is_none() {
                return Ok(());
            }
            self.retire(&mut *connection, user, None, transactions).await?;
            let holdings = sqlx::query_as::<_, (String, bool)>(HOLDINGS).bind(user).fetch_all(&mut *connection).await?;
            let owned = holdings.iter().filter(|(_, is_owner)| *is_owner).map(|(database, _)| format!("owns database `{database}`"));
            PostgresError::unless(format_args!("role `{user}`"), owned)?;
            for (database, _) in &holdings {
                let releasing = self.with_cluster(database, None, async |session| {
                    let owner = database_owner(&mut *session).await?;
                    assume(&mut *session, &[&owner, user]).await?;
                    Ok(execute(session, format!("REASSIGN OWNED BY {0} TO {1}; DROP OWNED BY {0}", identifier(user), identifier(&owner))).await?)
                });
                releasing.await?;
            }
            Ok(execute(connection, format!("DROP OWNED BY {0}; DROP ROLE {0}", identifier(user))).await?)
        });
        removing.await?;
        Ok(PoolerChanges::login(user, PooledLogin::Removed))
    }

    async fn retire(&self, connection: &mut PgConnection, role: &str, replacement: Option<&Verifier>, transactions: OpenTransactions) -> Result<(), PostgresError> {
        assume(&mut *connection, &[role]).await?;
        let change = replacement.map_or_else(|| "NOLOGIN PASSWORD NULL".to_owned(), |verifier| format!("PASSWORD {}", verifier.literal()));
        execute(&mut *connection, format!("ALTER ROLE {} {change}; {}", identifier(role), OwnershipComment::new(self.owner).statement("ROLE", role))).await?;
        self.disconnect_role(connection, role, transactions).await
    }

    pub(crate) async fn disconnect_role(&self, connection: &mut PgConnection, role: &str, transactions: OpenTransactions) -> Result<(), PostgresError> {
        const TERMINATE: &str = "
            SELECT coalesce(bool_and(CASE WHEN xact_start IS NULL OR $3 THEN NOT pg_terminate_backend(pid) ELSE false END), true)
            FROM pg_stat_activity WHERE usename = $1 AND pid <> pg_backend_pid() AND ($2 OR client_addr IS NOT NULL)";
        let terminating = poll(self.drain, async || {
            let terminating = sqlx::query_scalar::<_, bool>(TERMINATE).bind(role).bind(role != ADMINISTRATOR).bind(transactions == OpenTransactions::End);
            Ok(terminating.fetch_one(&mut *connection).await?.ok_or(()))
        });
        terminating.await?.map_err(|_| PostgresError::refused(format_args!("role `{role}`"), "still has sessions or active transactions"))
    }

    // --- [ADMINISTRATOR]

    pub async fn change_password(&self, next: &SecretString) -> Result<(), PostgresError> {
        let current = self.administrator;
        self.hosting.pooler().is_none().ok_or_else(|| PostgresError::refused(format_args!("role `{}`", current.user), "needs a second login while the pooler uses its password"))?;
        let changed = self
            .with_cluster(current.database, None, async |connection| {
                let password = Verifier::new(current.user, next).literal();
                Ok(execute(connection, format!("ALTER ROLE SESSION_USER PASSWORD {password}")).await?)
            })
            .await;
        match changed {
            Err(failure) if failure.code() != Some("28P01") => Err(failure),
            Ok(()) | Err(_) => {
                let renewed = Server { administrator: self.login(current.user, next, current.database), ..*self };
                renewed.with_cluster(current.database, None, async |connection| renewed.disconnect_role(connection, current.user, OpenTransactions::Await).await).await
            }
        }
    }

    // --- [CHANGES]

    pub(crate) async fn change_role(&self, connection: &mut PgConnection, role: &str, change: &RoleChange<'_>) -> Result<PoolerChanges, PostgresError> {
        match change {
            RoleChange::Create(password) => self.write_login(connection, "CREATE", role, password).await,
            RoleChange::ResetLogin(password) => self.write_login(connection, "ALTER", role, password).await,
            RoleChange::Disable => {
                self.retire(connection, role, None, OpenTransactions::Await).await?;
                Ok(PoolerChanges::login(role, PooledLogin::Disconnected { replacement: None }))
            }
            RoleChange::LimitConnections(connections) => {
                execute(connection, format!("{LOCAL_COMMIT}; ALTER ROLE {} CONNECTION LIMIT {connections}", identifier(role))).await?;
                Ok(PoolerChanges::default())
            }
            RoleChange::Revoke(excess) => Ok(execute(connection, excess.revocation(role)).await.map(|()| PoolerChanges::default())?),
            RoleChange::LeaveDatabase(database) => self.leave_database(database, role).await.map(|()| PoolerChanges::default()),
        }
    }

    async fn write_login(&self, connection: &mut PgConnection, verb: &str, role: &str, password: &SecretString) -> Result<PoolerChanges, PostgresError> {
        execute(connection, format!("{LOCAL_COMMIT}; {}; {}", lock_names([role]), login_statement(verb, role, password, self.owner))).await?;
        Ok(PoolerChanges::login(role, PooledLogin::Reset { secret: Verifier::new(role, password).secret() }))
    }

    async fn leave_database(&self, database: &str, role: &str) -> Result<(), PostgresError> {
        const REVOCATIONS: &str = concat!(
            "WITH ",
            include_str!("roles/granted_by.sql"),
            ", ",
            include_str!("roles/revocations.sql"),
            "SELECT string_agg(statement, '; ') FROM revocations WHERE role = to_regrole(quote_ident($1)) HAVING count(*) > 0"
        );
        self.with_cluster(database, None, async |session| Ok(execute_formatted(session, sqlx::query_scalar(REVOCATIONS).bind(role)).await?)).await
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::ownership::{Attribute, Excess, RoleUse};
