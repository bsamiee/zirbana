use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Serialize;
use sqlx::{Connection, PgConnection, types::Json};

use crate::connection::{Server, execute};
use crate::ownership::{OwnershipComment, role_comment};
use crate::{databases::SchemaState, errors::PostgresError, installation::RoleNames};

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
    let query = concat!(include_str!("schema_privileges.sql"), include_str!("privilege_changes.sql"));
    let pending = sqlx::query_scalar::<_, String>(query).bind(schema).bind(role_comment(owner)).bind(Json(granted)).bind(kept).fetch_all(&mut *connection).await?;
    match pending.as_slice() {
        [] => Ok(()),
        statements => execute(connection, statements.join("; ")).await,
    }
}

impl Server<'_> {
    pub(crate) async fn pending_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, scope: PrivilegeScope) -> Result<Vec<String>, sqlx::Error> {
        let managed = core::iter::once(&roles.owner).chain(&roles.additional).collect::<Vec<_>>();
        let query = sqlx::query_scalar(concat!("WITH RECURSIVE ", include_str!("revocations.sql"), include_str!("privileges.sql"), include_str!("privilege_changes.sql")));
        let query = query.bind(&roles.writer).bind(&roles.reader).bind(managed);
        query.bind(self.reserved_schemas).bind(scope.to_string()).fetch_all(connection).await
    }

    pub(crate) async fn reconcile_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, scope: PrivilegeScope) -> Result<(), PostgresError> {
        let mut applied = Vec::new();
        loop {
            let pending = self.pending_privileges(&mut *connection, roles, scope).await?;
            let statements = match pending.iter().find(|statements| applied.contains(*statements)) {
                Some(repeated) => break Err(PostgresError::refused(format_args!("role `{}`", self.endpoints.administrator), format_args!("ran `{repeated}` without effect"))),
                None if pending.is_empty() => break Ok(()),
                None => format!("SET synchronous_commit = off; BEGIN; {}; COMMIT; RESET synchronous_commit", pending.iter().format("; COMMIT; BEGIN; ")),
            };
            match execute(connection, statements).await.map_err(PostgresError::from) {
                Err(failure) if failure.code() == Some("40P01") => execute(connection, "ROLLBACK; RESET synchronous_commit".to_owned()).await?,
                outcome => applied = outcome.map(|()| pending)?,
            }
        }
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

    pub(crate) async fn record_schema(&self, database: &str, roles: &RoleNames, digest: &str, (basis, catalog): (String, String)) -> Result<(), PostgresError> {
        let recording = self.endpoints.with_session(database, async |connection| {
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
