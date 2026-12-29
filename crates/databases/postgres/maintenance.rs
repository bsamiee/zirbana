use core::time::Duration;

use serde::Serialize;
use sqlx::{FromRow, PgConnection, postgres::types::Oid, types::Json};

use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::ownership::OwnershipComment;
use crate::server::{Server, execute, milliseconds};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExtensionIndex {
    pub name: String,
    pub extensions: Vec<String>,
    #[sqlx(try_from = "i64")]
    pub bytes: u64,
    pub is_outdated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, FromRow)]
pub struct VacuumPriority {
    pub table: String,
    pub score: f64,
    pub for_wraparound: bool,
    pub needs_vacuum: bool,
    pub needs_analyze: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub async fn extension_indexes(&self, database: &str) -> Result<Vec<ExtensionIndex>, PostgresError> {
        const INDEXES: &str = concat!(
            include_str!("maintenance/extension_indexes.sql"),
            "select index::regclass::text as name, array_agg(name order by name) as extensions, bytes, bool_or(is_outdated) as is_outdated
            from dependent group by index, bytes order by is_outdated desc, bytes desc, name"
        );
        let listing = self.with_cluster(database, None, async |connection| {
            let (_, mark) = OwnershipComment::read(&mut *connection, (database, self.owner)).await?;
            Ok(sqlx::query_as(INDEXES).bind(Json(mark.unwrap_or_default().extensions)).fetch_all(connection).await?)
        });
        listing.await
    }

    pub async fn vacuum_priorities(&self, database: &str) -> Result<Vec<VacuumPriority>, PostgresError> {
        let priorities = sqlx::query_as(
            "SELECT relid::regclass::text AS table, score, for_wraparound, do_vacuum AS needs_vacuum, do_analyze AS needs_analyze
             FROM pg_catalog.pg_stat_autovacuum_scores ORDER BY do_vacuum OR do_analyze DESC, score DESC, 1",
        );
        self.with_cluster(database, None, async |connection| Ok(priorities.fetch_all(connection).await?)).await
    }

    pub async fn rebuild_indexes(&self, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
        let rebuilding = self.with_cluster(database, None, async |connection| {
            match OwnershipComment::read(&mut *connection, (database, self.owner)).await? {
                (Claim::Own, _) => record_builds(&mut *connection, (database, self.owner)).await?,
                (Claim::Nobody | Claim::Another, _) => (),
            }
            rebuild(connection, database, indexes).await
        });
        rebuilding.await
    }

    pub async fn repack(&self, database: &str, table: &str, index: Option<&str>, lock_timeout: Duration) -> Result<(), PostgresError> {
        let repacking = self.with_cluster(database, None, async |connection| {
            execute(&mut *connection, format!("SET lock_timeout = {}", milliseconds(lock_timeout))).await?;
            for statement in sqlx::query_scalar(include_str!("maintenance/repack.sql")).bind(table).bind(index).fetch_all(&mut *connection).await? {
                change(connection, database, statement).await?;
            }
            Ok(())
        });
        repacking.await
    }
}

pub(crate) async fn record_builds(connection: &mut PgConnection, (database, owner): (&str, &str)) -> Result<(), sqlx::Error> {
    const BUILDS: &str = concat!(
        include_str!("maintenance/extension_indexes.sql"),
        "select coalesce(jsonb_object_agg(oid, jsonb_build_object('version', extversion, 'outdated_files',
            array(select file from dependent where dependent.extension = oid and is_outdated order by file))), '{}') from pg_extension"
    );
    let (_, mark) = OwnershipComment::read(&mut *connection, (database, owner)).await?;
    let mark = mark.unwrap_or_default();
    let Json(extensions) = sqlx::query_scalar(BUILDS).bind(Json(&mark.extensions)).fetch_one(&mut *connection).await?;
    let recorded = OwnershipComment { extensions, ..mark.clone() };
    if recorded == mark { Ok(()) } else { recorded.write(connection, database).await }
}

pub(crate) async fn refresh_collations(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let outdated = sqlx::query_as::<_, (Vec<String>, String)>(include_str!("maintenance/collations.sql")).fetch_one(&mut *connection);
    let (indexes, refresh) = outdated.await?;
    rebuild(connection, database, &indexes).await?;
    Ok(execute(connection, refresh).await?)
}

async fn rebuild(connection: &mut PgConnection, database: &str, indexes: &[String]) -> Result<(), PostgresError> {
    const TARGETS: &str = "
        SELECT coalesce(tree.relid, named.oid)::oid AS target FROM unnest($1::text[]::regclass[]) named(oid) LEFT JOIN LATERAL pg_partition_tree(named.oid) tree ON tree.isleaf
        LEFT JOIN pg_index i ON i.indexrelid = named.oid GROUP BY target, i.indisexclusion ORDER BY i.indisexclusion IS TRUE DESC, target";
    for target in sqlx::query_scalar::<_, Oid>(TARGETS).bind(indexes).fetch_all(&mut *connection).await? {
        for statement in sqlx::query_scalar(include_str!("maintenance/rebuild.sql")).bind(target).fetch_all(&mut *connection).await? {
            change(connection, database, statement).await?;
        }
    }
    Ok(())
}

pub(crate) async fn change(connection: &mut PgConnection, database: &str, statement: String) -> Result<(), PostgresError> {
    let changed = execute(connection, statement.clone()).await;
    changed.map_err(|source| PostgresError::SchemaApply { database: database.to_owned(), statement, source: Box::new(source.into()), remaining: None })
}
