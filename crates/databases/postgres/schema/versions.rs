use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, postgres::PgAdvisoryLock, types::Json};

use super::catalog::{Catalog, Compatibility, Id, Interface, Kind, Scope};
use super::changes::{Changes, Conflict, Fill, Retention};
use super::digest;
use super::installation::{Privileges, SchemaObjects};
use crate::server::{literal, rolled_back};
use crate::{errors::PostgresError, hazards::Hazard};

// --- [VALUES] --------------------------------------------------------------------------

pub const SCHEMA: SchemaObjects<'static> = SchemaObjects { name: "schema_versions", declaration: include_str!("versions.sql"), rows: "", privileges: Privileges::Owner, .. };

pub static LOCK: LazyLock<PgAdvisoryLock> = LazyLock::new(|| PgAdvisoryLock::new(SCHEMA.name));

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATE]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct State {
    pub catalog: Catalog,
    pub records: Records,
}

impl State {
    pub async fn read(connection: &mut PgConnection, scope: &Scope<'_>) -> Result<Self, PostgresError> { Self::read_within(connection, scope.settings()).await }

    pub(crate) async fn read_within(connection: &mut PgConnection, scope: String) -> Result<Self, PostgresError> {
        Ok(Self { catalog: Catalog::read_within(&mut *connection, scope).await?, records: Records::read(connection).await? })
    }

    pub fn changes(&self, declared: &Catalog, needed: &BTreeSet<String>, adopted: &BTreeSet<Id>) -> Result<Changes, Conflict> {
        let Self { catalog, records } = self;
        let versions = needed.iter().filter_map(|version| Some((version.clone(), records.interface(version)?.clone()))).collect();
        catalog.changes(declared, &Retention { versions: &versions, excluded: &(&records.excluded | adopted), renamed: &records.renamed() })
    }

    pub fn compatibility(&self, versions: &BTreeSet<String>) -> BTreeMap<String, Compatibility> {
        let (database, renamed) = (self.catalog.interface(), self.records.renamed());
        let judged = |version: &String| self.records.interface(version).map_or(Compatibility::Unrecorded, |interface| interface.compatibility(&database, &renamed));
        versions.iter().map(|version| (version.clone(), judged(version))).collect()
    }

    pub(crate) fn digest(&self) -> String { digest([self.catalog.digest(), serde_json::json!(self.records.renames).to_string()]) }

    pub(crate) fn stage(&self, excluded: &BTreeSet<Id>) -> String { digest([self.catalog.stage(excluded), serde_json::json!(self.records.renames).to_string()]) }

    pub(crate) fn settled(&self, version: &str, basis: &str, needed_versions: &BTreeSet<String>) -> Option<&Version> {
        self.records.versions.get(version).filter(|recorded| recorded.basis == basis && recorded.kept_for.is_subset(needed_versions))
    }
}

// --- [RECORDS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Records {
    pub versions: BTreeMap<String, Version>,
    pub former: BTreeMap<String, Interface>,
    pub excluded: BTreeSet<Id>,
    pub renames: BTreeMap<String, RenamedColumns>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Version {
    pub interface: Interface,
    pub basis: String,
    pub approved: BTreeSet<Hazard>,
    pub kept_for: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct RenamedColumns {
    pub body: Option<String>,
    pub columns: BTreeSet<ColumnRename>,
}

impl RenamedColumns {
    pub(crate) fn open_fills(&self) -> Vec<Fill> { self.columns.iter().filter(|rename| self.body.is_some() && !rename.is_filled).map(ColumnRename::fill).collect() }

    pub(super) fn statement(&self, table: &str) -> String {
        let columns = literal(&serde_json::json!(self.columns).to_string());
        format!("CALL {}.rename_columns({}::regclass, {columns}, {})", SCHEMA.name, literal(table), self.body.as_deref().map_or_else(|| "NULL".to_owned(), literal))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct ColumnRename {
    pub former: String,
    pub current: String,
    pub conversion: Option<Conversion>,
    pub is_filled: bool,
}

impl ColumnRename {
    pub(super) fn fill(&self) -> Fill { Fill { column: self.current.clone(), expression: self.conversion.as_ref().map_or(&self.former, |conversion| &conversion.up).clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Conversion {
    pub up: String,
    pub down: String,
}

impl Conversion {
    pub(super) fn inverted(self) -> Self { Self { up: self.down, down: self.up } }
}

impl Records {
    pub(crate) const QUERY: &str = "
        select json_object(
            'versions': (select coalesce(json_object_agg(digest, json_object('interface': interface, 'basis': basis, 'approved': approved, 'kept_for': kept_for)), '{}')
                from schema_versions.version where kept_for <> 'null'),
            'former': (select coalesce(json_object_agg(digest, interface), '{}') from schema_versions.version where kept_for = 'null'),
            'excluded': (select coalesce(json_agg(object), '[]') from schema_versions.exclusion),
            'renames': (select coalesce(json_object_agg(relation, json_object('body': body, 'columns': columns)), '{}') from schema_versions.renamed_table)
        )";

    pub async fn read(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        const INSTALLED: &str = "
            SELECT EXISTS (
                SELECT FROM pg_catalog.pg_namespace CROSS JOIN LATERAL obj_description(oid, 'pg_namespace') receipt
                WHERE nspname = $1 AND CASE WHEN receipt IS JSON OBJECT THEN receipt::jsonb ->> 'schema' = nspname END
            ), set_config('search_path', '', true)";
        let mut transaction = connection.begin().await?;
        let reading = async {
            match sqlx::query_as::<_, (bool, String)>(INSTALLED).bind(SCHEMA.name).fetch_one(&mut *transaction).await? {
                (true, _) => sqlx::query_scalar(Self::QUERY).fetch_one(&mut *transaction).await.map(|Json(records)| records),
                (false, _) => Ok(Self::default()),
            }
        };
        let records = reading.await;
        Ok(rolled_back(transaction, records).await?)
    }

    pub(crate) fn interface(&self, version: &str) -> Option<&Interface> { self.versions.get(version).map(|recorded| &recorded.interface).or_else(|| self.former.get(version)) }

    fn renamed(&self) -> BTreeSet<Id> {
        let names = self.renames.iter().flat_map(|(table, renamed)| renamed.columns.iter().flat_map(move |rename| [&rename.former, &rename.current].map(|name| format!("{table}.{name}"))));
        names.map(|path| Id { kind: Kind::Column, path }).collect()
    }

    pub async fn settle(connection: &mut PgConnection, digest: &str, applied: &Version, excluded: &BTreeSet<Id>, needed: &BTreeSet<String>, former: &BTreeSet<String>) -> Result<(), PostgresError> {
        let settling = sqlx::query(
            "WITH applied AS (
                INSERT INTO schema_versions.version (digest, interface, basis, approved, kept_for) VALUES ($1, $2, $3, $4, $5)
                ON CONFLICT (digest) DO UPDATE SET
                    (applied_at, interface, basis, approved, kept_for) = ROW(excluded.applied_at, excluded.interface, excluded.basis, excluded.approved, excluded.kept_for)
            ), declared AS (DELETE FROM schema_versions.exclusion WHERE object <> ALL($6)
            ), adopted AS (INSERT INTO schema_versions.exclusion SELECT unnest($6::text[]) ON CONFLICT DO NOTHING
            ), renamed AS (DELETE FROM schema_versions.column_rename WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_class WHERE oid = relation)
            ), filled AS (DELETE FROM schema_versions.backfill WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_class WHERE oid = relation)
            ), former AS (UPDATE schema_versions.version SET (basis, approved, kept_for) = ROW(''::text, '[]'::jsonb, 'null'::jsonb)
                WHERE digest <> $1 AND digest <> ALL($7) AND digest = ANY($8))
            DELETE FROM schema_versions.version WHERE digest <> $1 AND digest <> ALL($7) AND digest <> ALL($8)",
        );
        let Version { interface, basis, approved, kept_for } = applied;
        let settling = settling.bind(digest).bind(Json(interface)).bind(basis).bind(Json(approved)).bind(Json(kept_for));
        let settling = settling.bind(excluded.iter().map(Id::to_string).collect_vec()).bind(needed.iter().collect_vec()).bind(former.iter().collect_vec());
        Ok(settling.execute(connection).await.map(drop)?)
    }
}
