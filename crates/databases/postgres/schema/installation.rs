use core::{fmt::Display, iter, time::Duration};
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};

use super::catalog::{Catalog, Id, Kind, Object, Scope, lineage};
use super::changes::Retention;
use super::digest;
use crate::server::{execute, identifier, literal, milliseconds, rolled_back};
use crate::{errors::PostgresError, hazards::HazardKind, installation::LOCK_TIMEOUT};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaChange {
    Created,
    Unchanged,
    Repaired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub change: SchemaChange,
    pub statements: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub enum Privileges {
    #[default]
    Default,
    WithheldRoutines,
    PublicRoutines,
    Owner,
}

#[derive(Debug, Clone, Copy)]
pub struct SchemaObjects<'sql> {
    pub name: &'sql str,
    pub declaration: &'sql str,
    pub rows: &'sql str,
    pub owner: Option<&'sql str> = None,
    pub privileges: Privileges = Privileges::Default,
    pub identity_column: Option<IdentityColumn<'sql>> = None,
    pub lock_timeout: Duration = LOCK_TIMEOUT,
}

impl SchemaObjects<'_> {
    pub async fn is_current(&self, connection: &mut PgConnection) -> Result<Option<bool>, PostgresError> {
        let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await?;
        let observed = self.observed(&mut transaction).await?;
        transaction.commit().await?;
        Ok(observed.map(|observed| observed.is_current))
    }

    pub async fn plan(&self, connection: &mut PgConnection) -> Result<Installation, PostgresError> {
        let mut transaction = connection.begin().await?;
        let planning = async {
            self.enter(&mut transaction).await?;
            let Installation { change, statements } = self.compared(&mut transaction).await?;
            let rows = (change != SchemaChange::Unchanged && !self.rows.is_empty()).then(|| self.rows.to_owned());
            Ok(Installation { change, statements: statements.into_iter().chain(rows).collect() })
        };
        let planned = planning.await;
        rolled_back(transaction, planned).await
    }

    pub async fn install(&self, connection: &mut PgConnection) -> Result<bool, PostgresError> {
        let missing_rows = |change| match change {
            SchemaChange::Created => Ok(self.rows),
            SchemaChange::Unchanged => Ok(""),
            SchemaChange::Repaired => Err(PostgresError::SchemaChanged { schema: self.name.to_owned() }),
        };
        Ok(self.settle(connection, missing_rows).await? == SchemaChange::Created)
    }

    pub async fn reconcile(&self, connection: &mut PgConnection) -> Result<SchemaChange, PostgresError> { self.settle(connection, |_| Ok(self.rows)).await }

    pub(crate) fn creation(&self) -> String { format!("CREATE SCHEMA {};\n{}", identifier(self.name), self.declaration) }

    async fn settle<'rows>(&self, connection: &mut PgConnection, rows: impl FnOnce(SchemaChange) -> Result<&'rows str, PostgresError>) -> Result<SchemaChange, PostgresError> {
        let mut transaction = connection.begin().await?;
        let settling = async {
            let former = self.enter(&mut transaction).await?;
            let Installation { change, statements } = self.compared(&mut transaction).await?;
            let rows = rows(change)?;
            execute(&mut transaction, statements.join(";\n")).await?;
            if change == SchemaChange::Repaired {
                let left = self.compared(&mut transaction).await?.statements;
                left.is_empty().ok_or_else(|| PostgresError::refused(format_args!("schema `{}`", self.name), format_args!("still differs from its declaration: {}", left.join("; "))))?;
            }
            execute(&mut transaction, format!("{rows};\n{former}")).await?;
            Ok(change)
        };
        match settling.await {
            Ok(change) => Ok(transaction.commit().await.map(|()| change)?),
            Err(failure) => {
                drop(transaction.rollback().await);
                Err(failure)
            }
        }
    }

    async fn compared(&self, transaction: &mut PgConnection) -> Result<Installation, PostgresError> {
        let observed = self.observed(&mut *transaction).await?;
        if observed.as_ref().is_some_and(|observed| observed.is_current) {
            return Ok(Installation { change: SchemaChange::Unchanged, statements: Vec::new() });
        }
        let mut scratch = transaction.begin().await?;
        let aside = observed.as_ref().map(|_| format!("ALTER SCHEMA {} RENAME TO {}", identifier(self.name), identifier(&format!("former {:.16}", digest([self.name])))));
        execute(&mut scratch, aside.unwrap_or_default()).await?;
        let (declared, completion) = self.evaluate(&mut scratch).await?;
        scratch.rollback().await?;
        let (change, changes) = match observed {
            None => (SchemaChange::Created, vec![self.creation()]),
            Some(observed) => (SchemaChange::Repaired, observed.repairs(&declared)?),
        };
        Ok(Installation { change, statements: changes.into_iter().chain(completion).collect() })
    }

    // --- [OBSERVATION]

    async fn enter(&self, connection: &mut PgConnection) -> Result<String, sqlx::Error> {
        let entering = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT format('SELECT set_config(''role'', %L, true), set_config(''search_path'', %L, true), set_config(''check_function_bodies'', %L, true), set_config(''lock_timeout'', %L, true)',
                           current_setting('role'), current_setting('search_path'), current_setting('check_function_bodies'), current_setting('lock_timeout')),
                    set_config('search_path', 'pg_catalog, pg_temp', true), set_config('check_function_bodies', 'off', true), set_config('lock_timeout', '0', true)",
        );
        let (former, ..) = entering.fetch_one(&mut *connection).await?;
        let locking = sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0)), set_config('lock_timeout', $2, true)");
        locking.bind(self.name).bind(milliseconds(self.lock_timeout).to_string()).execute(&mut *connection).await?;
        if let Some(owner) = self.owner {
            let granting = sqlx::query_scalar::<_, String>(
                "SELECT format('GRANT CONNECT, CREATE ON DATABASE %I TO %I', current_database(), $1)
                 WHERE NOT (has_database_privilege($1::name, current_database(), 'CONNECT') AND has_database_privilege($1::name, current_database(), 'CREATE'))",
            );
            let granting = granting.bind(owner).fetch_optional(&mut *connection).await?;
            execute(connection, granting.into_iter().chain([format!("SET LOCAL ROLE {}", identifier(owner))]).join("; ")).await?;
        }
        Ok(former)
    }

    async fn observed(&self, connection: &mut PgConnection) -> Result<Option<Observed>, PostgresError> {
        let recorded = sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT obj_description(oid, 'pg_namespace'), quote_ident(nspname) || '.' || quote_ident($2::text) || '.' || quote_ident($3::text) FROM pg_catalog.pg_namespace WHERE nspname = $1",
        );
        let (table, column) = self.identity_column.map(|column| (column.table, column.name)).unzip();
        let Some((recorded, path)) = recorded.bind(self.name).bind(table).bind(column).fetch_optional(&mut *connection).await? else { return Ok(None) };
        let live = self.catalog(connection).await?;
        let identity = self.identity_column.zip(path).map(|(column, path)| (Id { kind: Kind::Column, path }, column.data_type));
        let is_owned = identity.is_none_or(|(id, data_type)| live.get(&id).and_then(Object::column).is_some_and(|column| column.data_type == data_type));
        let receipt = recorded.and_then(|text| PostgresError::decode::<Receipt>("comment", serde_json::Deserializer::from_str(&text)).ok()).filter(|receipt| is_owned && receipt.schema == self.name);
        let receipt = receipt.ok_or_else(|| PostgresError::UnmanagedSchema { schema: self.name.to_owned() })?;
        let privileges = self.privileges(connection, &live.foreign(&receipt.objects)).await?;
        let live = live.installed(&receipt.objects).map_err(foreign)?;
        let is_current = receipt.signature == self.signature(&live) && privileges.is_none();
        Ok(Some(Observed { receipt, live, privileges, is_current }))
    }

    async fn catalog(&self, connection: &mut PgConnection) -> Result<Catalog, sqlx::Error> { Catalog::read(connection, &Scope { schema: Some(self.name), .. }).await }

    async fn privileges(&self, connection: &mut PgConnection, foreign: &BTreeSet<Id>) -> Result<Option<String>, sqlx::Error> {
        let kept = foreign.iter().map(|id| id.path.as_str()).collect::<Vec<_>>();
        let changing = sqlx::query_scalar(include_str!("installation/privileges.sql")).bind(self.name).bind(<&str>::from(self.privileges)).bind(kept);
        Ok(changing.fetch_optional(connection).await?.flatten())
    }

    // --- [DECLARATION]

    fn signature(&self, held: &Catalog) -> String { digest(iter::once(self.declaration.to_owned()).chain(held.definitions())) }

    async fn evaluate(&self, connection: &mut PgConnection) -> Result<(Catalog, Vec<String>), PostgresError> {
        execute(&mut *connection, self.creation()).await?;
        let (catalog, privileges) = (self.catalog(&mut *connection).await?, self.privileges(connection, const { &BTreeSet::new() }).await?);
        let receipt = Receipt { schema: self.name.to_owned(), signature: self.signature(&catalog), objects: catalog.ids().cloned().collect() };
        let receipt = serde_json::to_string(&receipt).map_err(|source| sqlx::Error::Encode(source.into()))?;
        Ok((catalog, privileges.into_iter().chain([format!("COMMENT ON SCHEMA {} IS {}", identifier(self.name), literal(&receipt))]).collect()))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct IdentityColumn<'sql> {
    pub table: &'sql str,
    pub name: &'sql str,
    pub data_type: &'sql str,
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    schema: String,
    signature: String,
    objects: BTreeSet<Id>,
}

