use core::{iter, slice};
use std::collections::{BTreeMap, HashMap};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgColumn, PgConnectOptions, PgDatabaseError, PgErrorPosition, PgStatement, PgTypeInfo, PgTypeKind};
use sqlx::{AssertSqlSafe, Connection, Either, Executor, PgConnection, SqlSafeStr, Statement, TypeInfo, types::Json};

use self::query_tree::{Target, relations, targets};
use crate::errors::{Cause, PostgresError, format_postgres_error, format_query_error};
use crate::server::execute;

// --- [MODULES] -------------------------------------------------------------------------

mod query_tree;

// --- [VALUES] --------------------------------------------------------------------------

const UNKNOWN: i32 = -1;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DESCRIPTIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    BuiltIn(BuiltIn),
    Array(Box<Self>),
    Domain { name: TypeName, base: Box<Self>, is_required: bool },
    Enumeration { name: TypeName, labels: Vec<String> },
    Composite { name: TypeName, fields: Vec<Field> },
    Range { name: TypeName, bound: Box<Self> },
    Other(TypeName),
}

impl Type {
    #[must_use]
    pub fn is_required(&self) -> bool {
        match self {
            Self::Domain { base, is_required, .. } => *is_required || base.is_required(),
            Self::BuiltIn(_) | Self::Array(_) | Self::Enumeration { .. } | Self::Composite { .. } | Self::Range { .. } | Self::Other(_) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::EnumString, strum::IntoStaticStr)]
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
        const HEADER: i32 = 4;
        const UNUSED_BITS: u32 = 5;
        let [high, low, scale @ ..] = modifier.checked_sub(HEADER).filter(|packed| !packed.is_negative())?.to_be_bytes();
        Some(Self { precision: u16::from_be_bytes([high, low]), scale: (u16::from_be_bytes(scale) << UNUSED_BITS).cast_signed() >> UNUSED_BITS })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeName {
    pub schema: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub data_type: Type,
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

#[derive(Debug)]
pub struct Descriptions {
    pub statements: Vec<(String, Description)>,
    pub refusals: Vec<DescribeError>,
}

// --- [FAILURES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

impl Position {
    fn in_statement(sql: &str, at: usize) -> Self {
        sql.chars().take(at.saturating_sub(1)).fold(Self { line: 1, column: 1 }, |position, character| match character {
            '\n' => Self { line: position.line + 1, column: 1 },
            _ => Self { column: position.column + 1, ..position },
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DescribeError {
    #[error("PostgreSQL refused `{name}`{}: {}", .position.map_or_else(String::new, |at| format!(" at line {}, column {}", at.line, at.column)), format_postgres_error(error))]
    Rejected { name: String, position: Option<Position>, error: Box<PgDatabaseError> },
    #[error("could not describe PostgreSQL statement `{name}`: {}", format_query_error(error))]
    Unavailable { name: String, error: Box<sqlx::Error> },
    #[error("could not read the types and constraints of the described PostgreSQL statements: {}", format_query_error(error))]
    Catalog { error: Box<sqlx::Error> },
}

// --- [CATALOG]

#[derive(Deserialize)]
struct TypeRow {
    #[serde(flatten)]
    name: TypeName,
    modifier: i32,
    is_required: bool,
    field_modifiers: Vec<i32>,
}

struct Attribute {
    modifier: i32,
    is_required: bool,
    is_only_stated: bool,
}

struct Parsed<'query> {
    name: &'query str,
    statement: PgStatement,
    query_tree: Option<String>,
}

struct Catalog {
    types: BTreeMap<u32, TypeRow>,
    attributes: HashMap<(Oid, i16), Attribute>,
}

impl Catalog {
    async fn read(connection: &mut PgConnection, statements: &[Parsed<'_>]) -> Result<Self, DescribeError> {
        let columns = statements.iter().flat_map(|parsed| parsed.statement.columns());
        let described = statements.iter().flat_map(|parsed| parameters(&parsed.statement)).chain(columns.clone().map(sqlx::Column::type_info)).flat_map(components);
        let oids = described.filter_map(PgTypeInfo::oid).unique().collect_vec();
        let analyzed = statements.iter().filter_map(|parsed| parsed.query_tree.as_deref()).flat_map(relations).map(Oid);
        let tables = columns.filter_map(origin).map(|(table, _)| table).chain(analyzed).unique().collect_vec();
        let query = sqlx::query_as::<_, (Json<BTreeMap<u32, TypeRow>>, Vec<(Oid, i16, i32, bool, bool)>)>(include_str!("statements.sql")).bind(oids).bind(tables);
        let (Json(types), attributes) = query.fetch_one(connection).await.map_err(|error| DescribeError::Catalog { error: Box::new(error) })?;
        let attributes = attributes.into_iter().map(|(relation, number, modifier, is_required, is_only_stated)| ((relation, number), Attribute { modifier, is_required, is_only_stated }));
        Ok(Self { types, attributes: attributes.collect() })
    }

    fn data_type(&self, described: &PgTypeInfo, modifier: i32) -> Result<Type, sqlx::Error> {
        let row = described.oid().and_then(|oid| self.types.get(&oid.0)).ok_or_else(|| sqlx::Error::TypeNotFound { type_name: described.name().to_owned() })?;
        let name = row.name.clone();
        Ok(match described.kind() {
            PgTypeKind::Array(element) => Type::Array(Box::new(self.data_type(element, modifier)?)),
            PgTypeKind::Domain(base) => Type::Domain { name, base: Box::new(self.data_type(base, row.modifier)?), is_required: row.is_required },
            PgTypeKind::Enum(labels) => Type::Enumeration { name, labels: labels.to_vec() },
            PgTypeKind::Range(bound) => Type::Range { name, bound: Box::new(self.data_type(bound, UNKNOWN)?) },
            PgTypeKind::Composite(fields) => {
                let fields = iter::zip(fields.iter(), &row.field_modifiers).map(|((label, field), &declared)| Ok(Field { name: label.clone(), data_type: self.data_type(field, declared)? }));
                Type::Composite { name, fields: fields.collect::<Result<_, sqlx::Error>>()? }
            }
            PgTypeKind::Simple | PgTypeKind::Pseudo => match name.name.parse().ok().filter(|_| name.schema == "pg_catalog") {
                Some(BuiltIn::Numeric(_)) => Type::BuiltIn(BuiltIn::Numeric(Digits::from_modifier(modifier))),
                Some(built_in) => Type::BuiltIn(built_in),
                None => Type::Other(name),
            },
        })
    }

    fn description(&self, Parsed { name, statement, query_tree }: &Parsed<'_>) -> Result<Description, DescribeError> {
        let data_type = |described: &PgTypeInfo, modifier| self.data_type(described, modifier).map_err(|error| DescribeError::Unavailable { name: (*name).to_owned(), error: Box::new(error) });
        let is_enforced = |table: u32, column: i16| self.attributes.get(&(Oid(table), column)).is_some_and(|attribute| attribute.is_required);
        let is_believed = |table: u32, column: i16| self.attributes.get(&(Oid(table), column)).is_some_and(|attribute| attribute.is_required || attribute.is_only_stated);
        let analyzed = query_tree.iter().flat_map(|tree| targets(tree, &is_enforced, &is_believed)).chain(iter::repeat(Target::default()));
        let columns = iter::zip(statement.columns(), analyzed).map(|(column, Target { modifier, is_required })| {
            let stored = || origin(column).and_then(|origin| self.attributes.get(&origin)).map(|attribute| attribute.modifier);
            Ok(Column { name: sqlx::Column::name(column).to_owned(), data_type: data_type(sqlx::Column::type_info(column), modifier.or_else(stored).unwrap_or(UNKNOWN))?, is_nullable: !is_required })
        });
        let columns = columns.collect::<Result<_, DescribeError>>()?;
        Ok(Description { name: (*name).to_owned(), parameters: parameters(statement).iter().map(|parameter| data_type(parameter, UNKNOWN)).collect::<Result<_, _>>()?, columns })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn describe(connection: &mut PgConnection, name: &str, sql: impl SqlSafeStr + Send) -> Result<Description, DescribeError> {
    let parsed = parse(connection, name, sql).await?;
    Catalog::read(connection, slice::from_ref(&parsed)).await?.description(&parsed)
}

pub async fn describe_named(options: &PgConnectOptions, statements: BTreeMap<String, String>) -> Result<Descriptions, PostgresError> {
    const LIMIT: &str = "15s";
    let options = options.clone().statement_cache_capacity(0).options([("statement_timeout", LIMIT), ("lock_timeout", LIMIT)]);
    let mut connection = PgConnection::connect_with(&options).await?;
    let (mut parsed, mut refusals) = (Vec::new(), Vec::new());
    for (name, sql) in &statements {
        match parse(&mut connection, name, AssertSqlSafe(sql.as_str())).await {
            Ok(statement) => parsed.push(statement),
            Err(refusal @ DescribeError::Rejected { .. }) => refusals.push(refusal),
            Err(failure @ (DescribeError::Unavailable { .. } | DescribeError::Catalog { .. })) => return Err(failure.into()),
        }
    }
    let catalog = Catalog::read(&mut connection, &parsed).await?;
    let described = parsed.iter().map(|query| Ok((query.statement.sql().as_str().to_owned(), catalog.description(query)?)));
    let described = described.collect::<Result<_, DescribeError>>()?;
    connection.close().await?;
    Ok(Descriptions { statements: described, refusals })
}

async fn parse<'query>(connection: &mut PgConnection, name: &'query str, sql: impl SqlSafeStr + Send) -> Result<Parsed<'query>, DescribeError> {
    let sql = sql.into_sql_str();
    let preparing = connection.prepare(sql.clone()).await;
    let statement = preparing.map_err(|source| match (Cause::from(&source), source) {
        (Cause::Refused | Cause::Forbidden, sqlx::Error::Database(answer)) => {
            let error = answer.downcast::<PgDatabaseError>();
            let position = match error.position() {
                Some(PgErrorPosition::Original(at)) => Some(Position::in_statement(sql.as_str(), at)),
                _ => None,
            };
            DescribeError::Rejected { name: name.to_owned(), position, error }
        }
        (_, source) => DescribeError::Unavailable { name: name.to_owned(), error: Box::new(source) },
    })?;
    let query_tree = analyze(connection, &statement).await.map_err(|error| DescribeError::Unavailable { name: name.to_owned(), error: Box::new(error) })?;
    Ok(Parsed { name, statement, query_tree })
}

async fn analyze(connection: &mut PgConnection, statement: &PgStatement) -> Result<Option<String>, sqlx::Error> {
    const FUNCTION: &str = "
        SELECT format(E'SET TRANSACTION READ WRITE; CREATE FUNCTION pg_temp.described(%s) RETURNS SETOF record LANGUAGE sql BEGIN ATOMIC %s\\n; END',
                      string_agg(format_type(type, NULL), ', ' ORDER BY number), $2)
        FROM unnest($1) WITH ORDINALITY parameter(type, number)";
    const TREE: &str = "SELECT prosqlbody::text FROM pg_catalog.pg_proc WHERE pronamespace = pg_my_temp_schema() AND proname = 'described'";
    let [_, ..] = statement.columns() else { return Ok(None) };
    let types = parameters(statement).iter().filter_map(PgTypeInfo::oid).collect_vec();
    let function = sqlx::query_scalar::<_, String>(FUNCTION).bind(types).bind(statement.sql().as_str()).fetch_one(&mut *connection).await?;
    let mut transaction = connection.begin().await?;
    let reading = async {
        execute(&mut transaction, function).await?;
        sqlx::query_scalar::<_, String>(TREE).fetch_one(&mut *transaction).await
    };
    let read = reading.await;
    transaction.rollback().await?;
    match read {
        Err(source) if matches!(Cause::from(&source), Cause::Refused | Cause::Forbidden) => Ok(None),
        read => read.map(Some),
    }
}

fn parameters(statement: &PgStatement) -> &[PgTypeInfo] { statement.parameters().and_then(Either::left).unwrap_or_default() }

fn components(described: &PgTypeInfo) -> Vec<&PgTypeInfo> {
    let nested = match described.kind() {
        PgTypeKind::Array(inner) | PgTypeKind::Domain(inner) | PgTypeKind::Range(inner) => components(inner),
        PgTypeKind::Composite(fields) => fields.iter().flat_map(|(_, field)| components(field)).collect(),
        PgTypeKind::Enum(_) | PgTypeKind::Simple | PgTypeKind::Pseudo => Vec::new(),
    };
    iter::once(described).chain(nested).collect()
}

fn origin(column: &PgColumn) -> Option<(Oid, i16)> { column.relation_id().zip(column.relation_attribute_no()) }
