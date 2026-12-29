use core::iter;
use std::collections::BTreeMap;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use sqlx::PgConnection;

use super::{Acquisition, DatabaseChange, DatabaseSpec, ServerPlan, ServerSpec};
use crate::errors::PostgresError;
use crate::installation::RoleNames;
use crate::ownership::lock_names;
use crate::roles::{self, RoleChange, connection_limits::Demand};
use crate::schema::{Desired, digest};
use crate::server::{Server, execute, execute_formatted, identifier, literal};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    // --- [COPIES]

    pub async fn copy(&self, spec: &ServerSpec<'_>) -> Result<(), PostgresError> {
        let copying = stream::iter(spec.databases).map(async |database| {
            let DatabaseSpec { name, acquisition, roles, schema, .. } = *database;
            (acquisition == Acquisition::Create).ok_or_else(|| PostgresError::refused(format_args!("database `{name}`"), "can be a copy of a template only where this server creates it"))?;
            let copy = DatabaseChange::Copy { template: self.template(database).await?, roles: roles.clone(), declared_schema: schema.is_some() };
            Ok::<_, PostgresError>((name.to_owned(), vec![copy]))
        });
        let databases = copying.buffer_unordered(self.concurrency.get()).try_collect().await?;
        let roles = spec.required_roles().map(|role| (role.to_owned(), vec![RoleChange::Create])).collect();
        PostgresError::all(self.apply_all(spec, &ServerPlan { roles, databases, ..ServerPlan::default() }).await)
    }

    pub(super) async fn copy_database(&self, connection: &mut PgConnection, (template, database): (&str, &str), roles: &RoleNames, declared_schema: bool) -> Result<(), PostgresError> {
        const PROPERTIES: &str = "
            SELECT string_agg(statement, '; ') FROM (
                SELECT format('COMMENT ON DATABASE %I IS %L', $2, shobj_description(oid, 'pg_database')) FROM pg_catalog.pg_database WHERE datname = $1
                UNION ALL
                SELECT format(CASE WHEN vartype = 'string'
                                   THEN 'SELECT pg_catalog.set_config(%1$L, %2$L, true); ALTER %3$sDATABASE %4$I SET %1$I FROM CURRENT' ELSE 'ALTER %3$sDATABASE %4$I SET %1$I TO %2$L' END,
                              option_name, option_value, 'ROLE ' || quote_ident(role) || ' IN ', $2)
                    FROM pg_catalog.pg_db_role_setting JOIN pg_catalog.pg_database source ON source.oid = setdatabase AND datname = $1 CROSS JOIN pg_catalog.pg_options_to_table(setconfig)
                    LEFT JOIN pg_catalog.pg_settings ON name = option_name
                    LEFT JOIN unnest($3, $4) successors(former, role) ON former = pg_get_userbyid(setrole)::text WHERE setrole = 0 OR role IS NOT NULL
            ) properties(statement)";
        let former = RoleNames::derived(template);
        let [owner, former_owner] = [roles, &former].map(|roles| roles.database_owner(declared_schema));
        roles::assume(&mut *connection, &[owner]).await?;
        execute(&mut *connection, format!("{}; SET file_copy_method = clone", lock_names([database]))).await?;
        execute(&mut *connection, format!("CREATE DATABASE {} OWNER {} TEMPLATE {} STRATEGY file_copy", identifier(database), identifier(owner), identifier(template))).await?;
        let (predecessors, successors): (Vec<_>, Vec<_>) = iter::zip(former.iter(), roles.iter()).unzip();
        execute_formatted(connection, sqlx::query_scalar(PROPERTIES).bind(template).bind(database).bind(predecessors).bind(successors)).await?;
        let taking = self.with_cluster(database, None, async |session| {
            roles::assume(&mut *session, &[former_owner, owner]).await?;
            let reassigned = sqlx::query_scalar("SELECT format('REASSIGN OWNED BY %1$I TO %2$I; DROP OWNED BY %1$I', rolname, $2) FROM pg_catalog.pg_roles WHERE rolname = $1");
            execute_formatted(&mut *session, reassigned.bind(former_owner).bind(owner)).await?;
            self.grant_privileges(session, database, roles, (declared_schema, false)).await
        });
        taking.await
    }

    // --- [TEMPLATES]

    async fn template(&self, declared: &DatabaseSpec<'_>) -> Result<String, PostgresError> {
        const PUBLISHED: &str = "SELECT EXISTS (SELECT FROM pg_catalog.pg_database WHERE datname = $1 AND datistemplate)";
        let DatabaseSpec { extensions, settings, schema, temp_file_percent, .. } = *declared;
        let schema = schema.map(|desired| match desired {
            Desired::Declared(declaration) => declaration.digest(),
            Desired::Applied(applied) => applied.to_owned(),
        });
        let name = format!("template_{:.32}", digest([serde_json::json!([self.owner, extensions, settings, schema, temp_file_percent, self.reserved_schemas]).to_string()]));
        let publishing = self.with_cluster(self.administrator.database, None, async |connection| {
            let is_published = async |session: &mut PgConnection| sqlx::query_scalar::<_, bool>(PUBLISHED).bind(&name).fetch_one(session).await;
            if is_published(&mut *connection).await? {
                return Ok(());
            }
            execute(&mut *connection, format!("SET LOCAL lock_timeout = 0; SELECT pg_advisory_lock(hashtextextended({}, 1))", literal(&name))).await?;
            if is_published(&mut *connection).await? {
                return Ok(());
            }
            self.build_template(&name, declared).await?;
            let built = identifier(&name);
            Ok(execute(connection, format!("ALTER DATABASE {built} OWNER TO CURRENT_USER; ALTER DATABASE {built} IS_TEMPLATE true ALLOW_CONNECTIONS false")).await?)
        });
        Box::pin(publishing).await?;
        Ok(name)
    }

    async fn build_template(&self, name: &str, declared: &DatabaseSpec<'_>) -> Result<(), PostgresError> {
        let (server, roles) = (self.direct(), RoleNames::derived(name));
        let passwords = roles.iter().map(|role| (role.to_owned(), roles::random_password())).collect::<BTreeMap<_, _>>();
        let credentials = passwords.iter().map(|(role, password)| (role.clone(), password)).collect();
        let databases = [DatabaseSpec { name, roles: &roles, demand: Demand::default(), ..*declared }];
        let spec = ServerSpec { databases: &databases, credentials: &credentials, .. };
        server.drop_databases(&spec).await?;
        match Box::pin(server.reconcile(&spec)).await {
            Ok(()) => {
                let owner = roles.database_owner(declared.schema.is_some());
                let withdrawn = format!("DROP OWNED BY {}", roles.runtime().into_iter().filter(|role| *role != owner).map(identifier).join(", "));
                server.with_cluster(name, None, async |session| Ok(execute(session, withdrawn).await?)).await
            }
            Err(refused) => PostgresError::cleaned(Err(refused), server.drop_databases(&spec).await),
        }
    }
}
