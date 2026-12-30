use itertools::chain;
use serde::Deserialize;
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::errors::PostgresError;
use crate::hazards::split_path;
use crate::installation::QualifiedName;
use crate::server::{execute, identifier, literal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Stage {
    Attached,
    Detaching,
    Detached,
    Unrelated,
}

#[derive(Debug)]
pub(crate) struct Change<'table> {
    pub(crate) partition: &'table QualifiedName,
    statements: Vec<String>,
}

impl<'table> Change<'table> {
    pub(super) fn retirement(parent: &QualifiedName, partition: &'table QualifiedName, stage: Stage) -> Self {
        let mark = serde_json::json!({ "retired_from": parent }).to_string();
        let marking = format!("COMMENT ON TABLE {} IS {}", partition.sql(), literal(&mark));
        Self { partition, statements: chain!([marking], detachment(parent, partition, stage)).collect() }
    }

    pub(super) fn completion(parent: &QualifiedName, partition: &'table QualifiedName) -> Self { Self { partition, statements: detachment(parent, partition, Stage::Detaching).into_iter().collect() } }

    pub(super) fn retention(partition: &'table QualifiedName) -> Self { Self { partition, statements: vec![format!("COMMENT ON TABLE {} IS NULL", partition.sql())] } }

    pub(crate) async fn apply(self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        for statement in self.statements {
            execute(connection, statement).await?;
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Retirement {
    pub(crate) partition: QualifiedName,
    pub(crate) parent: QualifiedName,
    pub(crate) is_attached: bool,
}

impl Retirement {
    pub(crate) async fn read_all(connection: &mut PgConnection) -> Result<Vec<Self>, sqlx::Error> {
        let retirements = sqlx::query_scalar::<_, Json<Self>>(include_str!("retirements.sql")).fetch_all(connection).await?;
        Ok(retirements.into_iter().map(|Json(retirement)| retirement).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl QualifiedName {
    pub(crate) fn from_sql(path: &str) -> Option<Self> {
        let unquoted = |part: &str| part.strip_prefix('"').and_then(|part| part.strip_suffix('"')).map_or_else(|| part.to_owned(), |quoted| quoted.replace("\"\"", "\""));
        split_path(path).map(|[schema, name, _]| Self { schema: unquoted(schema), name: unquoted(name) })
    }

    pub(crate) fn sql(&self) -> String { format!("{}.{}", identifier(&self.schema), identifier(&self.name)) }
}

pub async fn retire(connection: &mut PgConnection, parent: &QualifiedName, partition: &QualifiedName) -> Result<(), PostgresError> {
    const STAGE: &str = "
        SELECT to_json(CASE WHEN inhdetachpending THEN 'detaching' WHEN inhrelid IS NOT NULL THEN 'attached' WHEN description::jsonb -> 'retired_from' = $3 THEN 'detached' ELSE 'unrelated' END)
        FROM pg_catalog.pg_class c LEFT JOIN pg_catalog.pg_inherits ON inhrelid = c.oid AND inhparent = to_regclass($1)
        CROSS JOIN LATERAL (SELECT CASE WHEN text IS JSON OBJECT THEN text END FROM obj_description(c.oid, 'pg_class') text) mark(description) WHERE c.oid = to_regclass($2)";
    let stage = sqlx::query_scalar::<_, Json<Stage>>(STAGE).bind(parent.sql()).bind(partition.sql()).bind(Json(parent)).fetch_optional(&mut *connection).await?;
    match stage {
        None => Ok(()),
        Some(Json(Stage::Unrelated)) => Err(PostgresError::refused(format_args!("table `{partition}`"), format_args!("is no partition of `{parent}`"))),
        Some(Json(stage)) => {
            Change::retirement(parent, partition, stage).apply(&mut *connection).await?;
            drop_retired(connection, partition).await
        }
    }
}

pub async fn retiring(connection: &mut PgConnection, parent: &QualifiedName) -> Result<Vec<QualifiedName>, PostgresError> {
    let retirements = Retirement::read_all(connection).await?;
    Ok(retirements.into_iter().filter(|retirement| retirement.parent == *parent).map(|retirement| retirement.partition).collect())
}

pub(crate) async fn drop_retired(connection: &mut PgConnection, partition: &QualifiedName) -> Result<(), PostgresError> {
    Ok(execute(connection, format!("DROP TABLE IF EXISTS {}", partition.sql())).await?)
}

fn detachment(parent: &QualifiedName, partition: &QualifiedName, stage: Stage) -> Option<String> {
    let completion = match stage {
        Stage::Attached => "CONCURRENTLY",
        Stage::Detaching => "FINALIZE",
        Stage::Detached | Stage::Unrelated => return None,
    };
    Some(format!("ALTER TABLE {} DETACH PARTITION {} {completion}", parent.sql(), partition.sql()))
}