struct Observed {
    receipt: Receipt,
    live: Catalog,
    privileges: Option<String>,
    is_current: bool,
}

impl Observed {
    fn repairs(&self, declared: &Catalog) -> Result<Vec<String>, PostgresError> {
        self.live.added(&self.receipt.objects, declared).map_or(Ok(()), |added| Err(foreign(added)))?;
        let changes =
            self.live.changes(declared, &Retention { .. }).map_err(|conflict| PostgresError::Conflict { subject: format!("schema `{}`", self.receipt.schema), conflict: Box::new(conflict) })?;
        let lost = changes.hazards.iter().find(|hazard| hazard.kind != HazardKind::ExposeRows);
        lost.map_or(Ok(()), |hazard| Err(PostgresError::refused(&hazard.path, "cannot change to its declaration without being replaced")))?;
        Ok(self.privileges.iter().chain(changes.statements()).cloned().collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Catalog {
    fn foreign(&self, known: &BTreeSet<Id>) -> BTreeSet<Id> {
        let is_known = |id: &Id| lineage(|id| self.objects.get(id), id).any(|held| known.contains(held));
        self.objects.keys().filter(|id| id.kind != Kind::External && !is_known(id)).cloned().collect()
    }

    fn installed(self, known: &BTreeSet<Id>) -> Result<Self, Id> {
        let foreign = self.foreign(known);
        let callable = foreign.iter().find(|id| id.kind == Kind::Routine && self.objects.get(*id).is_some_and(|object| object.rights.is_some())).cloned();
        callable.map_or_else(|| Ok(Self { objects: self.objects.into_iter().filter(|(id, _)| !foreign.contains(id)).collect(), ..Self::default() }), Err)
    }

    fn added(&self, known: &BTreeSet<Id>, declared: &Self) -> Option<&Id> {
        let is_own = |id: &Id| matches!(id.kind, Kind::Column | Kind::Constraint | Kind::Index | Kind::Partition | Kind::Policy | Kind::Rule | Kind::Statistics | Kind::Trigger);
        self.ids().find(|id| is_own(id) && !known.contains(*id) && !declared.objects.contains_key(*id))
    }
}

fn foreign(object: impl Display) -> PostgresError { PostgresError::refused(object, "exists in this schema and its owner did not install it") }
