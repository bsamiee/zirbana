use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana_postgres::statements::{Description, Type};

use crate::variables::Variables;
use crate::{Target, python, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Query<'app> {
    pub resource: &'app str,
    pub statement: String,
    pub description: Description,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot generate query `{resource}.{query}`: {reason}")]
pub struct QueryError {
    pub resource: String,
    pub query: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Sides<Held> {
    pub(crate) parameter: Held,
    pub(crate) column: Held,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Values {
    pub(crate) node: Sides<&'static str>,
    pub(crate) python: Sides<&'static [(&'static str, &'static str)]>,
    pub(crate) is_array: bool,
}

impl From<&Type> for Values {
    fn from(Type { schema, name }: &Type) -> Self {
        const ANY: &[(&str, &str)] = &[("typing", "Any")];
        const INTEGER: &[(&str, &str)] = &[("builtins", "int")];
        const TEXT: &[(&str, &str)] = &[("builtins", "str")];
        let (element, is_array) = name.strip_prefix('_').map_or((name.as_str(), false), |element| (element, true));
        let listed = |node: [&'static str; 2], python: [&'static [(&'static str, &'static str)]; 2]| {
            let ([parameter, column], [accepted, returned]) = (node, python);
            Self { node: Sides { parameter, column }, python: Sides { parameter: accepted, column: returned }, is_array }
        };
        match (schema == "pg_catalog").then_some(element) {
            Some("text" | "varchar" | "bpchar" | "char" | "name") => listed(["string", "string"], [TEXT, TEXT]),
            Some("bool") => listed(["boolean", "boolean"], [&[("builtins", "bool")]; 2]),
            Some("int2" | "int4" | "oid") => listed(["number", "number"], [INTEGER, INTEGER]),
            Some("int8") => listed(["string | number | bigint", "string"], [INTEGER, INTEGER]),
            Some("float4" | "float8") => listed(["number", "number"], [&[("builtins", "float")]; 2]),
            Some("numeric") => listed(["string | number | bigint", "string"], [&[("decimal", "Decimal"), ("builtins", "int")], &[("decimal", "Decimal")]]),
            Some("money") => listed(["string | number | bigint", "string"], [TEXT, TEXT]),
            Some("bytea") => listed(["Uint8Array", "Uint8Array"], [&[("builtins", "bytes")]; 2]),
            Some("date") => listed(["Date | string", "Date"], [&[("datetime", "date")]; 2]),
            Some("timestamp" | "timestamptz") => listed(["Date | string", "Date"], [&[("datetime", "datetime")]; 2]),
            Some("time" | "timetz") => listed(["string", "string"], [&[("datetime", "time")]; 2]),
            Some("interval") => listed(["string", "string"], [&[("datetime", "timedelta")]; 2]),
            Some("uuid") => listed(["string", "string"], [&[("uuid", "UUID")]; 2]),
            Some("inet") => listed(["string", "string"], [&[("ipaddress", "IPv4Address"), ("ipaddress", "IPv6Address"), ("ipaddress", "IPv4Interface"), ("ipaddress", "IPv6Interface")]; 2]),
            Some("cidr") => listed(["string", "string"], [&[("ipaddress", "IPv4Network"), ("ipaddress", "IPv6Network")]; 2]),
            Some("json") => listed(["postgres.JSONValue", "unknown"], [&[("psycopg.types.json", "Json")], ANY]),
            Some("jsonb") => listed(["postgres.JSONValue", "unknown"], [&[("psycopg.types.json", "Jsonb")], ANY]),
            _ if is_array => Self { is_array: false, ..listed(["string | readonly unknown[]", "unknown"], [ANY, ANY]) },
            _ => listed(["string", "string"], [ANY, ANY]),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Query<'_> {
    pub(crate) fn refused(&self, reason: String) -> QueryError { QueryError { resource: self.resource.to_owned(), query: self.description.name.clone(), reason } }
}

pub(crate) fn databases<'query, 'app>(queries: &'query [Query<'app>]) -> BTreeMap<&'app str, Vec<&'query Query<'app>>> {
    queries.iter().into_group_map_by(|query| query.resource).into_iter().collect()
}

pub(crate) fn has_arrays(queries: &[Query<'_>]) -> bool {
    let mut types = queries.iter().flat_map(|Query { description, .. }| description.parameters.iter().chain(description.columns.iter().map(|column| &column.data_type)));
    types.any(|data_type| Values::from(data_type).is_array)
}

impl Target {
    pub fn render_with_queries(&self, app: &zirbana::app::App, statements: &[Query<'_>]) -> Result<String, QueryError> {
        match (self, statements) {
            (_, []) => Ok(self.render(app)),
            (Self::TypeScript | Self::JavaScript, _) => {
                let typed = matches!(self, Self::TypeScript);
                let queries = typescript::queries::render(statements, typed)?;
                Ok(typescript::render(&Variables::from(app), typed, Some(queries)))
            }
            (Self::Python, _) => Ok(python::render(&Variables::from(app), Some(python::queries::render(statements)?))),
            (Self::Rust { .. } | Self::CSharp { .. }, [first, ..]) => Err(first.refused(format!("only Node and Python apps receive queries. Remove `queries` from `{}`", first.resource))),
        }
    }
}
