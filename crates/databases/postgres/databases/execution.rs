use core::mem;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools, chain};
use serde_json::json;
use sqlx::{Connection, PgConnection};

use super::observation::{attributed, by_subject};
use super::{Claim, DatabaseChange, DatabasePlan, Refusal, RolePlan, ServerPlan, ServerSpec, Stage, Subject, Tenancy};
use crate::errors::PostgresError;
use crate::extensions;
use crate::maintenance::refresh_collations;
use crate::ownership::lock_names;
use crate::pgbouncer::PooledLogin;
use crate::replication;
use crate::roles::{self, RoleChange, RoleRequest};
use crate::schema::changes::{Mode, Step};
use crate::schema::execution::{self, Progress};
use crate::server::{LOCAL_COMMIT, Server, execute, execute_formatted, identifier, poll};

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use = "The schema, its preparation and its grants wait for `change_schema`"]
#[derive(Debug, Clone, Copy)]
pub struct Prepared<'run> {
    pub database: &'run str,
    server: &'run Server<'run>,
    plan: &'run DatabasePlan<'run>,
}

impl Prepared<'_> {
    pub async fn change_schema(&self, report: &(dyn Fn(Progress<'_>) + Sync)) -> Result<(), PostgresError> {
        let &Self { server, database, plan: DatabasePlan { preparation, schema, grants, .. } } = self;
        match schema {
            Some(schema) => {
                let preparation = (!preparation.is_empty()).then(|| Step { mode: Mode::Transaction(None), statements: preparation.clone(), .. });
                Box::pin(server.settle_schema(schema, preparation.as_ref(), report)).await?;
            }
            None if preparation.is_empty() => (),
            None => server.with_cluster(database, async |connection| execution::change(connection, database, &preparation.join(";\n")).await).await?,
        }
        if grants.is_empty() {
            return Ok(());
        }
        let granting = server.with_cluster(database, async |connection| {
            for grantees in grants {
                server.reconcile_privileges(connection, grantees).await?;
            }
            Ok(())
        });
        granting.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn reconcile(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        let mut plan = self.plan(spec).await?;
        let refused = mem::take(&mut plan.refused);
        PostgresError::all(refused.into_values().chain(self.apply(&plan).await.into_values()))
    }

    pub async fn apply(&self, plan: &ServerPlan<'_>) -> BTreeMap<Subject, PostgresError> { self.apply_with(plan, async |prepared| prepared.change_schema(&|_| ()).await).await }

    pub async fn apply_with<E: From<PostgresError>>(&self, plan: &ServerPlan<'_>, settle: impl AsyncFn(Prepared<'_>) -> Result<(), E>) -> BTreeMap<Subject, E> {
        let narrowed = Box::pin(self.narrow_poolers(&plan.limits)).await;
        let is_lower = |role: &str, connections: i32| plan.observed.role(role).is_some_and(|role| role.connection_limit.is_none_or(|current| current > connections));
        let is_withheld = |role: &str, change: &RoleChange<'_>| narrowed.is_err() && matches!(change, RoleChange::LimitConnections(connections) if is_lower(role, *connections));
        let is_needed = |role: &str| plan.limits.roles.contains_key(role) || plan.roles.get(role).is_some_and(|role| role.login.is_some());

        let (first, failed_roles) = self.change_roles(plan, Stage::First, &is_withheld).await;
        let blocked = failed_roles.into_iter().flat_map(|(role, failure)| {
            let users = plan.tenancy.users(role).into_iter().filter(|database| is_needed(role) && plan.databases.contains_key(database)).collect();
            attributed(role, failure, &users)
        });
        let mut blocked = by_subject(blocked);

        let targets = plan.databases.iter().map(|(&name, database)| (name, database, blocked.remove(&Subject::Database(name.to_owned())))).collect::<Vec<_>>();
        let settling = stream::iter(targets).map(async |(name, database, refusal)| {
            let preparing = async {
                refusal.map_or(Ok(()), Err)?;
                self.prepare_database(name, &database.changes).await?;
                Ok::<_, PostgresError>(self.change_roles(plan, Stage::During(name), &is_withheld).await)
            };
            let (prepared, (logins, failed)) = Box::pin(preparing).await.map_or_else(|failure| (Err(failure), (BTreeMap::new(), Vec::new())), |changed| (Ok(()), changed));
            let (needed, retired): (Vec<_>, Vec<_>) = failed.into_iter().partition(|(role, _)| is_needed(role));
            let settled = match prepared.and_then(|()| PostgresError::all(needed.into_iter().map(|(_, failure)| failure))) {
                Ok(()) => Box::pin(settle(Prepared { database: name, server: self, plan: database })).await,
                Err(failure) => Err(failure.into()),
            };
            let failure = settled.err().map(|failure| (Subject::Database(name.to_owned()), failure));
            (logins, retired.into_iter().map(|(role, failure)| (Subject::Role(role.to_owned()), failure.into())).chain(failure).collect::<Vec<_>>())
        });
        let (during, failed_databases): (Vec<_>, Vec<_>) = settling.buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await.into_iter().unzip();

        let (last, failed_logins) = self.change_roles(plan, Stage::Last, &is_withheld).await;
        let failed_logins = failed_logins.into_iter().map(|(user, failure)| (Subject::Role(user.to_owned()), failure));
        let logins = chain!(first, during.into_iter().flatten(), last).collect();
        let renewed = plan.databases.iter().filter(|(_, database)| database.changes.contains(&DatabaseChange::RenewSessions)).map(|(&name, _)| name).collect::<Vec<_>>();
        let followed = Box::pin(self.follow(&logins, &renewed, narrowed.is_ok().then_some(&plan.limits))).await;
        let renewed = cfg_select! {
            feature = "docker" => OptionFuture::from(self.administrator.container.map(async |container| container.server(*self).renew_sessions().await)).await.unwrap_or(Ok(())),
            _ => Ok(()),
        };
        let unfollowed = PostgresError::all([followed, renewed, narrowed].into_iter().filter_map(Result::err)).err().map(|failure| (Subject::Pooler, failure));
        let failures = chain!(blocked, failed_logins, unfollowed).map(|(subject, failure)| (subject, failure.into()));
        failures.chain(failed_databases.into_iter().flatten()).collect()
    }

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
        let leaving = tenancy.roles.iter().filter(|(_, role)| role.is_managed && role.issued.is_none_or(|login| tenancy.databases.contains_key(login.database)));
        let roles = leaving.map(|(&name, _)| RoleRequest { name, .. }).collect::<Vec<_>>();
        let subject = format!("database `{}`", databases.join("`, `"));
        let dropping = self.with_cluster(self.administrator.database, async |connection| {
            execute(&mut *connection, lock_names(databases.iter().copied().chain(roles.iter().map(|role| role.name)))).await?;
            let cluster = self.catalog(&mut *connection, &databases, &roles).await?;
            let (owned, unmarked): (Vec<_>, Vec<_>) = cluster.roles.iter().partition_map(|(role, entry)| match entry.claim {
                Claim::Own => Either::Left(role.as_str()),
                Claim::Nobody | Claim::Another => Either::Right(role.as_str()),
            });
            let is_used = |role: &str| spec.known().any(|(name, names)| cluster.databases.get(name).is_some_and(|entry| entry.owner == role || names.runtime().contains(&role)));
            let withheld = unmarked.into_iter().filter(|role| is_used(role)).map(|role| Subject::Role(role.to_owned()));
            let foreign = spec.known().filter(|(name, names)| cluster.claim(name, names).is_some_and(|claim| claim != Claim::Own)).map(|(name, _)| Subject::Database(name.to_owned()));
            PostgresError::all(withheld.chain(foreign).map(|subject| Refusal::Unowned.of(subject)))?;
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

    async fn change_roles<'plan>(
        &self,
        plan: &'plan ServerPlan<'_>,
        stage: Stage<'_>,
        is_withheld: &(dyn Fn(&str, &RoleChange<'_>) -> bool + Sync),
    ) -> (BTreeMap<String, PooledLogin>, Vec<(&'plan str, PostgresError)>) {
        let roles = plan.roles.iter().filter(|(_, role)| role.stage == stage).map(|(&name, role)| (name, role)).collect::<Vec<_>>();
        let Some(&(first, _)) = roles.first() else { return (BTreeMap::new(), Vec::new()) };
        let changing = self.with_cluster(self.administrator.database, async |connection| {
            let mut outcomes = Vec::new();
            for (role, RolePlan { changes, login, .. }) in roles {
                let changes = changes.iter().filter(|change| !is_withheld(role, change)).collect::<Vec<_>>();
                let changed = Box::pin(self.change_role(&mut *connection, role, &changes, login.as_ref())).await;
                outcomes.push(changed.map(|login| Some((role.to_owned(), login?))).map_err(|failure| (role, failure.with_session_context(self.administrator.user, self.administrator.database))));
            }
            Ok(outcomes)
        });
        let (changed, failed): (Vec<_>, Vec<_>) = changing.await.unwrap_or_else(|failure| vec![Err((first, failure))]).into_iter().partition_result();
        (changed.into_iter().flatten().collect(), failed)
    }

    async fn prepare_database(&self, name: &str, changes: &[DatabaseChange<'_>]) -> Result<(), PostgresError> {
        let (creation, changes) = changes.split_at(changes.partition_point(DatabaseChange::creates));
        for change in creation {
            self.with_cluster(self.administrator.database, async |connection| self.change_database(connection, name, change).await).await?;
        }
        if changes.is_empty() {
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
            DatabaseChange::Copy { template, owner, roles } => self.copy_database(connection, name, template, owner, roles).await,
            DatabaseChange::Transfer { owner, adopted_from } => {
                roles::assume_owner(&mut *connection, &[owner]).await?;
                let mut transaction = connection.begin().await?;
                execute(&mut transaction, format!("ALTER DATABASE {} OWNER TO {}", identifier(name), identifier(owner))).await?;
                if let Some(former) = adopted_from {
                    self.mark(&mut transaction, &[name], &[], &json!({ "owner": self.owner, "adopted_from": former })).await?;
                }
                Ok(transaction.commit().await?)
            }
            DatabaseChange::RefreshCollations => refresh_collations(connection, name).await,
            DatabaseChange::InstallWalPositions => replication::install(connection).await,
            DatabaseChange::UpdateExtensions { extensions, library_paths } => {
                roles::assume_owner(&mut *connection, &[]).await?;
                self.record_builds(&mut *connection).await?;
                for update in extensions::pending(connection, name, extensions, library_paths, None).await? {
                    execution::change(connection, name, &update.statement()).await?;
                }
                Ok(self.record_builds(connection).await?)
            }
            DatabaseChange::Grant { grantees, former_owners } => self.grant_privileges(connection, name, grantees, former_owners).await,
            DatabaseChange::Configure(settings) => settings.apply(connection, name).await,
            DatabaseChange::LimitTempFiles { roles, kibibytes } => {
                let limit = kibibytes.map_or_else(|| "RESET temp_file_limit".to_owned(), |limit| format!("SET temp_file_limit = {limit}"));
                execute(&mut *connection, LOCAL_COMMIT.to_owned()).await?;
                Ok(execute_formatted(connection, sqlx::query_scalar(LIMITING).bind(roles.as_slice()).bind(name).bind(limit)).await?)
            }
            DatabaseChange::RenewSessions => Ok(self.mark(connection, &[name], &[], &json!({ "owner": self.owner, "settings_pending": true })).await?),
        }
    }
}
