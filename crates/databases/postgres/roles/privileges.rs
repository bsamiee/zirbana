use std::collections::BTreeMap;

use serde::Serialize;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::RoleNames;
use crate::connection::execute_formatted;
use crate::databases::SchemaState;
use crate::errors::PostgresError;
use crate::ownership::{Mark, role_mark};
use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SchemaGrant<'schema> {
    pub tables: &'schema [&'schema str],
    pub sequences: &'schema [&'schema str],
    pub routines: Option<&'schema [&'schema str]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach<'previous> {
    Managed,
    Transferred(&'previous [&'previous str]),
    Adopted,
    Access,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn grant_schema(connection: &mut PgConnection, schema: &str, owner: &str, (granted, kept): (&BTreeMap<&str, SchemaGrant<'_>>, &[&str])) -> Result<(), sqlx::Error> {
    let statement = sqlx::query_scalar(include_str!("schema_privileges.sql")).bind(schema).bind(role_mark(owner)).bind(Json(granted)).bind(kept);
    execute_formatted(connection, statement).await
}

impl Server<'_> {
    pub(crate) async fn pending_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, reach: Reach<'_>) -> Result<Vec<String>, sqlx::Error> {
        let managed = core::iter::once(&roles.owner).chain(&roles.additional).collect::<Vec<_>>();
        sqlx::query_scalar(include_str!("privileges.sql"))
            .bind(&roles.writer)
            .bind(&roles.reader)
            .bind(managed)
            .bind(role_mark(self.owner))
            .bind(match reach {
                Reach::Managed | Reach::Access => Some(&[][..]),
                Reach::Transferred(previous) => Some(previous),
                Reach::Adopted => None,
            })
            .bind(self.reserved_schemas)
            .bind(reach == Reach::Access)
            .fetch_all(connection)
            .await
    }

    pub(crate) async fn reconcile_privileges(&self, connection: &mut PgConnection, roles: &RoleNames, reach: Reach<'_>) -> Result<(), sqlx::Error> {
        let mut applied = Vec::new();
        loop {
            let pending = self.pending_privileges(connection, roles, reach).await?;
            if pending.is_empty() {
                break Ok(());
            }
            (pending != applied).ok_or_else(|| sqlx::Error::protocol(format!("PostgreSQL accepted `{}` without effect", pending.join("; "))))?;
            sqlx::raw_sql(AssertSqlSafe(pending.join("; "))).execute(&mut *connection).await?;
            applied = pending;
        }
    }

    pub(crate) async fn grant_privileges(&self, connection: &mut PgConnection, database: &str, roles: &RoleNames, (declared_schema, adopts): (bool, bool)) -> Result<(), sqlx::Error> {
        let mut transaction = connection.begin().await?;
        super::assume(&mut transaction, &roles.iter().collect::<Vec<_>>()).await?;
        self.reconcile_privileges(&mut transaction, roles, if adopts { Reach::Adopted } else { Reach::Managed }).await?;
        let mark = Mark::read(&mut transaction, database, self.owner).await?;
        let schema = mark.as_ref().and_then(|held| held.schema.clone()).or_else(|| declared_schema.then_some(SchemaState::Pending));
        let updated = Mark { schema, ..mark.clone().unwrap_or_else(|| Mark::new(self.owner)) };
        if mark.as_ref() != Some(&updated) {
            updated.write(&mut transaction, database).await?;
        }
        transaction.commit().await
    }

    pub(crate) async fn record_schema_digest(&self, database: &str, roles: &RoleNames, digest: &str) -> Result<(), PostgresError> {
        self.endpoints
            .with_session(database, async |connection| {
                let mut transaction = connection.begin().await?;
                self.reconcile_privileges(&mut transaction, roles, Reach::Managed).await?;
                let mark = Mark::read(&mut transaction, database, self.owner).await?.unwrap_or_else(|| Mark::new(self.owner));
                Mark { schema: Some(SchemaState::Applied(digest.to_owned())), ..mark }.write(&mut transaction, database).await?;
                Ok(transaction.commit().await?)
            })
            .await
    }
}
