use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, postgres::PgAdvisoryLock, types::Json};

use super::catalog::{Catalog, Id, Interface};
use super::changes::Fill;
use super::digest;
use super::installation::{Privileges, SchemaObjects};
use crate::{errors::PostgresError, hazards::Hazard, server::rolled_back};

// --- [VALUES] --------------------------------------------------------------------------

pub const SCHEMA: SchemaObjects<'static> = SchemaObjects { name: "schema_versions", declaration: include_str!("versions.sql"), rows: "", privileges: Privileges::Owner, .. };

pub static LOCK: LazyLock<PgAdvisoryLock> = LazyLock::new(|| PgAdvisoryLock::new(SCHEMA.name));

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RenamedColumns {
    pub trigger: Option<InstalledTrigger>,
    pub columns: Vec<ColumnRename>,
}

impl RenamedColumns {
    pub(crate) fn open_fills(&self) -> Vec<Fill> {
        let is_kept_equal = self.trigger.as_ref().is_some_and(|trigger| trigger.is_enabled);
        let open = self.columns.iter().filter(|rename| is_kept_equal && rename.state == State::Filling);
        open.map(|ColumnRename { former, current, up, .. }| Fill { column: current.clone(), expression: up.as_ref().unwrap_or(former).clone() }).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct InstalledTrigger {
    pub function: String,
    pub body: String,
    pub is_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ColumnRename {
    pub former: String,
    pub current: String,
    pub up: Option<String>,
    pub down: Option<String>,
    pub state: State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum State {
    Filling,
    Synchronized,
}

impl Records {
    pub(crate) const QUERY: &str = "
        select json_object(
            'versions': (select coalesce(json_object_agg(digest, json_object('interface': interface, 'basis': basis, 'approved': approved, 'kept_for': kept_for)), '{}')
                from schema_versions.version where kept_for <> 'null'),
            'former': (select coalesce(json_object_agg(digest, interface), '{}') from schema_versions.version where kept_for = 'null'),
            'excluded': (select coalesce(json_agg(object), '[]') from schema_versions.exclusion),
            'renames': (select coalesce(json_object_agg(relation, json_object('trigger': trigger, 'columns': columns)), '{}') from (
                select r.relation::text as relation, installed.trigger, json_agg(
                    json_object('former': former, 'current': current, 'up': up, 'down': down, 'state': state) order by former, current) as columns
                from schema_versions.column_rename r join pg_catalog.pg_class c on c.oid = r.relation left join lateral (
                    select jsonb_build_object('function', p.oid::regproc::text, 'body', p.prosrc, 'is_enabled', g.tgenabled = 'A' and not exists (
                        select from pg_partition_tree(g.tgrelid) t join pg_catalog.pg_trigger held on held.tgrelid = t.relid and held.tgfoid = g.tgfoid where held.tgenabled <> 'A')) as trigger
                    from pg_catalog.pg_trigger g join pg_catalog.pg_proc p on p.oid = g.tgfoid and p.pronamespace = 'schema_versions'::regnamespace
                    where g.tgrelid = r.relation and not g.tgisinternal
                ) installed on true group by r.relation, installed.trigger) renamed)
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

    pub(crate) fn stage(&self, catalog: &Catalog, excluded: &BTreeSet<Id>) -> String { digest([catalog.stage(excluded), serde_json::json!(self.renames).to_string()]) }

    pub(crate) fn interface(&self, version: &str) -> Option<&Interface> { self.versions.get(version).map(|recorded| &recorded.interface).or_else(|| self.former.get(version)) }

    pub(crate) fn interfaces<'version>(&self, versions: impl IntoIterator<Item = &'version String>) -> BTreeMap<String, Interface> {
        versions.into_iter().filter_map(|version| Some((version.clone(), self.interface(version)?.clone()))).collect()
    }

    pub async fn exclude(connection: &mut PgConnection, undeclared: impl IntoIterator<Item = &Id>) -> Result<(), PostgresError> {
        let excluding = sqlx::query("INSERT INTO schema_versions.exclusion SELECT unnest($1::text[]) ON CONFLICT DO NOTHING").bind(undeclared.into_iter().map(Id::to_string).collect_vec());
        Ok(excluding.execute(connection).await.map(drop)?)
    }

    pub async fn settle(
        connection: &mut PgConnection,
        digest: &str,
        applied: &Version,
        declared: impl IntoIterator<Item = &Id>,
        needed: &BTreeSet<String>,
        former: &BTreeSet<String>,
    ) -> Result<(), PostgresError> {
        let settling = sqlx::query(
            "WITH applied AS (
                INSERT INTO schema_versions.version (digest, interface, basis, approved, kept_for) VALUES ($1, $2, $3, $4, $5)
                ON CONFLICT (digest) DO UPDATE SET
                    (applied_at, interface, basis, approved, kept_for) = ROW(excluded.applied_at, excluded.interface, excluded.basis, excluded.approved, excluded.kept_for)
            ), declared AS (DELETE FROM schema_versions.exclusion WHERE object = ANY($6)
            ), renamed AS (DELETE FROM schema_versions.column_rename WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_class WHERE oid = relation)
            ), filled AS (DELETE FROM schema_versions.backfill WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_class WHERE oid = relation)
            ), former AS (UPDATE schema_versions.version SET (basis, approved, kept_for) = ROW(''::text, '[]'::jsonb, 'null'::jsonb)
                WHERE digest <> $1 AND digest <> ALL($7) AND digest = ANY($8))
            DELETE FROM schema_versions.version WHERE digest <> $1 AND digest <> ALL($7) AND digest <> ALL($8)",
        );
        let Version { interface, basis, approved, kept_for } = applied;
        let settling = settling.bind(digest).bind(Json(interface)).bind(basis).bind(Json(approved)).bind(Json(kept_for));
        Ok(settling.bind(declared.into_iter().map(Id::to_string).collect_vec()).bind(needed.iter().collect_vec()).bind(former.iter().collect_vec()).execute(connection).await.map(drop)?)
    }
}
