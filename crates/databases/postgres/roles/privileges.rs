use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Serialize;
use serde_json::json;
use sqlx::{PgConnection, types::Json};

use super::RoleRequest;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrivilegeScope {
    Managed,
    Adopted,
    Access,
}

impl PrivilegeScope {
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

#[derive(Debug, Serialize)]
struct Comparison<'spec> {
    scope: PrivilegeScope = PrivilegeScope::Access,
    grants: BTreeMap<&'spec str, SchemaGrant<'spec>> = BTreeMap::new(),
    roles: Vec<&'spec str> = Vec::new(),
    writer: Option<&'spec str> = None,
    leaving: Vec<&'spec str> = Vec::new(),
    schema: Option<&'spec str> = None,
    owner: Option<&'spec str> = None,
    reserved_schemas: Vec<&'spec str> = Vec::new(),
    withheld_schemas: Vec<&'spec str> = Vec::new(),
}

impl Comparison<'_> {
    async fn changes(&self, connection: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> { sqlx::query_scalar(include_str!("privileges.sql")).bind(Json(self)).fetch_all(connection).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn grant_schema(&self, connection: &mut PgConnection, schema: &str, grants: &BTreeMap<&str, SchemaGrant<'_>>) -> Result<(), sqlx::Error> {
        let comparison = Comparison { scope: PrivilegeScope::Managed, grants: grants.clone(), schema: Some(schema), owner: Some(self.owner), .. };
        let changes = comparison.changes(&mut *connection).await?;
        execute(connection, changes.join("; ")).await
    }

    pub(crate) async fn pending_privileges(&self, connection: &mut PgConnection, grantees: &Grantees<'_>) -> Result<Vec<String>, sqlx::Error> {
        self.comparison(grantees, const { &BTreeSet::new() }).changes(connection).await
    }

    pub(crate) async fn reconcile_privileges(&self, connection: &mut PgConnection, grantees: &Grantees<'_>) -> Result<(), PostgresError> {
        self.settle(connection, &self.comparison(grantees, const { &BTreeSet::new() })).await
    }

    pub(crate) async fn grant_privileges(&self, connection: &mut PgConnection, database: &str, grantees: &Grantees<'_>, former_owners: &BTreeSet<String>) -> Result<(), PostgresError> {
        self.settle(&mut *connection, &self.comparison(grantees, former_owners)).await?;
        Ok(self.mark(connection, &[database], &[], &json!({ "owner": self.owner, "adopted_from": null })).await?)
    }

    pub(crate) async fn leave_database(&self, database: &str, role: &str) -> Result<(), PostgresError> {
        self.with_cluster(database, async |connection| self.settle(connection, &Comparison { leaving: vec![role], .. }).await).await
    }

    pub(crate) async fn prepare_group(&self, database: &str, roles: &RoleNames, group: &str) -> Result<(), PostgresError> {
        let preparing = self.with_cluster(database, async |connection| {
            let mut cluster = self.catalog(&mut *connection, &[database], &roles.groups().map(|name| RoleRequest { name, .. })).await?;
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

    fn comparison<'spec>(&'spec self, Grantees { roles, groups, scope }: &'spec Grantees<'_>, former_owners: &'spec BTreeSet<String>) -> Comparison<'spec> {
        let RoleNames { writer, reader, editor, viewer, .. } = roles;
        let granted = [(writer, SchemaGrant::WRITER), (editor, SchemaGrant::WRITER), (reader, SchemaGrant::READER), (viewer, SchemaGrant::READER)];
        let granted = granted.into_iter().filter(|(role, _)| groups.contains(&role.as_str()) || ![editor, viewer].contains(role));
        Comparison {
            scope: *scope,
            grants: granted.map(|(role, grant)| (role.as_str(), grant)).collect(),
            roles: roles.iter().collect(),
            writer: Some(writer),
            leaving: former_owners.iter().map(String::as_str).collect(),
            reserved_schemas: self.reserved_schemas.iter().copied().chain([replication::SCHEMA.name]).collect(),
            withheld_schemas: vec![versions::SCHEMA.name],
            ..
        }
    }

    async fn settle(&self, connection: &mut PgConnection, comparison: &Comparison<'_>) -> Result<(), PostgresError> {
        let mut applied = Vec::new();
        loop {
            let changes = comparison.changes(&mut *connection).await?;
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
}
