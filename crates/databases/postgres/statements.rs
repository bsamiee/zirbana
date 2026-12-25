use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgDatabaseError, PgErrorPosition, PgTypeInfo, PgTypeKind};
use sqlx::types::Json;
use sqlx::{Either, Executor, PgConnection, SqlSafeStr, SqlStr, Statement, TypeInfo};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Type {
    pub schema: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub data_type: Type,
    pub is_nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    pub name: String,
    pub parameters: Vec<Type>,
    pub columns: Vec<Column>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum DescribeError {
    #[error("PostgreSQL refused `{name}`{}: {} (SQLSTATE {})", .position.map_or_else(String::new, |at| format!(" at line {}, column {}", at.line, at.column)), .error.message(), .error.code())]
    Rejected { name: String, position: Option<Position>, error: Box<PgDatabaseError> },
    #[error("could not describe PostgreSQL statement `{name}`: {error}")]
    Unavailable { name: String, error: Box<sqlx::Error> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn describe(connection: &mut PgConnection, name: &str, sql: impl SqlSafeStr + Send) -> Result<Description, DescribeError> {
    let sql = sql.into_sql_str();
    let (parameters, columns) = describe_statement(connection, sql.clone()).await.map_err(|source| DescribeError::new(name, sql.as_str(), source))?;
    Ok(Description { name: name.to_owned(), parameters, columns })
}

impl DescribeError {
    fn new(name: &str, sql: &str, source: sqlx::Error) -> Self {
        let unavailable = |error| Self::Unavailable { name: name.to_owned(), error: Box::new(error) };
        let sqlx::Error::Database(database) = source else { return unavailable(source) };
        match database.try_downcast::<PgDatabaseError>() {
            Ok(error) => {
                let position = match error.position() {
                    Some(PgErrorPosition::Original(at)) => Some(Position::in_statement(sql, at)),
                    _ => None,
                };
                Self::Rejected { name: name.to_owned(), position, error }
            }
            Err(other) => unavailable(sqlx::Error::Database(other)),
        }
    }
}

impl Position {
    fn in_statement(sql: &str, at: usize) -> Self {
        sql.chars().take(at.saturating_sub(1)).fold(Self { line: 1, column: 1 }, |position, character| match character {
            '\n' => Self { line: position.line + 1, column: 1 },
            _ => Self { column: position.column + 1, ..position },
        })
    }
}

fn wire_oid(kind: &PgTypeInfo) -> Result<Oid, sqlx::Error> {
    match kind.kind() {
        PgTypeKind::Domain(base) => wire_oid(base),
        _ => kind.oid().ok_or_else(|| sqlx::Error::TypeNotFound { type_name: kind.name().to_owned() }),
    }
}

fn may_add_nulls(sql: &str) -> bool {
    const PRODUCERS: [&str; 9] = ["left", "right", "full", "grouping", "rollup", "cube", "merge", "old", "new"];
    sql.split(|character: char| !character.is_alphanumeric() && character != '_').any(|word| PRODUCERS.iter().any(|producer| word.eq_ignore_ascii_case(producer)))
}

async fn describe_statement(connection: &mut PgConnection, sql: SqlStr) -> Result<(Vec<Type>, Vec<Column>), sqlx::Error> {
    let may_add_nulls = may_add_nulls(sql.as_str());
    let statement = (&mut *connection).prepare(sql).await?;
    let parameters = match statement.parameters() {
        Some(Either::Left(types)) => Ok(types),
        Some(Either::Right(_)) | None => Err(sqlx::Error::Protocol("PostgreSQL returned no parameter types for the prepared statement".to_owned())),
    }?;
    let columns = statement.columns();
    let types = parameters.iter().chain(columns.iter().map(sqlx::Column::type_info)).map(wire_oid).collect::<Result<HashSet<_>, _>>()?;
    if types.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let (Json(types), required) = sqlx::query_as::<_, (Json<BTreeMap<u32, Type>>, Vec<bool>)>(
        "SELECT (SELECT pg_catalog.jsonb_object_agg(t.oid, pg_catalog.jsonb_build_object('schema', n.nspname, 'name', t.typname))
                 FROM pg_catalog.pg_type t JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) t.typnamespace WHERE t.oid OPERATOR(pg_catalog.=) ANY($1)),
                ARRAY(SELECT coalesce(a.attnotnull, false) AND NOT EXISTS (
                          SELECT FROM pg_catalog.pg_constraint c WHERE c.conrelid OPERATOR(pg_catalog.=) o.relation AND c.contype OPERATOR(pg_catalog.=) 'n'
                              AND NOT c.convalidated AND o.attribute OPERATOR(pg_catalog.=) ANY(c.conkey))
                      FROM ROWS FROM (pg_catalog.unnest($2::oid[]), pg_catalog.unnest($3::int2[])) WITH ORDINALITY o(relation, attribute, position)
                      LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) o.relation AND a.attnum OPERATOR(pg_catalog.=) o.attribute ORDER BY o.position)",
    )
    .bind(types.into_iter().collect::<Vec<_>>())
    .bind(columns.iter().map(|column| column.relation_id().unwrap_or_default()).collect::<Vec<_>>())
    .bind(columns.iter().map(|column| column.relation_attribute_no().unwrap_or_default()).collect::<Vec<_>>())
    .fetch_one(connection)
    .await?;
    let data_type = |kind: &PgTypeInfo| types.get(&wire_oid(kind)?.0).cloned().ok_or_else(|| sqlx::Error::TypeNotFound { type_name: kind.name().to_owned() });
    let parameters = parameters.iter().map(data_type).collect::<Result<_, sqlx::Error>>()?;
    let columns = columns
        .iter()
        .zip(required)
        .map(|(column, is_required)| Ok(Column { name: sqlx::Column::name(column).to_owned(), data_type: data_type(sqlx::Column::type_info(column))?, is_nullable: may_add_nulls || !is_required }));
    Ok((parameters, columns.collect::<Result<_, sqlx::Error>>()?))
}
