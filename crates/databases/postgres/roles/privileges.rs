use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;
use sqlx::{Connection, PgConnection, types::Json};

use crate::databases::{Claim, SchemaState};
use crate::ownership::{ClusterCatalog, OwnershipComment, lock_names, role_comment, unowned};
use crate::server::{Server, execute, identifier, literal};
use crate::{errors::PostgresError, installation::RoleNames};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SchemaGrant<'schema> {
    pub tables: &'schema [&'schema str],
    pub sequences: &'schema [&'schema str],
    pub routines: Option<&'schema [&'schema str]>,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(crate) enum PrivilegeScope {
    Managed,
    Adopted,
    Access,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn grant_schema(connection: &mut PgConnection, schema: &str, owner: &str, (granted, kept): (&BTreeMap<&str, SchemaGrant<'_>>, &[&str])) -> Result<(), sqlx::Error> {
    let query = concat!("WITH RECURSIVE ", include_str!("revoking.sql"), ", ", include_str!("schema_privileges.sql"), include_str!("privilege_changes.sql"));
    let pending = sqlx::query_scalar::<_, String>(query).bind(schema).bind(role_comment(owner)).bind(Json(granted)).bind(kept).fetch_all(&mut *connection).await?;
    match pending.as_slice() {
        [] => Ok(()),
        statements => execute(connection, statements.join("; ")).await,
    }
}

impl Server<'_> {
    pub(crate) async fn pending_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, scope: PrivilegeScope) -> Result<Vec<String>, sqlx::Error> {
        let managed = core::iter::once(&roles.owner).chain(&roles.additional).collect::<Vec<_>>();
        let query = concat!("WITH RECURSIVE ", include_str!("revoking.sql"), ", ", include_str!("revocations.sql"), include_str!("privileges.sql"), include_str!("privilege_changes.sql"));
        let query = sqlx::query_scalar(query).bind(&roles.writer).bind(&roles.reader).bind(managed);
        query.bind(self.reserved_schemas).bind(scope.to_string()).bind(&roles.editor).bind(self.owner).fetch_all(connection).await
    }

    pub(crate) async fn reconcile_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, scope: PrivilegeScope) -> Result<(), PostgresError> {
        let mut applied = Vec::new();
        loop {
            let pending = self.pending_privileges(&mut *connection, roles, scope).await?;
            let statements = match (pending.iter().find(|statements| applied.contains(*statements)), pending.as_slice()) {
                (Some(repeated), _) => break Err(PostgresError::refused(format_args!("role `{}`", self.administrator.user), format_args!("ran `{repeated}` without effect"))),
                (None, []) => break Ok(()),
                (None, [earlier @ .., last]) => {
                    let unflushed = earlier.iter().format_with("", |statements, write| write(&format_args!("BEGIN; SET LOCAL synchronous_commit = off; {statements}; COMMIT; ")));
                    format!("{unflushed}BEGIN; {last}; COMMIT")
                }
            };
            match execute(connection, statements).await.map_err(PostgresError::from) {
                Err(failure) if failure.code() == Some("40P01") => execute(connection, "ROLLBACK".to_owned()).await?,
                outcome => applied = outcome.map(|()| pending)?,
            }
        }
    }

    pub(crate) async fn prepare_editor(&self, database: &str, roles: &RoleNames) -> Result<(), PostgresError> {
        let editor = roles.editor.as_str();
        let preparing = self.with_cluster(self.administrator.database, None, async |connection| {
            let cluster = ClusterCatalog::read(&mut *connection, self.hosting.is_superuser(), (&[database], &[editor])).await?;
            match cluster.roles.get(editor).map(|held| held.claim(self.owner)) {
                Some(Claim::Own) => (),
                Some(Claim::Nobody | Claim::Another) => return Err(unowned("role", editor)),
                None => {
                    let (role, mark) = (identifier(editor), literal(&role_comment(self.owner)));
                    execute(connection, format!("{}; CREATE ROLE {role} NOLOGIN; COMMENT ON ROLE {role} IS {mark}", lock_names([editor]))).await?;
                }
            }
            let is_managed = cluster.databases.get(database).is_some_and(|held| held.ownership_comment(self.owner).0 == Claim::Own);
            Ok(if is_managed { PrivilegeScope::Managed } else { PrivilegeScope::Access })
        });
        let scope = preparing.await?;
        let granting = self.with_cluster(database, None, async |connection| {
            super::assume(connection, &roles.iter().collect::<Vec<_>>()).await?;
            self.reconcile_privileges(connection, roles, scope).await
        });
        granting.await
    }

    pub(crate) async fn grant_privileges(&self, connection: &mut PgConnection, database: &str, roles: &RoleNames, (declared_schema, adopts): (bool, bool)) -> Result<(), PostgresError> {
        let pending = || declared_schema.then_some(SchemaState::Pending);
        let claimed = async |session: &mut PgConnection| OwnershipComment::update(session, (database, self.owner), |mark| OwnershipComment { schema: mark.schema.or_else(pending), ..mark }).await;
        super::assume(connection, &roles.iter().collect::<Vec<_>>()).await?;
        let mut rehearsal = connection.begin().await?;
        claimed(&mut *rehearsal).await?;
        rehearsal.rollback().await?;
        self.reconcile_privileges(connection, roles, if adopts { PrivilegeScope::Adopted } else { PrivilegeScope::Managed }).await?;
        claimed(connection).await
    }

    #[cfg(feature = "docker")]
    pub(crate) async fn record_schema(&self, database: &str, roles: &RoleNames, digest: &str, (basis, catalog): (String, String)) -> Result<(), PostgresError> {
        let recording = self.with_cluster(database, None, async |connection| {
            OwnershipComment::update(connection, (database, self.owner), |mark| OwnershipComment {
                schema: Some(SchemaState::Applied(digest.to_owned())),
                schema_basis: Some(basis),
                schema_catalog: Some(catalog),
                ..mark
            })
            .await?;
            self.reconcile_privileges(connection, roles, PrivilegeScope::Managed).await
        });
        recording.await
    }
}
