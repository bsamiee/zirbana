use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use sqlx::PgConnection;

use super::{Acquisition, Contents, DatabaseChange, DatabasePlan, DatabaseSpec, LiveState, RolePlan, ServerPlan, ServerSpec, Stage, Subject, Tenancy};
use crate::errors::PostgresError;
use crate::installation::{Fraction, RoleNames};
use crate::ownership::lock_names;
use crate::replication;
use crate::roles::connection_limits::{Capacity, ConnectionLimits};
use crate::roles::{self, RoleChange, privileges::Grantees, privileges::PrivilegeScope};
use crate::schema::{digest, version};
use crate::server::{Server, execute, execute_formatted, identifier, literal};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn copy(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        let server = Server {
            #[cfg(feature = "docker")]
            poolers: &[],
            ..*self
        };
        let copying = stream::iter(&spec.databases).map(async |database| {
            let DatabaseSpec { name, roles, acquisition, temp_files, .. } = *database;
            let Acquisition::Create(contents) = acquisition else {
                return Err(PostgresError::refused(format_args!("database `{name}`"), "can be a copy of a template only where this server creates it"));
            };
            let copy = DatabaseChange::Copy { template: server.template(contents, temp_files).await?, owner: roles.database_owner(contents.schema.is_some()), roles };
            Ok::<_, PostgresError>((name, DatabasePlan { changes: vec![copy], .. }))
        });
        let limits = ConnectionLimits::divide(spec, Capacity::default(), self.concurrency);
        let creating = limits.roles.keys().map(|&role| {
            let changes = RoleChange::between(role, None, Some(-1), spec.credentials.get(role).copied());
            changes.map(|changes| (role, RolePlan { stage: Stage::First, changes, .. })).map_err(|refusal| refusal.of(Subject::Role(role.to_owned())))
        });
        let roles = creating.collect::<Result<_, _>>()?;
        let plan = ServerPlan { tenancy: Tenancy::new(spec), observed: LiveState::default(), limits, roles, databases: copying.buffer_unordered(self.concurrency.get()).try_collect().await?, .. };
        PostgresError::all(server.apply(&plan).await.into_values())
    }

    pub(super) async fn copy_database(&self, connection: &mut PgConnection, database: &str, template: &str, owner: &str, roles: &RoleNames) -> Result<(), PostgresError> {
        const PROPERTIES: &str = "
            SELECT string_agg(statement, '; ') FROM (
                SELECT format('COMMENT ON DATABASE %I IS %L', $2, shobj_description(oid, 'pg_database')) FROM pg_catalog.pg_database WHERE datname = $1
                UNION ALL
                SELECT format(CASE WHEN vartype = 'string'
                                   THEN 'SELECT pg_catalog.set_config(%1$L, %2$L, true); ALTER %3$sDATABASE %4$I SET %1$I FROM CURRENT' ELSE 'ALTER %3$sDATABASE %4$I SET %1$I TO %2$L' END,
                              option_name, option_value, 'ROLE ' || quote_ident(role) || ' IN ', $2)
                    FROM pg_catalog.pg_db_role_setting JOIN pg_catalog.pg_database source ON source.oid = setdatabase AND datname = $1 CROSS JOIN pg_catalog.pg_options_to_table(setconfig)
                    LEFT JOIN pg_catalog.pg_settings ON lower(name) = lower(option_name)
                    LEFT JOIN unnest($3, $4) successors(former, role) ON former = pg_get_userbyid(setrole)::text WHERE setrole = 0 OR role IS NOT NULL
            ) properties(statement)";
        const TAKEOVER: &str = "
            SELECT string_agg(format('REASSIGN OWNED BY %1$I TO %2$I; DROP OWNED BY %1$I', rolname, $2), '; ') FROM pg_catalog.pg_roles WHERE rolname::text = ANY($1) HAVING count(*) > 0";
        let former = RoleNames::derived(template);
        let (predecessors, successors): (Vec<_>, Vec<_>) = iter::zip(former.iter(), roles.iter()).unzip();
        roles::assume(&mut *connection, &[owner]).await?;
        execute(&mut *connection, format!("{}; SET file_copy_method = clone", lock_names([database]))).await?;
        execute(&mut *connection, format!("CREATE DATABASE {} OWNER {} TEMPLATE {} STRATEGY file_copy", identifier(database), identifier(owner), identifier(template))).await?;
        execute_formatted(connection, sqlx::query_scalar(PROPERTIES).bind(template).bind(database).bind(&predecessors).bind(successors)).await?;
        let taking = self.with_cluster(database, async |session| {
            roles::assume(&mut *session, &predecessors.iter().copied().chain([owner]).collect::<Vec<_>>()).await?;
            execute_formatted(&mut *session, sqlx::query_scalar(TAKEOVER).bind(&predecessors).bind(owner)).await?;
            self.grant_privileges(session, database, &Grantees { roles, groups: Vec::new(), scope: PrivilegeScope::Managed }, const { &BTreeSet::new() }).await
        });
        taking.await
    }

    async fn template(&self, contents: Contents<'_>, temp_files: Option<Fraction>) -> Result<String, PostgresError> {
        const PUBLISHED: &str = "SELECT EXISTS (SELECT FROM pg_catalog.pg_database WHERE datname = $1 AND datistemplate)";
        let Contents { extensions, settings, schema, .. } = contents;
        let schema = schema.and_then(|desired| Some(version(desired.declaration()?.files)));
        let content = serde_json::json!([self.owner, extensions, settings, schema, temp_files, self.reserved_schemas, replication::SCHEMA.declaration]);
        let name = format!("template_{:.32}", digest([content.to_string()]));
        let publishing = self.with_cluster(self.administrator.database, async |connection| {
            let is_published = async |session: &mut PgConnection| sqlx::query_scalar::<_, bool>(PUBLISHED).bind(&name).fetch_one(session).await;
            if is_published(&mut *connection).await? {
                return Ok(());
            }
            execute(&mut *connection, format!("SET LOCAL lock_timeout = 0; SELECT pg_advisory_lock(hashtextextended({}, 1))", literal(&name))).await?;
            if is_published(&mut *connection).await? {
                return Ok(());
            }
            self.build_template(&name, contents, temp_files).await?;
            let built = identifier(&name);
            Ok(execute(connection, format!("ALTER DATABASE {built} OWNER TO CURRENT_USER; ALTER DATABASE {built} IS_TEMPLATE true ALLOW_CONNECTIONS false")).await?)
        });
        Box::pin(publishing).await?;
        Ok(name)
    }

    async fn build_template(&self, name: &str, contents: Contents<'_>, temp_files: Option<Fraction>) -> Result<(), PostgresError> {
        let roles = RoleNames::derived(name);
        let passwords = roles.iter().map(|role| (role, roles::random_password())).collect::<BTreeMap<_, _>>();
        let databases = vec![DatabaseSpec { name, roles: &roles, acquisition: Acquisition::Create(contents), temp_files, .. }];
        let spec = ServerSpec { databases, credentials: passwords.iter().map(|(role, password)| (*role, password)).collect(), .. };
        self.drop_databases(&spec).await?;
        match Box::pin(self.reconcile(&spec)).await {
            Ok(()) => {
                let owner = roles.database_owner(contents.schema.is_some());
                let withdrawn = format!("DROP OWNED BY {}", roles.runtime().into_iter().filter(|role| *role != owner).map(identifier).join(", "));
                self.with_cluster(name, async |session| Ok(execute(session, withdrawn).await?)).await
            }
            Err(refused) => PostgresError::cleaned(Err(refused), self.drop_databases(&spec).await),
        }
    }
}
