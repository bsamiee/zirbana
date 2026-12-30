use core::{fmt::Display, iter, time::Duration};
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};

use super::catalog::{Catalog, Detail, Id, Kind, Object, Routine, Scope};
use super::{changes::Retention, digest};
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

struct Declared {
    catalog: Catalog,
    privileges: Option<String>,
    receipt: String,
}

impl Declared {
    fn completion(&self) -> impl Iterator<Item = String> { self.privileges.iter().chain([&self.receipt]).cloned() }
}

impl SchemaObjects<'_> {
    async fn settle(&self, connection: &mut PgConnection, repairs: bool) -> Result<SchemaChange, PostgresError> {
        let mut transaction = connection.begin().await?;
        match self.change(&mut transaction, repairs).await {
            Ok(change) => Ok(transaction.commit().await.map(|()| change)?),
            Err(failure) => {
                drop(transaction.rollback().await);
                Err(failure)
            }
        }
    }

    async fn change(&self, transaction: &mut PgConnection, repairs: bool) -> Result<SchemaChange, PostgresError> {
        let former = self.enter(&mut *transaction).await?;
        let change = match self.observed(&mut *transaction).await? {
            None => {
                let declared = self.evaluate(&mut *transaction).await?;
                execute(&mut *transaction, declared.completion().join(";\n")).await?;
                SchemaChange::Created
            }
            Some(Observed { is_current: true, .. }) => SchemaChange::Unchanged,
            Some(observed) if repairs => {
                let declared = self.evaluate_beside(&mut *transaction).await?;
                execute(&mut *transaction, observed.repairs(&declared)?.join(";\n")).await?;
                self.confirm(&mut *transaction, &declared.catalog).await?;
                SchemaChange::Repaired
            }
            Some(_) => return Err(PostgresError::SchemaChanged { schema: self.name.to_owned() }),
        };
        let rows = if repairs || change == SchemaChange::Created { self.rows } else { "" };
        execute(transaction, format!("{rows};\n{former}")).await?;
        Ok(change)
    }

    async fn planned(&self, connection: &mut PgConnection) -> Result<Installation, PostgresError> {
        let mut transaction = connection.begin().await?;
        let planned = self.compared(&mut transaction).await;
        rolled_back(transaction, planned).await
    }

    async fn compared(&self, transaction: &mut PgConnection) -> Result<Installation, PostgresError> {
        self.enter(&mut *transaction).await?;
        let rows = || (!self.rows.is_empty()).then(|| self.rows.to_owned());
        Ok(match self.observed(&mut *transaction).await? {
            None => {
                let declared = self.evaluate(transaction).await?;
                Installation { change: SchemaChange::Created, statements: iter::once(self.creation()).chain(declared.completion()).chain(rows()).collect() }
            }
            Some(Observed { is_current: true, .. }) => Installation { change: SchemaChange::Unchanged, statements: Vec::new() },
            Some(observed) => {
                let declared = self.evaluate_beside(transaction).await?;
                Installation { change: SchemaChange::Repaired, statements: observed.repairs(&declared)?.into_iter().chain(rows()).collect() }
            }
        })
    }

    // --- [OBSERVATION]

    async fn enter(&self, connection: &mut PgConnection) -> Result<String, sqlx::Error> {
        let entering = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT format('SELECT set_config(''role'', %L, true), set_config(''search_path'', %L, true), set_config(''check_function_bodies'', %L, true), set_config(''lock_timeout'', %L, true)',
                           current_setting('role'), current_setting('search_path'), current_setting('check_function_bodies'), current_setting('lock_timeout')),
                    set_config('search_path', 'pg_catalog, pg_temp', true), set_config('check_function_bodies', 'off', true), set_config('lock_timeout', $1, true)",
        );
        let (former, ..) = entering.bind(milliseconds(self.lock_timeout).to_string()).fetch_one(&mut *connection).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(self.name).execute(&mut *connection).await?;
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

    pub(crate) fn creation(&self) -> String { format!("CREATE SCHEMA {};\n{}", identifier(self.name), self.declaration) }

    fn signature(&self, held: &Catalog) -> String { digest(iter::once(self.declaration.to_owned()).chain(held.definitions())) }

    async fn evaluate(&self, connection: &mut PgConnection) -> Result<Declared, PostgresError> {
        execute(&mut *connection, self.creation()).await?;
        let (catalog, privileges) = (self.catalog(&mut *connection).await?, self.privileges(connection, const { &BTreeSet::new() }).await?);
        let receipt = Receipt { schema: self.name.to_owned(), signature: self.signature(&catalog), objects: catalog.ids().cloned().collect() };
        let receipt = serde_json::to_string(&receipt).map_err(|source| sqlx::Error::Encode(source.into()))?;
        Ok(Declared { catalog, privileges, receipt: format!("COMMENT ON SCHEMA {} IS {}", identifier(self.name), literal(&receipt)) })
    }

    async fn evaluate_beside(&self, connection: &mut PgConnection) -> Result<Declared, PostgresError> {
        let mut scratch = connection.begin().await?;
        execute(&mut scratch, format!("ALTER SCHEMA {} RENAME TO {}", identifier(self.name), identifier(&format!("former {:.16}", digest([self.name]))))).await?;
        let declared = self.evaluate(&mut scratch).await?;
        scratch.rollback().await?;
        Ok(declared)
    }

    async fn confirm(&self, connection: &mut PgConnection, declared: &Catalog) -> Result<(), PostgresError> {
        let repaired = self.catalog(connection).await?.installed(&declared.ids().cloned().collect()).map_err(replaced)?;
        let [held, stated] = [&repaired, declared].map(|catalog| catalog.definitions().collect::<BTreeSet<_>>());
        let differing = held.symmetric_difference(&stated).next().and_then(|object| object.split('\0').next());
        differing.map_or(Ok(()), |object| Err(replaced(object)))
    }
}

