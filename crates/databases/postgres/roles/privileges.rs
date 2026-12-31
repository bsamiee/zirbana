use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;
use serde_json::json;
use sqlx::postgres::PgArguments;
use sqlx::{PgConnection, Postgres, query::QueryScalar, types::Json};

use super::assume;
use crate::databases::Database;
use crate::ownership::{Claim, OwnershipComment, lock_names};
use crate::server::{LOCAL_COMMIT, Server, execute, identifier};
use crate::{errors::PostgresError, installation::RoleNames, replication, schema::versions};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SchemaGrant<'schema> {
    pub tables: &'schema [TablePrivilege],
    pub sequences: &'schema [SequencePrivilege],
    pub routines: Routines<'schema>,
}

impl SchemaGrant<'static> {
    const WRITER: Self = Self {
        tables: &[TablePrivilege::Select, TablePrivilege::Insert, TablePrivilege::Update, TablePrivilege::Delete, TablePrivilege::Maintain],
        sequences: &[SequencePrivilege::Usage, SequencePrivilege::Select],
        routines: Routines::All,
    };

    const READER: Self = Self { tables: &[TablePrivilege::Select], sequences: &[SequencePrivilege::Select], routines: Routines::Queries };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TablePrivilege {
    Select,
    Insert,
    Update,
    Delete,
    Truncate,
    References,
    Trigger,
    Maintain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum SequencePrivilege {
    Usage,
    Select,
    Update,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Routines<'schema> {
    All,
    Queries,
    Named(&'schema [&'schema str]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivilegeScope {
    Managed,
    Adopted,
    Access,
}

impl PrivilegeScope {
    const fn is_exact(self) -> bool {
        match self {
            Self::Managed | Self::Adopted => true,
            Self::Access => false,
        }
    }

    pub(crate) fn of_group(database: &Database, roles: &RoleNames) -> Self {
        match database.claim {
            Claim::Own if roles.iter().any(|role| role == database.owner) => Self::Managed,
            Claim::Nobody | Claim::Own | Claim::Another => Self::Access,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grantees<'spec> {
    pub roles: &'spec RoleNames,
    pub groups: Vec<&'spec str>,
    pub scope: PrivilegeScope,
}

impl Grantees<'_> {
    async fn former_owners(&self, connection: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
        const OWNERS: &str = "
            SELECT rolname::text FROM pg_catalog.pg_roles r CROSS JOIN pg_catalog.pg_database d CROSS JOIN LATERAL shobj_description(d.oid, 'pg_database') comment
            WHERE datname = current_database() AND r.oid <> datdba AND NOT starts_with(rolname, 'pg_') AND (NOT rolsuper OR pg_has_role(r.oid, 'USAGE'))
              AND (r.oid = 10 OR rolname::text = CASE WHEN comment IS JSON OBJECT THEN comment::jsonb ->> 'adopted_from' END
                OR EXISTS (SELECT FROM pg_catalog.pg_shdepend WHERE refclassid = 'pg_catalog.pg_authid'::regclass AND refobjid = r.oid AND deptype = 'o' AND dbid = d.oid))";
        match self.scope {
            PrivilegeScope::Access => Ok(Vec::new()),
            PrivilegeScope::Managed => Ok(self.roles.runtime().map(str::to_owned).into()),
            PrivilegeScope::Adopted => sqlx::query_scalar(OWNERS).fetch_all(connection).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    // --- [SCHEMAS]

    pub async fn grant_schema(&self, connection: &mut PgConnection, schema: &str, grants: &BTreeMap<&str, SchemaGrant<'_>>) -> Result<(), sqlx::Error> {
        const CHANGES: &str = concat!("WITH RECURSIVE ", include_str!("granted_by.sql"), include_str!("privileges/schema.sql"), include_str!("privileges/changes.sql"));
        let changes = sqlx::query_scalar::<_, String>(CHANGES).bind(Json(grants)).bind(schema).bind(self.owner).fetch_all(&mut *connection).await?;
        execute(connection, changes.join("; ")).await
    }

    // --- [DATABASES]

    pub(crate) async fn pending_privileges(&self, connection: &mut PgConnection, grantees: &Grantees<'_>) -> Result<Vec<String>, sqlx::Error> {
        let former_owners = grantees.former_owners(&mut *connection).await?;
        self.privilege_changes(grantees, &former_owners).fetch_all(connection).await
    }

    fn privilege_changes<'query>(&'query self, grantees: &'query Grantees<'_>, former_owners: &'query [String]) -> QueryScalar<'query, Postgres, String, PgArguments> {
        const CHANGES: &str = concat!("WITH RECURSIVE ", include_str!("granted_by.sql"), include_str!("privileges/database.sql"), include_str!("privileges/changes.sql"));
        let RoleNames { writer, reader, owner, editor, viewer, additional } = grantees.roles;
        let granted = [(writer, SchemaGrant::WRITER), (editor, SchemaGrant::WRITER), (reader, SchemaGrant::READER), (viewer, SchemaGrant::READER)];
        let grants = granted.into_iter().filter(|(role, _)| grantees.groups.contains(&role.as_str()) || ![editor, viewer].contains(role)).collect::<BTreeMap<_, _>>();
        let schema_owners = additional.iter().chain([owner]).collect::<Vec<_>>();
        let reserved_schemas = self.reserved_schemas.iter().copied().chain([replication::SCHEMA.name]).collect::<Vec<_>>();
        let changes = sqlx::query_scalar(CHANGES).bind(Json(grants)).bind(writer).bind(schema_owners).bind(former_owners);
        changes.bind(reserved_schemas).bind(versions::SCHEMA.name).bind(grantees.scope.is_exact())
    }

    pub(crate) async fn reconcile_privileges(&self, connection: &mut PgConnection, grantees: &Grantees<'_>) -> Result<(), PostgresError> {
        const ADOPTION: &str = concat!("WITH ", include_str!("granted_by.sql"), ", ", include_str!("revocations.sql"), include_str!("privileges/adoption.sql"));
        let (Grantees { roles, scope, .. }, former_owners) = (grantees, grantees.former_owners(&mut *connection).await?);
        let assumed = roles.iter().filter(|_| scope.is_exact()).chain(former_owners.iter().map(String::as_str)).collect::<Vec<_>>();
        assume(&mut *connection, &assumed).await?;
        let undeclared = former_owners.iter().map(String::as_str).filter(|former| roles.iter().all(|role| role != *former)).collect::<Vec<_>>();
        self.settle(&mut *connection, || sqlx::query_scalar(ADOPTION).bind(&roles.writer).bind(&undeclared).bind(*scope == PrivilegeScope::Adopted)).await?;
        self.settle(connection, || self.privilege_changes(grantees, &former_owners)).await
    }

    async fn settle<'query>(&'query self, connection: &mut PgConnection, pending: impl Fn() -> QueryScalar<'query, Postgres, String, PgArguments>) -> Result<(), PostgresError> {
        let mut applied = Vec::new();
        loop {
            let changes = pending().fetch_all(&mut *connection).await?;
            let transactions = match (changes.iter().find(|change| applied.contains(*change)), changes.as_slice()) {
                (Some(repeated), _) => break Err(PostgresError::refused(format_args!("role `{}`", self.administrator.user), format_args!("ran `{repeated}` without effect"))),
                (None, []) => break Ok(()),
                (None, [earlier @ .., last]) => {
                    let unflushed = earlier.iter().format_with("", |change, write| write(&format_args!("BEGIN; SET LOCAL synchronous_commit = off; {change}; COMMIT; ")));
                    format!("{unflushed}BEGIN; {LOCAL_COMMIT}; {last}; COMMIT")
                }
            };
            match execute(&mut *connection, transactions).await.map_err(PostgresError::from) {
                Err(deadlock) if deadlock.code() == Some("40P01") => execute(&mut *connection, "ROLLBACK".to_owned()).await?,
                outcome => applied = outcome.map(|()| changes)?,
            }
        }
    }

    pub(crate) async fn grant_privileges(&self, connection: &mut PgConnection, database: &str, grantees: &Grantees<'_>) -> Result<(), PostgresError> {
        self.reconcile_privileges(&mut *connection, grantees).await?;
        Ok(self.mark(connection, &[database], &[], &json!({ "owner": self.owner, "adopted_from": null })).await?)
    }

    pub(crate) async fn prepare_group(&self, database: &str, roles: &RoleNames, group: &str) -> Result<(), PostgresError> {
        let preparing = self.with_cluster(database, async |connection| {
            let mut cluster = self.catalog(&mut *connection, &[database], &roles.groups(), &[]).await?;
            if cluster.own_role(group)?.is_none() {
                let comment = OwnershipComment::new(self.owner).statement("ROLE", group);
                execute(&mut *connection, format!("{LOCAL_COMMIT}; {}; CREATE ROLE {} NOLOGIN; {comment}", lock_names([group]), identifier(group))).await?;
            }
            let scope = cluster.databases.get(database).map_or(PrivilegeScope::Access, |entry| PrivilegeScope::of_group(entry, roles));
            let groups = roles.groups().into_iter().filter(|name| *name == group || cluster.owns_role(name)).collect();
            self.reconcile_privileges(connection, &Grantees { roles, groups, scope }).await
        });
        preparing.await
    }
}
