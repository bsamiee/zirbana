use core::{fmt, iter};
use std::{collections::HashMap, io::ErrorKind};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::postgres::{PgColumn, PgErrorPosition, PgStatement, PgTypeInfo, PgTypeKind};
use sqlx::{AssertSqlSafe, Connection, Either, Executor, PgConnection, SqlSafeStr, Statement, TypeInfo, types::Json};

use self::query_tree::{Definitions, Nullability, Query, Target};
use crate::errors::{PostgresError, format_query_error, kind, postgres_error};
use crate::installation::QualifiedName;
use crate::server::{execute, rolled_back};

// --- [MODULES] -------------------------------------------------------------------------

mod query_tree;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DATA_TYPES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    BuiltIn(BuiltIn),
    Array(Box<Self>),
    Domain { name: QualifiedName, base: Box<Self>, is_nullable: bool },
    Enumeration { name: QualifiedName, labels: Vec<String> },
    Composite { name: QualifiedName, fields: Vec<Field> },
    Range { name: QualifiedName, subtype: Box<Self> },
    Other(QualifiedName),
}

impl Type {
    pub fn base(&self) -> &Self {
        match self {
            Self::Domain { base, .. } => base.base(),
            Self::BuiltIn(_) | Self::Array(_) | Self::Enumeration { .. } | Self::Composite { .. } | Self::Range { .. } | Self::Other(_) => self,
        }
    }

