use core::mem;
use std::collections::BTreeMap;

use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools, chain};
use serde_json::json;
use sqlx::{Connection, PgConnection};

use super::observation::{attributed, by_subject};
use super::{Acquisition, Claim, DatabaseChange, DatabasePlan, LoginPlan, Refusal, ServerPlan, ServerSpec, Subject, Tenancy};
use crate::errors::PostgresError;
use crate::maintenance::refresh_collations;
use crate::ownership::{database_owner, lock_names, unowned};
use crate::pgbouncer::{Pooler, PoolerLimits};
use crate::replication;
use crate::roles::{self, OpenTransactions, PoolerChanges, RoleChange, privileges::PrivilegeScope};
use crate::schema::execution::Progress;
use crate::server::{LOCAL_COMMIT, Server, execute, execute_formatted, identifier, poll};

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use = "Poolers keep former sessions and logins until `poolers` reaches them, and `failures` names what the plan left undone"]
#[derive(Debug)]
pub struct Applied<E = PostgresError> {
    pub poolers: PoolerChanges,
    pub failures: BTreeMap<Subject, E>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    // --- [RECONCILIATION]

    pub async fn reconcile(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        let mut plan = self.plan(spec, self.observe(spec).await?).await;
        let refused = mem::take(&mut plan.refused);
        let Applied { poolers, failures } = self.apply(&plan).await;
        PostgresError::all(refused.into_values().chain(failures.into_values()))?;
        self.follow(poolers).await
    }

    pub async fn apply(&self, plan: &ServerPlan<'_>) -> Applied { self.apply_with(plan, async |_| Ok(()), |_, _| (), async |_, applied| applied).await }

    pub async fn apply_with<E: From<PostgresError>>(
        &self,
        plan: &ServerPlan<'_>,
        before_schema: impl AsyncFn(&str) -> Result<(), E>,
        report: impl Fn(&str, Progress<'_>) + Sync,
        conclude: impl AsyncFn(&str, Result<(), E>) -> Result<(), E>,
    ) -> Applied<E> {
        let desired = plan.limits.pooler(|_| true);
        let pooler = self.pooler();
        let limit = async |change: &(dyn Fn(PoolerLimits) -> PoolerLimits + Sync)| match &pooler {
            Some(pooler) => Box::pin(pooler.change_limits(&BTreeMap::new(), change)).await.map(drop),
            None => Ok(()),
        };
        let narrowed = limit(&|live| live.narrowed(&desired)).await;
        let lowers_limits = narrowed.is_ok();
        let roles = |adopter: Option<&str>| {
            let roles = plan.roles.iter().filter(|(role, _)| plan.adopter(role) == adopter);
            roles.map(|(&role, changes)| (role, plan.permitted(role, changes, lowers_limits))).collect::<Vec<_>>()
        };
        let (changed_roles, failed_roles) = self.change_roles(&roles(None)).await;
        let blocked = failed_roles.into_iter().flat_map(|(role, failure)| {
            let users = plan.tenancy.users(role).into_iter().filter(|database| !plan.retires(role) && plan.databases.contains_key(database)).collect();
            attributed(role, failure, &users)
        });
        let mut blocked = by_subject(blocked);

        let targets = plan.databases.iter().map(|(&name, database)| (name, database, blocked.remove(&Subject::Database(name.to_owned())))).collect::<Vec<_>>();
        let settling = stream::iter(targets).map(async |(name, database, refusal)| {
            let (mut changes, mut unended) = (Vec::new(), Vec::new());
            let applying = async {
                refusal.map_or(Ok(()), Err)?;
                self.prepare_database(name, database).await?;
                changes.extend(database.renews_sessions().then(|| PoolerChanges::database(name)));
                let (changed, failed) = self.change_roles(&roles(Some(name))).await;
                changes.extend(changed);
                let (retired, needed): (Vec<_>, Vec<_>) = failed.into_iter().partition(|(role, _)| plan.retires(role));
                unended.extend(retired.into_iter().map(|(role, failure)| (Subject::Role(role.to_owned()), failure.into())));
                PostgresError::all(needed.into_iter().map(|(_, failure)| failure))?;
                for login in plan.logins.values().filter(|plan| plan.login.database == name && plan.is_own()) {
                    changes.push(self.change_login(plan, login, lowers_limits).await?);
                }
                before_schema(name).await?;
                Ok::<_, E>(self.apply_declaration(name, plan, database, &|progress| report(name, progress)).await?)
            };
            let applied = Box::pin(applying).await;
            let failure = conclude(name, applied).await.err().map(|failure| (Subject::Database(name.to_owned()), failure));
            (changes.into_iter().collect::<PoolerChanges>(), unended.into_iter().chain(failure))
        });
        let (changed_databases, failed_databases): (Vec<_>, Vec<_>) = settling.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().unzip();

        let others = stream::iter(plan.logins.values().filter(|plan| !plan.is_own()));
        let changing = others.then(async |login| self.change_login(plan, login, lowers_limits).await.map_err(|failure| (Subject::Role(login.login.user.to_owned()), failure)));
        let (changed_logins, failed_logins): (Vec<_>, Vec<_>) = changing.collect::<Vec<_>>().await.into_iter().partition_result();
        let limited = limit(&|live| PoolerLimits { clients: desired.clients, users: live.users.into_iter().chain(desired.users.clone()).collect() }).await;
        let unlimited = limited.and(narrowed).err().map(|failure| (Subject::Pooler, failure));
        let failures = chain!(blocked, failed_logins, unlimited).map(|(subject, failure)| (subject, failure.into()));
        Applied { poolers: chain!(changed_roles, changed_databases, changed_logins).collect(), failures: failures.chain(failed_databases.into_iter().flatten()).collect() }
    }

    // --- [ROLES]

    async fn change_roles<'plan>(&self, roles: &[(&'plan str, Vec<&RoleChange<'_>>)]) -> (Vec<PoolerChanges>, Vec<(&'plan str, PostgresError)>) {
        let Some((first, _)) = roles.first() else { return (Vec::new(), Vec::new()) };
        let changing = self.with_cluster(self.administrator.database, async |connection| {
            let mut outcomes = Vec::new();
            for (role, changes) in roles {
                let changed = self.change_role(&mut *connection, role, changes, None).await;
                outcomes.push(changed.map_err(|failure| (*role, failure.with_session_context(self.administrator.user, self.administrator.database))));
            }
            Ok(outcomes)
        });
        changing.await.unwrap_or_else(|failure| vec![Err((*first, failure))]).into_iter().partition_result()
    }

