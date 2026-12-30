use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use sqlx::{Connection, PgConnection};

use super::observation::{attributed, by_subject};
use super::{Acquisition, Claim, Creation, DatabaseChanges, DatabasePlan, ExtensionUpdate, Grant, LoginChange, LoginPlan, ServerPlan, ServerSpec, Subject, TempFileChange};
use crate::errors::PostgresError;
use crate::maintenance::refresh_collations;
use crate::ownership::{OwnershipComment, Principal, database_owner, lock_names, unowned};
use crate::pgbouncer::PoolerLimits;
use crate::replication;
use crate::roles::{self, PooledLogin, PoolerChanges, RoleChange, privileges::PrivilegeScope};
use crate::schema::execution::Progress;
use crate::server::{LOCAL_COMMIT, Server, execute, identifier};

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use = "Poolers keep former sessions and logins until `poolers` reaches them, and `failures` names the roles that no database settles"]
#[derive(Debug)]
pub struct Applied<E> {
    pub poolers: PoolerChanges,
    pub failures: BTreeMap<Subject, E>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    // --- [RECONCILIATION]

    pub async fn reconcile(&self, spec: &ServerSpec<'_>) -> Result<PoolerChanges, PostgresError> {
        let mut plan = self.plan(spec, self.observe(spec).await?).await;
        let refused = mem::take(&mut plan.refused);
        self.apply_whole(&plan, refused.into_values()).await
    }

    pub(super) async fn apply_whole(&self, plan: &ServerPlan<'_>, refused: impl IntoIterator<Item = PostgresError>) -> Result<PoolerChanges, PostgresError> {
        let failed = Mutex::new(Vec::new());
        let settled = async |_: &str, result: Result<(), PostgresError>| failed.lock().extend(result.err());
        let Applied { poolers, failures } = self.apply(plan, async |_| Ok(()), |_, _| (), settled).await;
        PostgresError::all(refused.into_iter().chain(failed.into_inner()).chain(failures.into_values())).map(|()| poolers)
    }

