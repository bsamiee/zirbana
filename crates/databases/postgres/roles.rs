use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::{borrow::Cow, io};

use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use rand::distr::{Alphanumeric, SampleString};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection, PgConnection, types::Json};
use tokio::task::spawn_blocking;

use self::connection_limits::Demand;
use crate::databases::{Refusal, Subject};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, MAX_IDENTIFIER_LENGTH, RoleNames};
use crate::ownership::{Claim, OwnershipComment, StoredPassword, Verifier, database_owner, lock_names};
use crate::pgbouncer::PooledLogin;
use crate::server::{LOCAL_COMMIT, Server, execute, execute_formatted, identifier, literal, poll};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connection_limits;
pub mod privileges;
mod services;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSpec<'spec> {
    pub role: &'spec str,
    pub direct_connections: u64,
    pub pooled_clients: BTreeMap<&'spec str, u64>,
    pub poolers: u32 = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal<'spec> {
    Role(&'spec str),
    Editor(&'spec RoleNames),
    Viewer(&'spec RoleNames),
}

impl<'spec> Principal<'spec> {
    pub const fn role(self) -> &'spec str {
        match self {
            Self::Role(role) => role,
            Self::Editor(roles) => roles.editor.as_str(),
            Self::Viewer(roles) => roles.viewer.as_str(),
        }
    }

    pub(crate) const fn group(self) -> Option<&'spec RoleNames> {
        match self {
            Self::Role(_) => None,
            Self::Editor(roles) | Self::Viewer(roles) => Some(roles),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct IssuedLogin<'spec> {
    pub user: &'spec str,
    pub principal: Principal<'spec>,
    pub password: &'spec SecretString,
    pub database: &'spec str,
}

impl<'spec> IssuedLogin<'spec> {
    pub(crate) const fn request(&self) -> RoleRequest<'spec> { RoleRequest { name: self.user, principal: Some(self.principal.role()), is_assumed: self.principal.group().is_none(), .. } }

    pub(crate) fn sharing(&self) -> &'spec str { self.principal.group().map_or_else(|| self.principal.role(), |_| self.user) }

    pub(crate) fn changes(&self, current: Option<&Result<Role, Refusal>>, connections: i32) -> Result<Vec<RoleChange<'spec>>, Refusal> {
        (self.user != self.principal.role()).ok_or_else(|| Refusal::OwnPrincipal { login: self.user.to_owned() })?;
        RoleChange::between(self.user, current, Some(connections), Some(self.password))
    }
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
    pub services: Vec<ServiceLogin<'record>> = Vec::new(),
}

impl ValidLogins<'_> {
    #[cfg(feature = "docker")]
    pub(crate) fn requests(&self) -> Vec<RoleRequest<'_>> {
        let clients = self.clients.iter();
        clients.map(|ClientLogin { login, principal, acts_as_principal }| RoleRequest { name: login.user, principal: Some(principal), is_assumed: *acts_as_principal, .. }).collect()
    }

    pub fn users(&self) -> impl Iterator<Item = &str> {
        let (services, clients) = (self.services.iter().map(|service| &service.login), self.clients.iter().map(|client| &client.login));
        chain!([&self.administrator], &self.former_administrator, &self.roles, services, clients).map(|login| login.user)
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct RoleRequest<'role> {
    pub(crate) name: &'role str,
    pub(crate) principal: Option<&'role str> = None,
    pub(crate) is_assumed: bool = false,
    pub(crate) databases: BTreeSet<&'role str> = BTreeSet::new(),
}

#[derive(Debug, Deserialize)]
pub(crate) struct RoleEntry {
    pub(crate) claim: Claim,
    pub(crate) password: StoredPassword,
    pub(crate) uses: Vec<RoleUse>,
    #[serde(flatten)]
    pub(crate) role: Role,
}