    async fn change_login(&self, plan: &ServerPlan<'_>, planned: &LoginPlan<'_>, lowers_limits: bool) -> Result<PoolerChanges, PostgresError> {
        let LoginPlan { login, changes } = planned;
        if planned.is_removed() {
            return self.remove_login(login.user, OpenTransactions::Await).await;
        }
        if let Some(RoleChange::GrantGroup(roles)) = changes.first() {
            self.prepare_group(login.database, roles, login.principal.role()).await?;
        }
        let permitted = plan.permitted(login.user, changes, lowers_limits);
        self.with_cluster(self.administrator.database, async |connection| self.change_role(connection, login.user, &permitted, Some(login)).await).await
    }

    // --- [DATABASES]

    async fn prepare_database(&self, name: &str, plan: &DatabasePlan<'_>) -> Result<(), PostgresError> {
        let (creation, changes) = plan.changes.split_at(plan.changes.partition_point(DatabaseChange::creates));
        for change in creation {
            self.with_cluster(self.administrator.database, async |connection| self.change_database(connection, name, change).await).await?;
        }
        let renews_sessions = plan.renews_sessions();
        if changes.is_empty() && !renews_sessions {
            return Ok(());
        }
        let (objects, settings) = changes.split_at(changes.partition_point(|change| !change.alters_sessions()));
        let changing = self.with_cluster(name, async |connection| {
            for change in objects {
                self.change_database(connection, name, change).await?;
            }
            let mut transaction = connection.begin().await?;
            for change in settings {
                self.change_database(&mut transaction, name, change).await?;
            }
            if renews_sessions {
                self.mark(&mut transaction, &[name], &[], &json!({ "owner": self.owner, "settings_pending": true })).await?;
            }
            Ok(transaction.commit().await?)
        });
        changing.await
    }

