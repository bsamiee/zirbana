use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::postgres::{PgDatabaseError, PgErrorPosition, PgTypeInfo, PgTypeKind};
use sqlx::postgres::types::Oid;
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
    #[error("could not describe PostgreSQL statement `{name}`")]
    Unavailable { name: String, source: Box<sqlx::Error> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn describe(connection: &mut PgConnection, name: &str, sql: impl SqlSafeStr + Send) -> Result<Description, DescribeError> {
    let sql = sql.into_sql_str();
    let (parameters, columns) = describe_statement(connection, sql.clone()).await.map_err(|source| DescribeError::new(name, sql.as_str(), source))?;
    Ok(Description { name: name.to_owned(), parameters, columns })
}

impl DescribeError {
    fn new(name: &str, sql: &str, source: sqlx::Error) -> Self {
        let unavailable = |error| Self::Unavailable { name: name.to_owned(), source: Box::new(error) };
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

async fn describe_statement(connection: &mut PgConnection, sql: SqlStr) -> Result<(Vec<Type>, Vec<Column>), sqlx::Error> {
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
    let qualified = sqlx::query_as::<_, (Oid, String, String)>(
            "SELECT pg_type.oid, pg_namespace.nspname::pg_catalog.text, pg_type.typname::pg_catalog.text
             FROM pg_catalog.pg_type
             JOIN pg_catalog.pg_namespace ON pg_namespace.oid OPERATOR(pg_catalog.=) pg_type.typnamespace
             WHERE pg_type.oid OPERATOR(pg_catalog.=) ANY($1)",
        )
        .bind(types.into_iter().collect::<Vec<_>>())
        .fetch_all(connection)
        .await?
        .into_iter()
        .map(|(oid, schema, name)| (oid, Type { schema, name }))
        .collect::<HashMap<_, _>>();
    let data_type = |kind: &PgTypeInfo| qualified.get(&wire_oid(kind)?).cloned().ok_or_else(|| sqlx::Error::TypeNotFound { type_name: kind.name().to_owned() });
    let parameters = parameters.iter().map(data_type).collect::<Result<_, sqlx::Error>>()?;
    let columns = columns
        .iter()
        .map(|column| Ok(Column { name: sqlx::Column::name(column).to_owned(), data_type: data_type(sqlx::Column::type_info(column))? }))
        .collect::<Result<_, sqlx::Error>>()?;
    Ok((parameters, columns))
}
