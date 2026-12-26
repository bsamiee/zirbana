use std::collections::BTreeMap;

use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana_postgres::statements::{Description, Type};

use crate::{Target, python, typescript, variables::Variables};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Query<'app> {
    pub resource: &'app str,
    pub statement: String,
    pub description: Description,
}

impl<'app> Query<'app> {
    pub(crate) fn databases(queries: &[Self]) -> BTreeMap<&'app str, Vec<&Self>> { grouped(queries.iter().map(|query| (query.resource, [query]))) }

    pub(crate) fn refused(&self, reason: String) -> QueryError { QueryError { resource: self.resource.to_owned(), query: self.description.name.clone(), reason } }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot generate query `{resource}.{query}`: {reason}")]
pub struct QueryError {
    pub resource: String,
    pub query: String,
    pub reason: String,
}

pub(crate) struct QueryTypes {
    pub(crate) node: [&'static str; 2],
    pub(crate) python: [&'static str; 2],
    pub(crate) is_array: bool,
}

impl From<&Type> for QueryTypes {
    fn from(Type { schema, name }: &Type) -> Self {
        let (element, is_array) = name.strip_prefix('_').map_or((name.as_str(), false), |element| (element, true));
        let (node, python) = match (schema == "pg_catalog").then_some(element) {
            Some("text" | "varchar" | "bpchar" | "char" | "name") => (["string"; 2], ["str"; 2]),
            Some("bool") => (["boolean"; 2], ["bool"; 2]),
            Some("int2" | "int4" | "oid") => (["number"; 2], ["int"; 2]),
            Some("int8") => (["string | number | bigint", "string"], ["int"; 2]),
            Some("float4" | "float8") => (["number"; 2], ["float"; 2]),
            Some("numeric") => (["string | number | bigint", "string"], ["decimal.Decimal | int", "decimal.Decimal"]),
            Some("money") => (["string | number | bigint", "string"], ["str"; 2]),
            Some("bytea") => (["Uint8Array"; 2], ["bytes"; 2]),
            Some("date") => (["Date | string", "Date"], ["datetime.date"; 2]),
            Some("timestamp" | "timestamptz") => (["Date | string", "Date"], ["datetime.datetime"; 2]),
            Some("time" | "timetz") => (["string"; 2], ["datetime.time"; 2]),
            Some("interval") => (["string"; 2], ["datetime.timedelta"; 2]),
            Some("uuid") => (["string"; 2], ["uuid.UUID"; 2]),
            Some("inet") => (["string"; 2], ["ipaddress.IPv4Address | ipaddress.IPv6Address | ipaddress.IPv4Interface | ipaddress.IPv6Interface"; 2]),
            Some("cidr") => (["string"; 2], ["ipaddress.IPv4Network | ipaddress.IPv6Network"; 2]),
            Some("json") => (["postgres.JSONValue", "unknown"], ["psycopg.types.json.Json", "typing.Any"]),
            Some("jsonb") => (["postgres.JSONValue", "unknown"], ["psycopg.types.json.Jsonb", "typing.Any"]),
            _ if is_array => return Self { node: ["string | readonly unknown[]", "unknown"], python: ["typing.Any"; 2], is_array: false },
            _ => (["string"; 2], ["typing.Any"; 2]),
        };
        Self { node, python, is_array }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Target {
    pub fn render_with_queries(self, app: &App, statements: &[Query<'_>]) -> Result<String, QueryError> {
        let is_typescript = self == Self::TypeScript;
        match (self, statements) {
            (_, []) => Ok(self.render(app)),
            (Self::TypeScript | Self::JavaScript, _) => Ok(typescript::render(&Variables::from(app), is_typescript, Some(typescript::queries::render(statements, is_typescript)?))),
            (Self::Python, _) => Ok(python::render(&Variables::from(app), Some(python::queries::render(statements)?))),
            (Self::Rust { .. } | Self::CSharp { .. }, [first, ..]) => Err(first.refused(format!("only Node and Python apps receive queries. Remove `queries` from `{}`", first.resource))),
        }
    }
}