    async fn change_database(&self, connection: &mut PgConnection, name: &str, change: &DatabaseChange<'_>) -> Result<(), PostgresError> {
        const LIMITING: &str = "SELECT string_agg(format('ALTER ROLE %I IN DATABASE %I %s', rolname, $2, $3), '; ') FROM pg_catalog.pg_roles WHERE rolname::text = ANY($1) HAVING count(*) > 0";
        match change {
            DatabaseChange::Create { owner } => {
                roles::assume(&mut *connection, &[owner]).await?;
                execute(&mut *connection, lock_names([name])).await?;
                execute(connection, format!("CREATE DATABASE {} OWNER {}", identifier(name), identifier(owner))).await?;
                if self.hosting.is_superuser() { self.with_cluster(name, async |session| replication::install(session).await).await } else { Ok(()) }
            }
            DatabaseChange::Copy { template, roles, declares_schema } => self.copy_database(connection, (template, name), roles, *declares_schema).await,
            DatabaseChange::Transfer { owner, adopted_from } => {
                let former = database_owner(&mut *connection).await?;
                roles::assume(&mut *connection, &[owner, &former]).await?;
                let mut transaction = connection.begin().await?;
                execute(&mut transaction, format!("ALTER DATABASE {} OWNER TO {}", identifier(name), identifier(owner))).await?;
                if let Some(former) = adopted_from {
                    self.mark(&mut transaction, &[name], &[], &json!({ "owner": self.owner, "adopted_from": former })).await?;
                }
                Ok(transaction.commit().await?)
            }
            DatabaseChange::RefreshCollations => refresh_collations(connection, name).await,
            DatabaseChange::InstallWalPositions => replication::install(connection).await,
            DatabaseChange::UpdateExtensions { extensions, library_paths } => self.update_extensions(connection, name, extensions, library_paths).await,
            DatabaseChange::Grant { roles, groups, former_owners } => {
                let scope = former_owners.as_ref().map_or(PrivilegeScope::Managed, |_| PrivilegeScope::Adopted);
                self.grant_privileges(connection, name, roles, groups, scope).await
            }
            DatabaseChange::Configure(settings) => settings.apply(connection, name).await,
            DatabaseChange::LimitTempFiles { roles, kibibytes } => {
                let limit = kibibytes.map_or_else(|| "RESET temp_file_limit".to_owned(), |limit| format!("SET temp_file_limit = {limit}"));
                execute(&mut *connection, LOCAL_COMMIT.to_owned()).await?;
                Ok(execute_formatted(connection, sqlx::query_scalar(LIMITING).bind(roles.as_slice()).bind(name).bind(limit)).await?)
            }
        }
    }

