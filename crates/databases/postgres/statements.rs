use std::collections::{BTreeMap, HashSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgColumn, PgDatabaseError, PgErrorPosition, PgStatement, PgTypeInfo};
use sqlx::types::Json;
use sqlx::{Either, Executor, PgConnection, SqlSafeStr, Statement, TypeInfo};
use validated::Validated;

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
    #[error("could not read the types and constraints of the described PostgreSQL statements: {error}")]
    Catalog { error: Box<sqlx::Error> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn describe(connection: &mut PgConnection, name: &str, sql: impl SqlSafeStr + Send) -> Result<Description, DescribeError> {
    let parsed = [(name, parse(connection, name, sql).await?)];
    let catalog = Catalog::read(connection, &parsed).await?;
    let [statement] = &parsed;
    catalog.description(statement)
}

pub async fn describe_all<'query>(connection: &mut PgConnection, statements: impl IntoIterator<Item = (&'query str, impl SqlSafeStr + Send)>) -> Result<Vec<Description>, NEVec<DescribeError>> {
    let mut parsed = Vec::new();
    for (name, sql) in statements {
        match parse(connection, name, sql).await {
            Ok(statement) => parsed.push(Ok((name, statement))),
            Err(refusal @ DescribeError::Rejected { .. }) => parsed.push(Err(refusal)),
            Err(failure) => return Err(NEVec::new(failure)),
        }
    }
    let parsed = parsed.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
    let catalog = Catalog::read(connection, &parsed).await.map_err(NEVec::new)?;
    parsed.iter().map(|statement| catalog.description(statement)).collect::<Validated<Vec<_>, _>>().ok()
}

async fn parse(connection: &mut PgConnection, name: &str, sql: impl SqlSafeStr + Send) -> Result<PgStatement, DescribeError> {
    let sql = sql.into_sql_str();
    connection.prepare(sql.clone()).await.map_err(|source| DescribeError::new(name, sql.as_str(), source))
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

// --- [CATALOG]

struct Catalog {
    types: BTreeMap<u32, Type>,
    required: HashSet<(Oid, i16)>,
}

impl Catalog {
    async fn read(connection: &mut PgConnection, statements: &[(&str, PgStatement)]) -> Result<Self, DescribeError> {
        let columns = statements.iter().flat_map(|(_, statement)| statement.columns());
        let types = statements.iter().flat_map(|(_, statement)| parameters(statement)).chain(columns.clone().map(sqlx::Column::type_info)).filter_map(PgTypeInfo::oid);
        let (relations, attributes): (Vec<_>, Vec<_>) = columns.filter_map(origin).unique().unzip();
        let query = sqlx::query_as::<_, (Json<BTreeMap<u32, Type>>, Vec<(Oid, i16)>)>(include_str!("statements.sql")).bind(types.unique().collect_vec()).bind(relations).bind(attributes);
        let (Json(types), required) = query.fetch_one(connection).await.map_err(|error| DescribeError::Catalog { error: Box::new(error) })?;
        Ok(Self { types, required: required.into_iter().collect() })
    }

    fn description(&self, (name, statement): &(&str, PgStatement)) -> Result<Description, DescribeError> {
        let data_type = |kind: &PgTypeInfo| {
            let known = kind.oid().and_then(|oid| self.types.get(&oid.0)).cloned();
            known.ok_or_else(|| DescribeError::Unavailable { name: (*name).to_owned(), error: Box::new(sqlx::Error::TypeNotFound { type_name: kind.name().to_owned() }) })
        };
        let may_add_nulls = may_add_nulls(statement.sql().as_str());
        let columns = statement.columns().iter().map(|column| {
            let is_required = origin(column).is_some_and(|origin| self.required.contains(&origin));
            Ok(Column { name: sqlx::Column::name(column).to_owned(), data_type: data_type(sqlx::Column::type_info(column))?, is_nullable: may_add_nulls || !is_required })
        });
        let columns = columns.collect::<Result<_, DescribeError>>()?;
        Ok(Description { name: (*name).to_owned(), parameters: parameters(statement).iter().map(data_type).collect::<Result<_, _>>()?, columns })
    }
}

fn parameters(statement: &PgStatement) -> &[PgTypeInfo] { statement.parameters().and_then(Either::left).unwrap_or_default() }

fn origin(column: &PgColumn) -> Option<(Oid, i16)> { column.relation_id().zip(column.relation_attribute_no()) }

fn may_add_nulls(sql: &str) -> bool {
    const PRODUCERS: [(&str, [&str; 3]); 3] = [("join", ["left", "right", "full"]), ("group", ["grouping", "rollup", "cube"]), ("returning", ["old", "new", "merge"])];
    let holds = |keyword: &str| sql.split(|character: char| !character.is_alphanumeric() && character != '_').any(|word| word.eq_ignore_ascii_case(keyword));
    PRODUCERS.iter().any(|(clause, producers)| holds(clause) && producers.iter().any(|producer| holds(producer)))
}