impl Observed {
    fn repairs(&self, declared: &Declared) -> Result<Vec<String>, PostgresError> {
        self.live.added(&self.receipt.objects, &declared.catalog).map_or(Ok(()), |added| Err(foreign(added)))?;
        let conflicting = |conflict| PostgresError::Conflict { subject: format!("schema `{}`", self.receipt.schema), conflict: Box::new(conflict) };
        let changes = self.live.changes(&declared.catalog, &Retention { .. }).map_err(conflicting)?;
        let lost = changes.hazards.iter().find(|hazard| hazard.kind != HazardKind::ExposeRows);
        lost.map_or(Ok(()), |hazard| Err(replaced(&hazard.path)))?;
        Ok(self.privileges.iter().chain(changes.statements()).cloned().chain(declared.completion()).collect())
    }
}

impl Catalog {
    fn foreign(&self, known: &BTreeSet<Id>) -> BTreeSet<Id> {
        let is_known = |id: &Id| iter::successors(Some(id), |held| self.objects.get(*held)?.parent.as_ref()).any(|held| known.contains(held));
        self.objects.keys().filter(|id| id.kind != Kind::External && !is_known(id)).cloned().collect()
    }

    fn installed(self, known: &BTreeSet<Id>) -> Result<Self, Id> {
        let foreign = self.foreign(known);
        let callable =
            foreign.iter().find(|id| matches!(self.objects.get(*id).map(|object| &object.detail), Some(Detail::Routine(Routine { returns_trigger: false, .. }))) && id.kind == Kind::Routine).cloned();
        callable.map_or_else(|| Ok(Self { objects: self.objects.into_iter().filter(|(id, _)| !foreign.contains(id)).collect(), ..Self::default() }), Err)
    }

    fn added(&self, known: &BTreeSet<Id>, declared: &Self) -> Option<&Id> {
        let is_own = |id: &Id| matches!(id.kind, Kind::Column | Kind::Constraint | Kind::Index | Kind::Partition | Kind::Policy | Kind::Rule | Kind::Statistics | Kind::Trigger);
        self.ids().find(|id| is_own(id) && !known.contains(*id) && !declared.objects.contains_key(*id))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn is_current(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<Option<bool>, PostgresError> {
    let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY").await?;
    let observed = declared.observed(&mut transaction).await?;
    transaction.commit().await?;
    Ok(observed.map(|observed| observed.is_current))
}

pub async fn plan(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<Installation, PostgresError> { declared.planned(connection).await }

pub async fn install(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<bool, PostgresError> { Ok(declared.settle(connection, false).await? == SchemaChange::Created) }

pub async fn reconcile(connection: &mut PgConnection, declared: &SchemaObjects<'_>) -> Result<SchemaChange, PostgresError> { declared.settle(connection, true).await }

fn foreign(object: impl Display) -> PostgresError { PostgresError::refused(object, "exists in this schema and its owner did not install it") }

fn replaced(object: impl Display) -> PostgresError { PostgresError::refused(object, "cannot change to its declaration without being replaced") }