    async fn apply_declaration(&self, name: &str, server: &ServerPlan<'_>, plan: &DatabasePlan<'_>, report: &(dyn Fn(Progress<'_>) + Sync)) -> Result<(), PostgresError> {
        let declared = plan.schema.as_ref().zip(server.tenancy.databases.get(name).and_then(|tenants| tenants.manager));
        if let Some((schema, manager)) = declared {
            let owner = manager.roles.owner.as_str();
            let password = server.credentials.get(owner).ok_or_else(|| Refusal::MissingPassword { role: owner.to_owned() }.of(Subject::Database(name.to_owned())))?;
            Box::pin(self.settle_schema(schema, None, password, report)).await?;
        }
        let managed = declared.map(|(_, manager)| (manager.roles, PrivilegeScope::Managed));
        let grants = managed.into_iter().chain(plan.readers.iter().map(|&roles| (roles, PrivilegeScope::Access))).collect::<Vec<_>>();
        if grants.is_empty() {
            return Ok(());
        }
        let granting = self.with_cluster(name, async |connection| {
            for (roles, scope) in grants {
                self.reconcile_privileges(connection, roles, &server.observed.groups(roles), scope).await?;
            }
            Ok(())
        });
        granting.await
    }

    // --- [POOLERS]

    pub async fn follow(&self, changes: PoolerChanges) -> Result<(), PostgresError> { Box::pin(Pooler::follow_all(self.pooler().as_slice(), self, changes, self.drain)).await.map(drop) }

    // --- [REMOVAL]

    pub async fn drop_databases(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        const HELD_ELSEWHERE: &str = "
            SELECT coalesce(datname::text, current_database()), array_agg(DISTINCT rolname::text),
                   string_agg(DISTINCT format('%I owns %s', rolname, CASE dbid WHEN 0 THEN pg_describe_object(classid, objid, 0) ELSE format('objects in database %I', datname) END), ', ')
                       FILTER (WHERE deptype = 'o' AND classid NOT IN ('pg_catalog.pg_default_acl'::regclass, 'pg_catalog.pg_user_mapping'::regclass))
            FROM pg_catalog.pg_shdepend JOIN pg_catalog.pg_roles role ON refclassid = 'pg_catalog.pg_authid'::regclass AND refobjid = role.oid LEFT JOIN pg_catalog.pg_database d ON d.oid = dbid
            WHERE rolname = ANY($1) AND (datname = ANY($2)) IS NOT TRUE
              AND NOT (classid = 'pg_catalog.pg_database'::regclass AND objid IN (SELECT oid FROM pg_catalog.pg_database WHERE datname = ANY($2))) GROUP BY 1";
        const ENDABLE: &str = "
            SELECT current_setting('is_superuser')::bool OR NOT EXISTS (
                SELECT FROM pg_catalog.pg_stat_activity JOIN pg_catalog.pg_roles holder ON holder.oid = usesysid
                WHERE datname = $1 AND (rolsuper OR NOT pg_has_role(usesysid, 'USAGE') AND NOT pg_has_role('pg_signal_backend', 'USAGE')))";
        let tenancy = Tenancy::new(spec);
        let databases = tenancy.databases.keys().copied().collect::<Vec<_>>();
        let issued = spec.issued_logins().filter(|login| tenancy.databases.contains_key(login.database)).map(|login| login.user);
        let roles = tenancy.roles.keys().copied().chain(issued).unique().collect::<Vec<_>>();
        let subject = format!("database `{}`", databases.join("`, `"));
        let dropping = self.with_cluster(self.administrator.database, async |connection| {
            execute(&mut *connection, lock_names(databases.iter().chain(&roles).copied())).await?;
            let cluster = self.catalog(&mut *connection, &databases, &roles, &[]).await?;
            let (owned, unmarked): (Vec<_>, Vec<_>) = cluster.roles.iter().partition_map(|(role, entry)| match entry.claim {
                Claim::Own => Either::Left(role.as_str()),
                Claim::Nobody | Claim::Another => Either::Right(role.as_str()),
            });
            let is_used = |role: &str| spec.known().any(|(name, names)| cluster.databases.get(name).is_some_and(|entry| entry.owner == role || names.runtime().contains(&role)));
            let withheld = unmarked.into_iter().filter(|role| is_used(role)).map(|role| unowned("role", role));
            let foreign = spec.known().filter(|(name, names)| cluster.is_foreign(name, names, Acquisition::Create)).map(|(name, _)| unowned("database", name));
            PostgresError::all(withheld.chain(foreign))?;
            let elsewhere = async |session: &mut PgConnection| sqlx::query_as::<_, (String, Vec<String>, Option<String>)>(HELD_ELSEWHERE).bind(&owned).bind(&databases).fetch_all(session).await;
            let unless = |obstacles: String| obstacles.is_empty().ok_or_else(|| PostgresError::refused(&subject, format_args!("cannot be dropped with its roles, as {obstacles}")));
            let granted = elsewhere(&mut *connection).await?;
            unless(granted.iter().filter_map(|(.., objects)| objects.as_deref()).join(", "))?;
            roles::assume(&mut *connection, &owned).await?;
            for (other, holders, _) in &granted {
                let revoked = holders.iter().map(|role| format!("DROP OWNED BY {}", identifier(role))).join("; ");
                self.with_cluster(other, async |session| Ok(execute(session, revoked).await?)).await?;
            }
            unless(elsewhere(&mut *connection).await?.iter().map(|(other, holders, _)| format!("{} hold privileges in database {other}", holders.iter().format(", "))).join(", "))?;
            for database in cluster.databases.keys() {
                let vacated = poll(self.drain, async || Ok(sqlx::query_scalar::<_, bool>(ENDABLE).bind(database).fetch_one(&mut *connection).await?.ok_or(())));
                vacated.await?.map_err(|_| PostgresError::refused(format_args!("database `{database}`"), "stays, as a role whose sessions this administrator cannot end is still connected to it"))?;
                execute(&mut *connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?;
            }
            Ok(execute(connection, owned.iter().map(|role| format!("DROP ROLE IF EXISTS {}", identifier(role))).join("; ")).await?)
        });
        dropping.await
    }
}