impl RoleEntry {
    pub(crate) fn query(accounts: &str, owner: &str, requests: &str, condition: &str) -> String {
        format!(
            "WITH accounts AS (
                SELECT account.*, principal, is_assumed, coalesce(databases, '{{}}') AS databases, to_regrole(quote_ident(principal))::oid AS principal_oid, {owner} AS marker
                FROM pg_catalog.{accounts} account LEFT JOIN jsonb_to_recordset({requests}) requests(name text, principal text, is_assumed bool, databases text[]) ON name = rolname WHERE {condition}
            ) {}",
            include_str!("roles/entries.sql")
        )
    }

    pub(crate) fn others(accounts: &str, owner: &str, requests: &[RoleRequest<'_>]) -> String {
        Self::query(accounts, &literal(owner), &literal(&json!(requests).to_string()), "NOT starts_with(rolname, 'pg_') AND rolname <> current_user")
    }

    pub(crate) fn is_ours(&self, name: &str, adopted: &BTreeSet<&str>) -> bool { self.claim == Claim::Own || self.claim == Claim::Nobody && self.uses.is_empty() && adopted.contains(name) }

    pub(crate) fn ending(roles: &BTreeMap<String, Self>, valid: &BTreeSet<&str>) -> BTreeSet<String> {
        let ending = roles.iter().filter(|(role, entry)| entry.claim == Claim::Own && entry.role.login != LoginState::Disabled && !valid.contains(role.as_str()));
        ending.map(|(role, _)| role.clone()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct Role {
    pub login: LoginState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_limit: Option<i32>,
    pub excess: Vec<Excess> = Vec::new(),
    pub undeclared_databases: Vec<String> = Vec::new(),
    pub settings_drifted: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase", deserialize = "snake_case"))]
pub enum LoginState {
    Active,
    MembershipMismatch,
    Drifted,
    Disabled,
}

impl LoginState {
    pub(crate) const fn is_admitted(self) -> bool { matches!(self, Self::Active | Self::MembershipMismatch) }
}

// --- [CHANGES]

#[derive(Debug, Clone, derive_more::Display, derive_more::PartialEq, derive_more::Eq)]
pub enum RoleChange<'spec> {
    #[display("gets rights on the tables of {}", roles.writer)]
    GrantGroup { database: &'spec str, roles: &'spec RoleNames, group: &'spec str },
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
    #[display("becomes a member of its role")]
    GrantPrincipal,
    #[display("takes over the settings of its role")]
    CopySettings,
    #[display("is removed")]
    Remove,
}

impl<'spec> RoleChange<'spec> {
    pub(crate) const fn ends_former_login(&self) -> bool { matches!(self, Self::ResetLogin(_) | Self::Disable) }

    pub(crate) fn between(role: &str, current: Option<&Result<Role, Refusal>>, connections: Option<i32>, password: Option<&'spec SecretString>) -> Result<Vec<Self>, Refusal> {
        let password = || password.ok_or_else(|| Refusal::MissingPassword { role: role.to_owned() });
        let (current, login) = match (current, connections) {
            (None, _) if role.len() > MAX_IDENTIFIER_LENGTH => return Err(Refusal::LongName { name: role.to_owned() }),
            (None | Some(Err(_)), None) => return Ok(Vec::new()),
            (None, Some(connections)) => return Ok(vec![Self::Create(password()?), Self::LimitConnections(connections)]),
            (Some(Err(foreign)), Some(_)) => return Err(foreign.clone()),
            (Some(Ok(current)), Some(_)) => (current, (!current.login.is_admitted()).then_some(Self::ResetLogin(password()?))),
            (Some(Ok(current)), None) => (current, (current.login != LoginState::Disabled).then_some(Self::Disable)),
        };
        let limit = connections.filter(|&connections| current.connection_limit.unwrap_or(-1) != connections).map(Self::LimitConnections);
        let revoked = current.excess.iter().filter(|excess| excess.is_revocable()).cloned().map(Self::Revoke);
        Ok(chain!(login, limit, revoked, current.undeclared_databases.iter().cloned().map(Self::LeaveDatabase)).collect())
    }
}

// --- [SESSIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTransactions {
    Await,
    End,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PASSWORDS]

impl Server<'_> {
    pub(crate) async fn observe_role(&self, name: &str, entry: RoleEntry, password: Option<&SecretString>, adopted: &BTreeSet<&str>) -> Result<Result<Role, Refusal>, PostgresError> {
        if !entry.is_ours(name, adopted) {
            return Ok(Err(Refusal::ForeignRole { role: name.to_owned(), uses: entry.uses }));
        }
        let RoleEntry { claim, password: stored, role, .. } = entry;
        let accepting = OptionFuture::from(password.filter(|_| role.login.is_admitted()).map(|password| self.accepts(name, password, stored)));
        let is_current = claim == Claim::Own && accepting.await.unwrap_or(Ok(true))?;
        Ok(Ok(Role { login: if is_current { role.login } else { LoginState::Drifted }, ..role }))
    }

    async fn accepts(&self, role: &str, password: &SecretString, stored: StoredPassword) -> Result<bool, PostgresError> {
        match stored {
            StoredPassword::Missing => Ok(false),
            StoredPassword::Scram(verifier) => {
                let (role, password) = (role.to_owned(), password.clone());
                Ok(spawn_blocking(move || verifier == Verifier::new(&role, &password)).await.map_err(io::Error::from)?)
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

// --- [STATEMENTS]

pub(crate) fn random_password() -> SecretString { Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32).into() }

pub(crate) fn login_statement(verb: &str, role: &str, password: &SecretString, owner: &str) -> String {
    let (name, password, comment) = (identifier(role), Verifier::new(role, password).literal(), OwnershipComment::new(owner).statement("ROLE", role));
    format!("{verb} ROLE {name} LOGIN PASSWORD {password} VALID UNTIL 'infinity'; {comment}")
}

pub(crate) async fn assume(connection: &mut PgConnection, roles: &[&str]) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(
        "SELECT string_agg(format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', rolname, current_user), '; ') FROM pg_catalog.pg_roles
         WHERE rolname = ANY($1) AND NOT (pg_has_role(oid, 'SET') AND pg_has_role(oid, 'USAGE')) AND pg_has_role(oid, 'MEMBER WITH ADMIN OPTION') HAVING count(*) > 0",
    );
    execute_formatted(connection, statement.bind(roles)).await
}

fn absent(role: &str) -> PostgresError { PostgresError::refused(format_args!("role `{role}`"), "does not exist") }

impl Server<'_> {
    // --- [ISSUE]

    pub async fn issue(&self, login: &IssuedLogin<'_>) -> Result<(), PostgresError> {
        let (user, principal) = (login.user, login.principal.role());
        let issuing = self.with_cluster(self.administrator.database, async |connection| {
            let mut cluster = self.catalog(&mut *connection, &[], &[principal, user], &[login.request()]).await?;
            let source = cluster.own_role(principal)?.ok_or_else(|| absent(principal))?;
            let current = cluster.roles.remove(user).map(|entry| self.observe_role(user, entry, Some(login.password), const { &BTreeSet::new() }));
            let current = OptionFuture::from(current).await.transpose()?;
            let changes = login.changes(current.as_ref(), source.role.connection_limit.unwrap_or(-1)).map_err(|refusal| refusal.of(Subject::Role(user.to_owned())))?;
            self.change_role(connection, user, &changes.iter().collect::<Vec<_>>(), Some(login)).await
        });
        let issued = issuing.await?;
        self.verify_login(user, login.password, login.database).await?;
        self.follow(&issued.map(|pooled| (user.to_owned(), pooled)).into_iter().collect(), &[], None).await
    }

    pub async fn login_secrets(&self, logins: &[&str]) -> Result<BTreeMap<String, SecretString>, PostgresError> {
        self.hosting.is_superuser().ok_or_else(|| PostgresError::refused("server", "belongs to a supplier, which shows nobody the secrets of its logins"))?;
        let reading = self.with_cluster(self.administrator.database, async |connection| Ok(self.catalog(connection, &[], logins, &[]).await?.roles));
        Ok(reading.await?.into_iter().filter_map(|(login, entry)| Some((login, entry.password.secret()?))).collect())
    }

    // --- [RETIREMENT]

    pub async fn retire_login(&self, role: &str, former: &str, standby: Option<&SecretString>) -> Result<(), PostgresError> {
        let standby = standby.map(|password| Verifier::new(role, password));
        let retiring = self.with_cluster(self.administrator.database, async |connection| match self.own_role(&mut *connection, role).await? {
            Some(_) => self.retire(connection, role, standby.as_ref(), OpenTransactions::Await).await,
            None if standby.is_none() => Ok(()),
            None => Err(absent(role)),
        });
        retiring.await?;
        let retired = PooledLogin::Disconnected { replacement: standby.map(|verifier| verifier.secret()) };
        let removed = if role == former { None } else { Some((former.to_owned(), self.remove(former, OpenTransactions::Await).await?)) };
        self.follow(&iter::once((role.to_owned(), retired)).chain(removed).collect(), &[], None).await
    }

    pub async fn end_other_logins(&self, valid: &BTreeSet<&str>) -> Result<BTreeSet<String>, PostgresError> {
        self.with_cluster(self.administrator.database, async |connection| {
            let Json(roles) = sqlx::query_scalar::<_, Json<BTreeMap<String, RoleEntry>>>(AssertSqlSafe(RoleEntry::others("pg_roles", self.owner, &[]))).fetch_one(&mut *connection).await?;
            let ended = RoleEntry::ending(&roles, valid);
            let mut failures = Vec::new();
            for role in &ended {
                failures.extend(self.retire(&mut *connection, role, None, OpenTransactions::End).await.err());
            }
            PostgresError::all(failures).map(|()| ended)
        })
        .await
    }

    pub async fn remove_login(&self, user: &str, transactions: OpenTransactions) -> Result<(), PostgresError> {
        let removed = self.remove(user, transactions).await?;
        self.follow(&BTreeMap::from([(user.to_owned(), removed)]), &[], None).await
    }

    async fn remove(&self, user: &str, transactions: OpenTransactions) -> Result<PooledLogin, PostgresError> {
        const HOLDINGS: &str = "
            SELECT DISTINCT datname::text, datdba = refobjid
            FROM pg_catalog.pg_shdepend JOIN pg_catalog.pg_database d ON d.oid = dbid OR d.oid = objid AND classid = 'pg_catalog.pg_database'::regclass AND deptype = 'o'
            WHERE refclassid = 'pg_catalog.pg_authid'::regclass AND refobjid = to_regrole(quote_ident($1))";
        let removing = self.with_cluster(self.administrator.database, async |connection| {
            if self.own_role(&mut *connection, user).await?.is_none() {
                return Ok(());
            }
            self.retire(&mut *connection, user, None, transactions).await?;
            let holdings = sqlx::query_as::<_, (String, bool)>(HOLDINGS).bind(user).fetch_all(&mut *connection).await?;
            let owned = holdings.iter().filter(|(_, is_owner)| *is_owner).map(|(database, _)| format!("owns database `{database}`"));
            PostgresError::unless(format_args!("role `{user}`"), owned)?;
            for (database, _) in &holdings {
                let releasing = self.with_cluster(database, async |session| {
                    let owner = database_owner(&mut *session).await?;
                    assume(&mut *session, &[&owner, user]).await?;
                    Ok(execute(session, format!("REASSIGN OWNED BY {0} TO {1}; DROP OWNED BY {0}", identifier(user), identifier(&owner))).await?)
                });
                releasing.await?;
            }
            Ok(execute(connection, format!("DROP OWNED BY {0}; DROP ROLE {0}", identifier(user))).await?)
        });
        removing.await.map(|()| PooledLogin::Removed)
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
        let changed = self
            .with_cluster(current.database, async |connection| {
                let password = Verifier::new(current.user, next).literal();
                Ok(execute(connection, format!("ALTER ROLE SESSION_USER PASSWORD {password}")).await?)
            })
            .await;
        match changed {
            Err(failure) if failure.code() != Some("28P01") => Err(failure),
            Ok(()) | Err(_) => {
                let renewed = Server { administrator: self.login(current.user, next, current.database), ..*self };
                renewed.with_cluster(current.database, async |connection| renewed.disconnect_role(connection, current.user, OpenTransactions::Await).await).await
            }
        }
    }

    // --- [CHANGES]

    pub(crate) async fn change_role(&self, connection: &mut PgConnection, role: &str, changes: &[&RoleChange<'_>], issued: Option<&IssuedLogin<'_>>) -> Result<Option<PooledLogin>, PostgresError> {
        let (mut statements, mut login) = (vec![LOCAL_COMMIT.to_owned(), lock_names([role])], None);
        for change in changes {
            match change {
                RoleChange::Create(password) | RoleChange::ResetLogin(password) => {
                    let verb = if matches!(change, RoleChange::Create(_)) { "CREATE" } else { "ALTER" };
                    statements.push(login_statement(verb, role, password, self.owner));
                    login = Some(PooledLogin::Admitted { principal: role.to_owned(), secret: Verifier::new(role, password).secret() });
                }
                RoleChange::Disable => {
                    self.retire(&mut *connection, role, None, OpenTransactions::Await).await?;
                    login = Some(PooledLogin::Disconnected { replacement: None });
                }
                RoleChange::LimitConnections(connections) => statements.push(format!("ALTER ROLE {} CONNECTION LIMIT {connections}", identifier(role))),
                RoleChange::Revoke(excess) => statements.push(excess.revocation(role)),
                RoleChange::LeaveDatabase(database) => self.leave_database(database, role).await?,
                RoleChange::GrantGroup { database, roles, group } => Box::pin(self.prepare_group(database, roles, group)).await?,
                RoleChange::Remove => return Box::pin(self.remove(role, OpenTransactions::Await)).await.map(Some),
                RoleChange::GrantPrincipal | RoleChange::CopySettings => (),
            }
        }
        let mut transaction = connection.begin().await?;
        execute(&mut transaction, statements.join("; ")).await?;
        let Some(issued) = issued else {
            transaction.commit().await?;
            return Ok(login);
        };
        let following = sqlx::query_scalar::<_, String>(include_str!("roles/login.sql")).bind(issued.principal.role()).bind(role).bind(issued.principal.group().is_none());
        let following = following.fetch_optional(&mut *transaction).await?;
        let is_altered = following.is_some() || !changes.is_empty();
        let pending = is_altered.then(|| OwnershipComment { settings_pending: true, ..OwnershipComment::new(self.owner) }.statement("ROLE", role));
        execute(&mut transaction, following.into_iter().chain(pending).join("; ")).await?;
        transaction.commit().await?;
        Ok(Some(PooledLogin::Admitted { principal: issued.sharing().to_owned(), secret: Verifier::new(role, issued.password).secret() }))
    }

    async fn leave_database(&self, database: &str, role: &str) -> Result<(), PostgresError> {
        const REVOCATIONS: &str = concat!(
            "WITH ",
            include_str!("roles/granted_by.sql"),
            ", ",
            include_str!("roles/revocations.sql"),
            "SELECT string_agg(statement, '; ') FROM revocations WHERE role = to_regrole(quote_ident($1)) HAVING count(*) > 0"
        );
        self.with_cluster(database, async |session| Ok(execute_formatted(session, sqlx::query_scalar(REVOCATIONS).bind(role)).await?)).await
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::services::{Service, ServiceLogin};
pub use crate::ownership::{Attribute, Excess, RoleUse};