    pub async fn apply<E: From<PostgresError>>(
        &self,
        plan: &ServerPlan<'_>,
        before_schema: impl AsyncFn(&str) -> Result<(), E>,
        report: impl Fn(&str, Progress<'_>) + Sync,
        settled: impl AsyncFn(&str, Result<(), E>),
    ) -> Applied<E> {
        let adopting = |role: &str, changes: &[RoleChange<'_>]| {
            let is_reset = changes.iter().any(|change| matches!(change, RoleChange::ResetLogin(_)));
            let user = plan.spec.users(role).into_iter().exactly_one().ok()?;
            plan.databases.get(user)?.changes.privileges.as_ref()?.former_owners.as_ref().filter(|_| is_reset).map(|_| user)
        };
        let (leading, adopted): (Vec<_>, Vec<_>) = plan.roles.iter().partition_map(|(&role, changes)| match adopting(role, changes) {
            None => Either::Left((role, changes)),
            Some(database) => Either::Right((database, (role, changes))),
        });
        let mut adopted = adopted.into_iter().into_group_map();
        let (changed_roles, failed_roles) = self.apply_roles(&leading).await;
        let is_retired = |role: &str| plan.roles.get(role).is_some_and(|changes| changes.contains(&RoleChange::Disable));
        let unready = failed_roles.iter().map(|(role, _)| *role).filter(|role| !is_retired(role)).collect::<BTreeSet<_>>();
        let blocked = failed_roles.into_iter().flat_map(|(role, failure)| {
            let users = plan.spec.users(role).into_iter().filter(|database| unready.contains(role) && plan.databases.contains_key(database)).collect();
            attributed(role, failure, &users)
        });
        let mut blocked = by_subject(blocked);

        let targets =
            plan.databases.iter().map(|(&name, database)| (name, database, adopted.remove(name).unwrap_or_default(), blocked.remove(&Subject::Database(name.to_owned())))).collect::<Vec<_>>();
        let settling = stream::iter(targets).map(async |(name, database, adopted, refusal)| {
            let mut changes = Vec::new();
            let applying = async {
                refusal.map_or(Ok(()), Err)?;
                self.prepare_database(name, database).await?;
                changes.extend(database.renews_sessions().then(|| PoolerChanges::database(name)));
                let (changed, failed) = self.apply_roles(&adopted).await;
                changes.extend(changed);
                PostgresError::all(failed.into_iter().map(|(_, failure)| failure))?;
                for LoginPlan { login, principal, connections, .. } in plan.logins.values().filter(|plan| plan.login.database == name && matches!(plan.principal, Principal::Assumed(_))) {
                    changes.push(self.configure_login(login, *principal, Some(*connections)).await?);
                }
                before_schema(name).await?;
                Ok::<_, E>(self.apply_declaration(name, database, plan.spec, &|progress| report(name, progress)).await?)
            };
            let result = Box::pin(applying).await;
            settled(name, result).await;
            changes.into_iter().collect::<PoolerChanges>()
        });
        let changed_databases = settling.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await;

        let clients = plan.logins.iter().filter(|(_, plan)| matches!(plan.principal, Principal::Inherited(_)));
        let granting = stream::iter(clients).then(async |(user, plan)| self.grant_login(plan).await.map_err(|failure| (Subject::Role((*user).to_owned()), failure)));
        let retiring = stream::iter(plan.retired_logins.values().flatten()).then(async |user| self.remove_login(user).await.map_err(|failure| (Subject::Role((*user).to_owned()), failure)));
        let (changed_logins, failed_logins): (Vec<_>, Vec<_>) = granting.chain(retiring).collect::<Vec<_>>().await.into_iter().partition_result();
        Applied {
            poolers: changed_roles.into_iter().chain(changed_databases).chain(changed_logins).collect(),
            failures: blocked.into_iter().chain(failed_logins).map(|(subject, failure)| (subject, failure.into())).collect(),
        }
    }

    // --- [ROLES]

    async fn apply_roles<'plan>(&self, roles: &[(&'plan str, &'plan Vec<RoleChange<'plan>>)]) -> (Vec<PoolerChanges>, Vec<(&'plan str, PostgresError)>) {
        if roles.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let (mut pending, mut changed, mut failed) = (roles.iter(), Vec::new(), Vec::new());
        let changing = self.with_cluster(self.administrator.database, None, async |connection| {
            for &(role, changes) in pending.by_ref() {
                let applying = async {
                    for change in changes {
                        changed.push(self.change_role(connection, role, change).await?);
                    }
                    Ok::<_, PostgresError>(())
                };
                if let Err(failure) = applying.await {
                    failed.push((role, failure.with_session_context(self.administrator.user, self.administrator.database)));
                    connection.ping().await?;
                }
            }
            Ok(())
        });
        let lost = changing.await.err();
        let unopened = lost.filter(|_| failed.is_empty()).and_then(|failure| Some((pending.next()?.0, failure)));
        let unreached = |role: &str| PostgresError::refused(format_args!("role `{role}`"), "was not reached, as the session that changes roles failed before");
        failed.extend(unopened);
        failed.extend(pending.map(|&(role, _)| (role, unreached(role))));
        (changed, failed)
    }

    async fn grant_login(&self, LoginPlan { login, principal, connections, changes }: &LoginPlan<'_>) -> Result<PoolerChanges, PostgresError> {
        for change in changes {
            match change {
                LoginChange::GrantGroup(roles) => self.prepare_group(login.database, roles, principal.role()).await?,
                LoginChange::Role(_) | LoginChange::GrantPrincipal | LoginChange::CopySettings => (),
            }
        }
        self.configure_login(login, *principal, Some(*connections)).await
    }

    // --- [DATABASES]

    async fn prepare_database(&self, name: &str, plan: &DatabasePlan<'_>) -> Result<(), PostgresError> {
        if let Some(creation) = &plan.creation {
            self.with_cluster(self.administrator.database, None, async |connection| self.create_database(connection, name, creation).await).await?;
        }
        let renews_sessions = plan.renews_sessions();
        if plan.changes == DatabaseChanges::default() && !renews_sessions {
            return Ok(());
        }
        let DatabaseChanges { owner, outdated_collation, missing_wal_positions, extensions, privileges, settings, temp_file_limit } = &plan.changes;
        let changing = self.with_cluster(name, None, async |connection| {
            if let Some(owner) = owner {
                self.transfer_database(connection, name, owner, privileges.as_ref()).await?;
            }
            if *outdated_collation {
                refresh_collations(connection, name).await?;
            }
            if self.hosting.is_superuser() && (*missing_wal_positions || plan.creation.is_some()) {
                replication::install(connection).await?;
            }
            if let Some(ExtensionUpdate { extensions, library_paths }) = extensions {
                self.update_extensions(connection, name, extensions, library_paths).await?;
            }
            if let Some(Grant { roles, former_owners }) = privileges {
                let scope = former_owners.as_ref().map_or(PrivilegeScope::Managed, |_| PrivilegeScope::Adopted);
                self.grant_privileges(connection, name, roles, scope).await?;
            }
            let mut transaction = connection.begin().await?;
            if let Some(settings) = settings {
                settings.apply(&mut transaction, name).await?;
            }
            if let Some(change) = temp_file_limit {
                change.apply(&mut transaction, name).await?;
            }
            if renews_sessions {
                OwnershipComment::update(&mut transaction, name, self.owner, |comment| OwnershipComment { settings_pending: true, ..comment }).await?;
            }
            Ok(transaction.commit().await?)
        });
        changing.await
    }

    async fn transfer_database(&self, connection: &mut PgConnection, name: &str, owner: &str, privileges: Option<&Grant<'_>>) -> Result<(), PostgresError> {
        let former = database_owner(&mut *connection).await?;
        roles::assume(&mut *connection, &[owner, &former]).await?;
        let record = OwnershipComment::read_claimable(&mut *connection, name, self.owner).await?;
        let adopting = privileges.and_then(|grant| grant.former_owners.as_ref());
        let claimed = adopting.map(|_| OwnershipComment { owner: Some(self.owner.to_owned()), adopted_from: record.adopted_from.clone().or(Some(former)), ..record }.statement("DATABASE", name));
        let transferred = format!("ALTER DATABASE {} OWNER TO {}", identifier(name), identifier(owner));
        Ok(execute(connection, iter::once(transferred).chain(claimed).join("; ")).await?)
    }

    async fn create_database(&self, connection: &mut PgConnection, name: &str, creation: &Creation<'_>) -> Result<(), PostgresError> {
        match creation {
            Creation::New { owner } => {
                roles::assume(&mut *connection, &[owner]).await?;
                execute(&mut *connection, lock_names([name])).await?;
                Ok(execute(connection, format!("CREATE DATABASE {} OWNER {}", identifier(name), identifier(owner))).await?)
            }
            Creation::Copy { template, roles, declares_schema } => self.copy_database(connection, (template, name), roles, *declares_schema).await,
        }
    }

    async fn apply_declaration(&self, name: &str, plan: &DatabasePlan<'_>, spec: &ServerSpec<'_>, report: &(dyn Fn(Progress<'_>) + Sync)) -> Result<(), PostgresError> {
        let declared = plan.schema.as_ref().zip(spec.manager(name));
        if let Some((schema, manager)) = declared {
            let owner = manager.roles.owner.as_str();
            let password = spec.password(owner).ok_or_else(|| PostgresError::refused(format_args!("role `{owner}`"), "has no recorded password"))?;
            Box::pin(self.settle_schema(schema, None, password, report)).await?;
        }
        let managed = declared.map(|(_, manager)| (manager.roles, PrivilegeScope::Managed));
        let grants = managed.into_iter().chain(plan.readers.iter().map(|&roles| (roles, PrivilegeScope::Access))).collect::<Vec<_>>();
        if grants.is_empty() {
            return Ok(());
        }
        let granting = self.with_cluster(name, None, async |connection| {
            for (roles, scope) in grants {
                self.reconcile_privileges(connection, roles, scope).await?;
            }
            Ok(())
        });
        granting.await
    }

    // --- [POOLERS]

    pub async fn narrow(&self, plan: &ServerPlan<'_>) -> Result<(), PostgresError> { self.divide_pooler(plan, |current, desired| current.narrowed(&desired)).await }

    pub async fn limit(&self, plan: &ServerPlan<'_>) -> Result<(), PostgresError> {
        self.divide_pooler(plan, |current, desired| PoolerLimits { clients: desired.clients, users: current.users.into_iter().chain(desired.users).collect() }).await
    }

    async fn divide_pooler(&self, plan: &ServerPlan<'_>, change: impl FnOnce(PoolerLimits, PoolerLimits) -> PoolerLimits) -> Result<(), PostgresError> {
        let databases = plan.spec.databases.iter().map(|database| database.roles.writer.as_str());
        let consumers = databases.chain(plan.spec.clients.iter().map(|client| client.login.user)).chain(plan.spec.logins.iter().map(|login| login.role)).collect();
        let Some(desired) = plan.limits.poolers(&BTreeMap::from([((), consumers)])).remove(&()) else { return Ok(()) };
        self.limit_pooler(|current| change(current, desired)).await
    }

    pub async fn follow(&self, changes: PoolerChanges) -> Result<(), PostgresError> {
        let mut renewed = BTreeSet::new();
        for database in &changes.databases {
            renewed.extend(self.reconnect_pooler(Some(database), self.drain).await?.then(|| database.clone()));
        }
        for (user, login) in &changes.logins {
            match login {
                PooledLogin::Disconnected { .. } | PooledLogin::Removed => self.disconnect_clients(user, self.drain).await?,
                PooledLogin::Admitted { .. } | PooledLogin::Reset { .. } => (),
            }
        }
        if changes.logins.values().any(|login| matches!(login, PooledLogin::Admitted { .. } | PooledLogin::Removed)) {
            let followed = |limits: PoolerLimits| {
                changes.logins.iter().fold(limits, |limits, (user, login)| match login {
                    PooledLogin::Admitted { principal, .. } => match limits.users.get(principal).copied() {
                        Some(shared) => limits.with(user, Some(shared)),
                        None => limits,
                    },
                    PooledLogin::Removed => limits.with(user, None),
                    PooledLogin::Reset { .. } | PooledLogin::Disconnected { .. } => limits,
                })
            };
            self.limit_pooler(followed).await?;
        }
        let logins = if renewed == changes.databases { changes.logins } else { BTreeMap::new() };
        self.confirm_renewal(PoolerChanges { databases: renewed, logins }).await
    }

    // --- [REMOVAL]

    pub async fn drop_databases(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        const HELD_ELSEWHERE: &str = "
            SELECT coalesce(datname::text, current_database()), array_agg(DISTINCT rolname::text),
                   string_agg(DISTINCT format('%I owns %s', rolname, CASE dbid WHEN 0 THEN pg_describe_object(classid, objid, 0) ELSE format('objects in database %I', datname) END), ', ')
                       FILTER (WHERE deptype = 'o' AND classid NOT IN ('pg_catalog.pg_default_acl'::regclass, 'pg_catalog.pg_user_mapping'::regclass))
            FROM pg_catalog.pg_shdepend JOIN pg_catalog.pg_roles role ON refclassid = 'pg_catalog.pg_authid'::regclass AND refobjid = role.oid LEFT JOIN pg_catalog.pg_database d ON d.oid = dbid
            WHERE rolname = ANY($1) AND (datname = ANY($2)) IS NOT TRUE
              AND NOT (classid = 'pg_catalog.pg_database'::regclass AND objid IN (SELECT oid FROM pg_catalog.pg_database WHERE datname = ANY($2))) GROUP BY 1";
        let databases = spec.known_databases().collect::<Vec<_>>();
        let issued = spec.issued_logins().filter(|(login, _)| databases.contains(&login.database)).map(|(login, _)| login.user);
        let roles = spec.known_roles().chain(issued).unique().collect::<Vec<_>>();
        let subject = format!("database `{}`", databases.join("`, `"));
        let dropping = self.with_cluster(self.administrator.database, None, async |connection| {
            execute(&mut *connection, lock_names(databases.iter().chain(&roles).copied())).await?;
            let cluster = self.catalog(&mut *connection, &databases, &roles).await?;
            let (owned, unmarked): (Vec<_>, Vec<_>) = cluster.roles.iter().partition_map(|(role, entry)| match entry.claim(self.owner) {
                Claim::Own => Either::Left(role.as_str()),
                Claim::Nobody | Claim::Another => Either::Right(role.as_str()),
            });
            let is_used = |role: &str| spec.known().any(|(name, names)| cluster.databases.get(name).is_some_and(|entry| entry.owner == role || names.runtime().contains(&role)));
            let withheld = unmarked.into_iter().filter(|role| is_used(role)).map(|role| unowned("role", role));
            let foreign = spec.known().filter(|(name, names)| cluster.is_foreign(name, names, self.owner, Acquisition::Create)).map(|(name, _)| unowned("database", name));
            PostgresError::all(withheld.chain(foreign))?;
            let elsewhere = async |session: &mut PgConnection| sqlx::query_as::<_, (String, Vec<String>, Option<String>)>(HELD_ELSEWHERE).bind(&owned).bind(&databases).fetch_all(session).await;
            let unless = |obstacles: String| obstacles.is_empty().ok_or_else(|| PostgresError::refused(&subject, format_args!("cannot be dropped with its roles, as {obstacles}")));
            let granted = elsewhere(&mut *connection).await?;
            unless(granted.iter().filter_map(|(.., objects)| objects.as_deref()).join(", "))?;
            roles::assume(&mut *connection, &owned).await?;
            for (other, holders, _) in &granted {
                let revoked = holders.iter().map(|role| format!("DROP OWNED BY {}", identifier(role))).join("; ");
                self.with_cluster(other, None, async |session| Ok(execute(session, revoked).await?)).await?;
            }
            unless(elsewhere(&mut *connection).await?.iter().map(|(other, holders, _)| format!("{} hold privileges in database {other}", holders.iter().format(", "))).join(", "))?;
            for database in cluster.databases.keys() {
                execute(&mut *connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?;
            }
            Ok(execute(connection, owned.iter().map(|role| format!("DROP ROLE IF EXISTS {}", identifier(role))).join("; ")).await?)
        });
        dropping.await
    }
}

impl TempFileChange<'_> {
    async fn apply(&self, connection: &mut PgConnection, database: &str) -> Result<(), sqlx::Error> {
        const LIMITING: &str = "SELECT string_agg(format('ALTER ROLE %I IN DATABASE %I %s', rolname, $2, $3), '; ') FROM pg_catalog.pg_roles WHERE rolname::text = ANY($1) HAVING count(*) > 0";
        let limit = self.kibibytes.map_or_else(|| "RESET temp_file_limit".to_owned(), |limit| format!("SET temp_file_limit = {limit}"));
        let changes = sqlx::query_scalar::<_, String>(LIMITING).bind(self.roles.as_slice()).bind(database).bind(limit).fetch_optional(&mut *connection).await?;
        execute(connection, format!("{LOCAL_COMMIT}; {}", changes.unwrap_or_default())).await
    }
}