    pub fn is_nullable(&self) -> bool {
        match self {
            Self::Domain { base, is_nullable, .. } => *is_nullable && base.is_nullable(),
            Self::BuiltIn(_) | Self::Array(_) | Self::Enumeration { .. } | Self::Composite { .. } | Self::Range { .. } | Self::Other(_) => true,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BuiltIn(built_in) => write!(f, "{built_in}"),
            Self::Array(element) => write!(f, "{element}[]"),
            Self::Domain { name, .. } | Self::Enumeration { name, .. } | Self::Composite { name, .. } | Self::Range { name, .. } | Self::Other(name) => write!(f, "{name}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum BuiltIn {
    Bool,
    Bytea,
    Char,
    Name,
    Text,
    Bpchar,
    Varchar,
    Bit,
    Varbit,
    Int2,
    Int4,
    Int8,
    Oid,
    Float4,
    Float8,
    Money,
    Numeric(Option<Digits>),
    Date,
    Time,
    Timetz,
    Timestamp,
    Timestamptz,
    Interval,
    Uuid,
    Inet,
    Cidr,
    Macaddr,
    Macaddr8,
    Json,
    Jsonb,
    Jsonpath,
    Xml,
    Tsvector,
    Tsquery,
    Point,
    Line,
    Lseg,
    Box,
    Path,
    Polygon,
    Circle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digits {
    pub precision: u16,
    pub scale: i16,
}

impl Digits {
    fn from_modifier(modifier: i32) -> Option<Self> {
        const VARHDRSZ: i32 = 4;
        const UNSCALED_BITS: u32 = i32::BITS - 11;
        let packed = modifier.checked_sub(VARHDRSZ)?;
        Some(Self { precision: u16::try_from(packed >> u16::BITS).ok()?, scale: i16::try_from((packed << UNSCALED_BITS) >> UNSCALED_BITS).ok()? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub data_type: Type,
}

// --- [DESCRIPTIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub data_type: Type,
    pub is_nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    pub name: String,
    pub sql: String,
    pub parameters: Vec<Type>,
    pub columns: Vec<Column>,
}

#[derive(Debug)]
pub struct Descriptions {
    pub statements: Vec<Description>,
    pub rejections: Vec<DescribeError>,
}

// --- [FAILURES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display("line {line}, column {column}")]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

impl Position {
    fn new(error: &sqlx::Error, sql: &str) -> Option<Self> {
        let PgErrorPosition::Original(character) = postgres_error(error)?.position()? else { return None };
        let before = sql.char_indices().nth(character.checked_sub(1)?).map_or(sql, |(at, _)| sql.split_at(at).0);
        let line = before.rsplit_once('\n').map_or(before, |(_, line)| line);
        Some(Self { line: before.matches('\n').count() + 1, column: line.chars().count() + 1 })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("PostgreSQL could not describe `{name}`{}: {}", .position.map_or_default(|position| format!(" at {position}")), format_query_error(error))]
pub struct DescribeError {
    pub name: String,
    pub position: Option<Position>,
    pub error: Box<sqlx::Error>,
}

// --- [CATALOG]

#[derive(Deserialize)]
struct CatalogType {
    #[serde(flatten)]
    name: QualifiedName,
    modifier: Option<i32>,
    is_nullable: bool,
    field_modifiers: Vec<Option<i32>>,
}

#[derive(Deserialize)]
struct Catalog {
    types: HashMap<u32, CatalogType>,
    definitions: Definitions,
}

impl Catalog {
    async fn read(connection: &mut PgConnection, statement: &PgStatement, tree: Option<&str>) -> Result<Self, sqlx::Error> {
        let types = iter::chain(parameters(statement), statement.columns().iter().map(sqlx::Column::type_info)).filter_map(PgTypeInfo::oid).collect_vec();
        let origins = statement.columns().iter().filter_map(PgColumn::relation_id).collect_vec();
        let Json(catalog) = sqlx::query_scalar(include_str!("statements.sql")).bind(types).bind(origins).bind(tree).fetch_one(connection).await?;
        Ok(catalog)
    }

    fn data_type(&self, type_info: &PgTypeInfo, modifier: Option<i32>) -> Result<Type, sqlx::Error> {
        let catalog_type = type_info.oid().and_then(|oid| self.types.get(&oid.0)).ok_or_else(|| sqlx::Error::TypeNotFound { type_name: type_info.name().to_owned() })?;
        let name = catalog_type.name.clone();
        Ok(match type_info.kind() {
            PgTypeKind::Array(element) => Type::Array(Box::new(self.data_type(element, modifier)?)),
            PgTypeKind::Domain(base) => Type::Domain { name, base: Box::new(self.data_type(base, catalog_type.modifier)?), is_nullable: catalog_type.is_nullable },
            PgTypeKind::Enum(labels) => Type::Enumeration { name, labels: labels.to_vec() },
            PgTypeKind::Range(subtype) => Type::Range { name, subtype: Box::new(self.data_type(subtype, None)?) },
            PgTypeKind::Composite(fields) => {
                let fields = iter::zip(fields.iter(), &catalog_type.field_modifiers).map(|((label, field), &modifier)| Ok(Field { name: label.clone(), data_type: self.data_type(field, modifier)? }));
                Type::Composite { name, fields: fields.collect::<Result<_, sqlx::Error>>()? }
            }
            PgTypeKind::Simple | PgTypeKind::Pseudo => match name.name.parse().ok().filter(|_| name.schema == "pg_catalog") {
                Some(BuiltIn::Numeric(_)) => Type::BuiltIn(BuiltIn::Numeric(modifier.and_then(Digits::from_modifier))),
                Some(built_in) => Type::BuiltIn(built_in),
                None => Type::Other(name),
            },
        })
    }
}

impl Description {
    async fn read(connection: &mut PgConnection, name: &str, sql: &str) -> Result<Self, sqlx::Error> {
        let mut transaction = connection.begin().await?;
        let prepared = transaction.prepare(AssertSqlSafe(sql.to_owned()).into_sql_str()).await;
        let statement = rolled_back(transaction, prepared).await?;
        let tree = query_tree(&mut *connection, &statement).await?;
        let catalog = Catalog::read(connection, &statement, tree.as_deref()).await?;
        let query = tree.as_deref().map(Query::parse).transpose().map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
        let targets = query.iter().flat_map(|query| query.described(&catalog.definitions)).chain(iter::repeat(Target::default()));
        let columns = iter::zip(statement.columns(), targets).map(|(column, Target { type_modifier, nullability })| {
            let origin = || catalog.definitions.attribute(column.relation_id()?.0, column.relation_attribute_no()?)?.modifier;
            let data_type = catalog.data_type(sqlx::Column::type_info(column), type_modifier.or_else(origin))?;
            Ok(Column { name: sqlx::Column::name(column).to_owned(), data_type, is_nullable: nullability != Nullability::Nonnullable })
        });
        let columns = columns.collect::<Result<_, sqlx::Error>>()?;
        let parameters = parameters(&statement).iter().map(|parameter| catalog.data_type(parameter, None)).collect::<Result<_, _>>()?;
        Ok(Self { name: name.to_owned(), sql: sql.to_owned(), parameters, columns })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn describe(connection: &mut PgConnection, statements: impl IntoIterator<Item = (String, String)>) -> Result<Descriptions, PostgresError> {
    let mut outcomes = Vec::new();
    for (name, sql) in statements {
        let described = Description::read(connection, &name, &sql).await;
        match described.map_err(|error| DescribeError { name, position: Position::new(&error, &sql), error: Box::new(error) }) {
            Err(failure) if !is_rejection(&failure.error) => return Err(failure.into()),
            outcome => outcomes.push(outcome),
        }
    }
    let (statements, rejections) = outcomes.into_iter().partition_result();
    Ok(Descriptions { statements, rejections })
}

async fn query_tree(connection: &mut PgConnection, statement: &PgStatement) -> Result<Option<String>, sqlx::Error> {
    const FUNCTION: &str = "
        SELECT format(E'SET TRANSACTION READ WRITE; CREATE FUNCTION pg_temp.described(%s) RETURNS SETOF record LANGUAGE sql BEGIN ATOMIC %s\\n; END',
                      string_agg(format_type(type, NULL), ', ' ORDER BY number), $2)
        FROM unnest($1) WITH ORDINALITY parameter(type, number)";
    const BODY: &str = "SELECT prosqlbody::text FROM pg_catalog.pg_proc WHERE pronamespace = pg_my_temp_schema() AND proname = 'described'";
    let [_, ..] = statement.columns() else { return Ok(None) };
    let types = parameters(statement).iter().filter_map(PgTypeInfo::oid).collect_vec();
    let function = sqlx::query_scalar(FUNCTION).bind(types).bind(statement.sql().as_str()).fetch_one(&mut *connection).await?;
    let mut transaction = connection.begin().await?;
    let creating = async {
        execute(&mut transaction, function).await?;
        sqlx::query_scalar::<_, String>(BODY).fetch_one(&mut *transaction).await
    };
    let body = creating.await;
    match rolled_back(transaction, body).await {
        Err(error) if is_rejection(&error) => Ok(None),
        body => body.map(Some),
    }
}

fn is_rejection(error: &sqlx::Error) -> bool { postgres_error(error).is_some() && matches!(kind(error), ErrorKind::InvalidInput | ErrorKind::PermissionDenied) }

fn parameters(statement: &PgStatement) -> &[PgTypeInfo] { statement.parameters().and_then(Either::left).unwrap_or_default() }
