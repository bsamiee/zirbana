use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use secrecy::SecretString;
use sqlx::{Connection, PgConnection};

use super::observation::{blamed, by_database};
use super::{Acquisition, Claim, DatabaseChange, ServerPlan, ServerSpec, settings};
use crate::errors::PostgresError;
use crate::extensions;
use crate::maintenance::refresh_collations;
use crate::ownership::{ClusterCatalog, OwnershipComment, lock_names, unowned};
use crate::roles::{self, IssuedLogin, RoleChange, privileges::PrivilegeScope};
use crate::server::{Server, execute, execute_formatted, identifier};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    // --- [RECONCILIATION]

    pub async fn reconcile(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        let (observed, unread) = self.observe(spec).await?;
        let (plan, refused) = self.plan(spec, &observed, unread).await;
        PostgresError::all(refused.into_values().chain(self.apply_all(spec, &plan).await))
    }

    pub(super) async fn apply_all(&self, spec: &ServerSpec<'_>, plan: &ServerPlan) -> Vec<PostgresError> {
        let failed = Mutex::new(Vec::new());
        let settled = async |_: &str, result: Result<(), PostgresError>| failed.lock().extend(result.err());
        let left = self.apply(spec, plan, async |_, _| Ok(()), settled).await;
        failed.into_inner().into_iter().chain(left).collect()
    }

    pub async fn apply<E: From<PostgresError>>(
        &self,
        spec: &ServerSpec<'_>,
        plan: &ServerPlan,
        before_schema: impl AsyncFn(&str, &(dyn Fn(&str) -> bool + Sync)) -> Result<(), E>,
        settled: impl AsyncFn(&str, Result<(), E>),
    ) -> Vec<E> {
        let password = |role: &str| spec.credentials.get(role).copied().ok_or_else(|| PostgresError::refused(format_args!("role `{role}`"), "has no recorded password"));
        let limiting = OptionFuture::from(plan.pooler_limits.as_ref().map(|limits| self.limit_pooler(move |_| limits.clone())));
        let (unprepared, limited) = if plan.roles.is_empty() && self.system.is_none() {
            (Vec::new(), limiting.await)
        } else {
            let preparing = self.with_cluster(self.administrator.database, None, async |connection| Ok(tokio::join!(self.apply_roles(connection, &plan.roles, &password), limiting)));
            match Box::pin(preparing).await {
                Ok(prepared) => prepared,
                Err(failure) => {
                    for database in plan.databases.keys() {
                        settled(database, Err(PostgresError::refused(database, &failure).into())).await;
                    }
                    return vec![failure.into()];
                }
            }
        };
        let is_retired = |role: &str| plan.roles.get(role).is_some_and(|steps| steps.contains(&RoleChange::Disable));
        let unready = unprepared.iter().map(|(role, _)| *role).filter(|role| !is_retired(role)).collect::<BTreeSet<_>>();
        let is_ready = |role: &str| !unready.contains(role);

        let (blocked, unclaimed): (Vec<_>, Vec<_>) = unprepared
            .into_iter()
            .map(|(role, failure)| {
                let users = plan.databases.iter().filter(|(_, steps)| !is_ready(role) && steps.iter().any(|change| change.requires(role)));
                blamed(role, failure, users.map(|(database, _)| database.as_str()))
            })
            .partition_result();
        let mut blocked = by_database(blocked.into_iter().flatten());
        let targets = plan.databases.iter().map(|(database, steps)| (database.as_str(), steps.as_slice(), blocked.remove(database)));
        let settling = stream::iter(targets).map(async |(database, steps, refusal)| {
            let applied = async {
                refusal.map_or(Ok(()), Err)?;
                let (preparing, finishing) = steps.split_at(steps.iter().position(|change| matches!(change, DatabaseChange::ApplySchema(_))).unwrap_or(steps.len()));
                self.apply_target(database, preparing).await?;
                for login in spec.served_logins().filter(|login| login.database == database && is_ready(login.principal)) {
                    self.configure_login(login, None).await?;
                }
                before_schema(database, &is_ready).await?;
                if let [DatabaseChange::ApplySchema(schema), access @ ..] = finishing {
                    self.apply_schema(database, schema, password(&schema.roles.owner)?).await?;
                    self.apply_target(database, access).await?;
                }
                Ok::<_, E>(())
            };
            let applied = applied.await;
            settled(database, applied).await;
        });
        settling.buffer_unordered(self.concurrency.get()).collect::<()>().await;
        let own = spec.issued.iter().filter(|login| is_ready(login.principal)).filter_map(|login| Some((login, *plan.logins.get(login.user)?)));
        let granting = stream::iter(own).filter_map(async |(login, connections)| self.grant_login(spec, login, connections).await.err());
        let retiring = stream::iter(plan.retired_logins.values().flatten()).filter_map(async |user| self.remove_login(user).await.err());
        let left = granting.chain(retiring).collect::<Vec<_>>().await;
        unclaimed.into_iter().chain(limited.and_then(Result::err)).chain(left).map(E::from).collect()
    }

    async fn grant_login(&self, spec: &ServerSpec<'_>, login: &IssuedLogin<'_>, connections: Option<i32>) -> Result<(), PostgresError> {
        let unserved = || PostgresError::refused(format_args!("login `{}`", login.user), "gets no connection where the server divides them among its databases and logins");
        let connections = connections.ok_or_else(unserved)?;
        if let Some(roles) = spec.roles_with(login.principal).filter(|roles| roles.editor == login.principal) {
            self.prepare_editor(login.database, roles).await?;
        }
        self.configure_login(login, Some(connections)).await
    }

    async fn apply_roles<'plan, 'credentials>(
        &self,
        connection: &mut PgConnection,
        roles: &'plan BTreeMap<String, Vec<RoleChange>>,
        password: &(impl Fn(&str) -> Result<&'credentials SecretString, PostgresError> + Sync),
    ) -> Vec<(&'plan str, PostgresError)> {
        let (mut pending, mut failed) = (roles.iter(), Vec::new());
        for (role, steps) in pending.by_ref() {
            let applied = async {
                for change in steps {
                    self.change_role(connection, role, change, password).await?;
                }
                Ok::<_, PostgresError>(())
            };
            if let Err(failure) = applied.await {
                failed.push((role.as_str(), failure.with_session_context(self.administrator.user, self.administrator.database)));
                if connection.ping().await.is_err() {
                    break;
                }
            }
        }
        let unreached = |role: &str| PostgresError::refused(format_args!("role `{role}`"), "was not reached, as the session that changes roles failed before");
        failed.extend(pending.map(|(role, _)| (role.as_str(), unreached(role))));
        failed
    }

    async fn apply_target(&self, database: &str, changes: &[DatabaseChange]) -> Result<(), PostgresError> {
        for steps in changes.chunk_by(|before, _| !matches!(before, DatabaseChange::Create { .. } | DatabaseChange::Copy { .. })) {
            let within = if matches!(steps, [DatabaseChange::Create { .. } | DatabaseChange::Copy { .. }]) { self.administrator.database } else { database };
            let applying = self.with_cluster(within, None, async |connection| {
                for change in steps {
                    self.change_database(connection, database, change).await?;
                }
                let is_configured = steps.iter().any(|change| matches!(change, DatabaseChange::Configure { .. } | DatabaseChange::SetTempFileLimit { .. }));
                if is_configured && self.reconnect_pooler(Some(within), self.drain).await? {
                    OwnershipComment::update(connection, (within, self.owner), |mark| OwnershipComment { settings_pending: false, ..mark }).await?;
                }
                Ok(())
            });
            applying.await?;
        }
        Ok(())
    }

    async fn change_database(&self, connection: &mut PgConnection, database: &str, change: &DatabaseChange) -> Result<(), PostgresError> {
        match change {
            DatabaseChange::Create { owner } => {
                roles::assume(&mut *connection, &[owner]).await?;
                execute(&mut *connection, lock_names([database])).await?;
                execute(connection, format!("CREATE DATABASE {} OWNER {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::Copy { template, roles, declared_schema } => self.copy_database(connection, (template, database), roles, *declared_schema).await?,
            DatabaseChange::AlterOwner { owner } => {
                let former = sqlx::query_scalar::<_, String>("SELECT pg_get_userbyid(datdba)::text FROM pg_catalog.pg_database WHERE datname = $1").bind(database).fetch_one(&mut *connection).await?;
                roles::assume(connection, &[owner, &former]).await?;
                execute(connection, format!("ALTER DATABASE {} OWNER TO {}", identifier(database), identifier(owner))).await?;
            }
            DatabaseChange::RefreshCollation => refresh_collations(connection, database).await?,
            DatabaseChange::UpdateExtensions { extensions, library_paths } => extensions::apply(connection, (database, self.owner), extensions, library_paths).await?,
            DatabaseChange::GrantPrivileges { roles, declared_schema, adopts } => self.grant_privileges(connection, database, roles, (*declared_schema, *adopts)).await?,
            DatabaseChange::GrantAccess { roles } => self.reconcile_privileges(connection, roles, PrivilegeScope::Access).await?,
            DatabaseChange::Configure { settings } => self.configure(connection, database, async |session| settings::apply(session, database, settings).await).await?,
            DatabaseChange::SetTempFileLimit { roles, kibibytes } => {
                const LIMITING: &str = "SELECT string_agg(format('ALTER ROLE %I IN DATABASE %I %s', rolname, $2, $3), '; ') FROM pg_catalog.pg_roles WHERE rolname::text = ANY($1) HAVING count(*) > 0";
                let limit = kibibytes.map_or_else(|| "RESET temp_file_limit".to_owned(), |limit| format!("SET temp_file_limit = {limit}"));
                let limiting = sqlx::query_scalar(LIMITING).bind(roles).bind(database).bind(limit);
                self.configure(connection, database, async |session| Ok(execute_formatted(session, limiting).await?)).await?;
            }
            DatabaseChange::ApplySchema(_) => (),
        }
        Ok(())
    }

    async fn configure(&self, connection: &mut PgConnection, database: &str, change: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>) -> Result<(), PostgresError> {
        let mut transaction = connection.begin().await?;
        change(&mut transaction).await?;
        OwnershipComment::update(&mut transaction, (database, self.owner), |mark| OwnershipComment { settings_pending: self.hosting.pooler().is_some(), ..mark }).await?;
        Ok(transaction.commit().await?)
    }

    // --- [REMOVAL]

    pub async fn drop_databases(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        const HELD_ELSEWHERE: &str = "
            SELECT coalesce(datname::text, current_database()), array_agg(DISTINCT rolname::text),
                   string_agg(DISTINCT format('%I owns %s', rolname, CASE dbid WHEN 0 THEN pg_describe_object(classid, objid, 0) ELSE format('objects in database %I', datname) END), ', ')
                       FILTER (WHERE deptype = 'o' AND classid NOT IN ('pg_catalog.pg_default_acl'::regclass, 'pg_catalog.pg_user_mapping'::regclass))
            FROM pg_catalog.pg_shdepend JOIN pg_catalog.pg_roles role ON refclassid = 'pg_catalog.pg_authid'::regclass AND refobjid = role.oid LEFT JOIN pg_catalog.pg_database held ON held.oid = dbid
            WHERE rolname = ANY($1) AND (datname = ANY($2)) IS NOT TRUE
              AND NOT (classid = 'pg_catalog.pg_database'::regclass AND objid IN (SELECT oid FROM pg_catalog.pg_database WHERE datname = ANY($2))) GROUP BY 1";
        let databases = spec.known().map(|(name, _)| name).unique().collect::<Vec<_>>();
        let issued = spec.issued.iter().filter(|login| databases.contains(&login.database)).map(|login| login.user);
        let roles = spec.known_roles().chain(issued).unique().collect::<Vec<_>>();
        let subject = format!("database `{}`", databases.join("`, `"));
        let dropping = self.with_cluster(self.administrator.database, None, async |connection| {
            execute(&mut *connection, lock_names(databases.iter().chain(&roles).copied())).await?;
            let cluster = ClusterCatalog::read(&mut *connection, false, (&databases, &roles)).await?;
            let (owned, unmarked): (Vec<_>, Vec<_>) = cluster.roles.iter().partition_map(|(role, held)| match held.claim(self.owner) {
                Claim::Own => Either::Left(role.as_str()),
                Claim::Nobody | Claim::Another => Either::Right(role.as_str()),
            });
            let is_used = |role: &str| spec.known().any(|(name, names)| cluster.databases.get(name).is_some_and(|held| held.owner == role || names.runtime().contains(&role)));
            let withheld = unmarked.into_iter().filter(|role| is_used(role)).map(|role| unowned("role", role));
            let foreign = spec.known().filter(|known| cluster.withholds_database(*known, self.owner, Acquisition::Create)).map(|(name, _)| unowned("database", name));
            PostgresError::all(withheld.chain(foreign))?;
            let elsewhere = async |session: &mut PgConnection| sqlx::query_as::<_, (String, Vec<String>, Option<String>)>(HELD_ELSEWHERE).bind(&owned).bind(&databases).fetch_all(session).await;
            let unless = |held: String| held.is_empty().ok_or_else(|| PostgresError::refused(&subject, format_args!("cannot be dropped with its roles, as {held}")));
            let granted = elsewhere(&mut *connection).await?;
            unless(granted.iter().filter_map(|(.., objects)| objects.as_deref()).join(", "))?;
            roles::assume(&mut *connection, &owned).await?;
            for (other, holders, _) in &granted {
                let revoked = holders.iter().map(|role| format!("DROP OWNED BY {}", identifier(role))).join("; ");
                self.with_cluster(other, None, async |session| Ok(execute(session, revoked).await?)).await?;
            }
            unless(elsewhere(&mut *connection).await?.iter().map(|(other, holders, _)| format!("{} hold privileges in database {other}", holders.iter().format(", "))).join(", "))?;
            for held in cluster.databases.keys() {
                execute(&mut *connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(held))).await?;
            }
            Ok(execute(connection, owned.iter().map(|role| format!("DROP ROLE IF EXISTS {}", identifier(role))).join("; ")).await?)
        });
        dropping.await
    }
}
