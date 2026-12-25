use core::iter;
use std::collections::BTreeMap;

use genco::lang::python;
use genco::quote;
use zirbana::names::python_identifier;
use zirbana_postgres::statements::Type;

use super::{BLANK_LINE, BUILTINS, class, docstring};
use crate::queries::{Query, QueryError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Shape {
    classes: &'static [(&'static str, &'static str)],
    is_array: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn shape(Type { schema, name }: &Type) -> Option<Shape> {
    let (name, is_array) = name.strip_prefix('_').map_or((name.as_str(), false), |element| (element, true));
    let classes: &[_] = match (schema.as_str(), name) {
        ("pg_catalog", "text" | "varchar" | "bpchar" | "char" | "name" | "money") => &[(BUILTINS, "str")],
        ("pg_catalog", "bool") => &[(BUILTINS, "bool")],
        ("pg_catalog", "int2" | "int4" | "int8" | "oid") => &[(BUILTINS, "int")],
        ("pg_catalog", "float4" | "float8") => &[(BUILTINS, "float")],
        ("pg_catalog", "numeric") => &[("decimal", "Decimal"), (BUILTINS, "int")],
        ("pg_catalog", "bytea") => &[(BUILTINS, "bytes")],
        ("pg_catalog", "date") => &[("datetime", "date")],
        ("pg_catalog", "time" | "timetz") => &[("datetime", "time")],
        ("pg_catalog", "timestamp" | "timestamptz") => &[("datetime", "datetime")],
        ("pg_catalog", "interval") => &[("datetime", "timedelta")],
        ("pg_catalog", "uuid") => &[("uuid", "UUID")],
        ("pg_catalog", "inet") => &[("ipaddress", "IPv4Address"), ("ipaddress", "IPv6Address"), ("ipaddress", "IPv4Interface"), ("ipaddress", "IPv6Interface")],
        ("pg_catalog", "cidr") => &[("ipaddress", "IPv4Network"), ("ipaddress", "IPv6Network")],
        ("pg_catalog", "json") => &[("psycopg.types.json", "Json")],
        ("pg_catalog", "jsonb") => &[("psycopg.types.json", "Jsonb")],
        _ => return None,
    };
    Some(Shape { classes, is_array })
}

fn text(statement: &str) -> String {
    let escaped = statement.replace('\\', r"\\").replace('\r', r"\r");
    let mut parts = escaped.split('"');
    let first = parts.next().map(str::to_owned);
    let rest = parts.map(|part| [if part.is_empty() { r#"\""# } else { r#"""# }, part].concat());
    let body = iter::chain(first, rest).collect::<String>();
    format!("\"\"\"\\\n{body}\"\"\"")
}

fn operation(operation: &str, query: &Query<'_>, is_query: impl Fn(&str) -> bool) -> python::Tokens {
    let class = |module: &str, name: &str| class(module, name, is_query(name));
    let parameters = (1..).zip(&query.description.parameters).map(|(index, data_type)| {
        let accepted = shape(data_type).map(|Shape { classes, is_array }| {
            let types = classes.iter().map(|(module, name)| class(module, name));
            quote!($(for accepted in types => $(if is_array { Array[$accepted] } else { $accepted })$[' ']|$[' '])None)
        });
        (format!("p{index}"), accepted.unwrap_or_else(|| class(BUILTINS, "object")))
    });
    let parameters = parameters.collect::<Vec<_>>();
    let signature: python::Tokens = match parameters.as_slice() {
        [] => quote!(def $operation() -> Statement:),
        [(parameter, accepted)] => quote!(def $operation($parameter: $accepted, /) -> Statement:),
        parameters => quote! {
            def $operation(
                $(for (parameter, accepted) in parameters => $parameter: $accepted,$['\r'])
                /,
            ) -> Statement:
        },
    };
    quote! {
        @$(class(BUILTINS, "staticmethod"))
        $signature
            return $(text(&query.statement)), [$(for (parameter, _) in &parameters join (, ) => $parameter)]
    }
}

pub(crate) fn render(queries: &[Query<'_>]) -> Result<python::Tokens, QueryError> {
    let mut databases = BTreeMap::<String, BTreeMap<String, &Query<'_>>>::new();
    for query in queries {
        let name = python_identifier(&query.description.name);
        if let Some(other) = databases.entry(python_identifier(query.resource)).or_default().insert(name.clone(), query) {
            let reason = format!("query `{}` already uses the Python name `{name}`", other.description.name);
            return Err(QueryError::Unsupported { resource: query.resource.to_owned(), query: query.description.name.clone(), reason });
        }
    }
    let has_arrays = queries.iter().flat_map(|query| &query.description.parameters).filter_map(shape).any(|shape| shape.is_array);
    Ok(quote! {
        type Statement = tuple[$(python::import("typing", "LiteralString")), list[object]]
        $(docstring("SQL and its parameters, for `execute` of a Psycopg `RawCursor`."))
        $['\n']
        $(if has_arrays =>
            type Array[Item] = list[Item] | list[Item | None] | list[Array[Item]]
            $(docstring("PostgreSQL array, which Psycopg takes as a list."))
            $['\n']
        )
        $(BLANK_LINE)class queries:
            $(docstring("Named SQL queries of each database."))
            $['\n']
            $(for (database, named) in &databases join ($['\n']) =>
                class $database:
                    $(for (name, query) in named join ($['\n']) => $(operation(name, query, |class| named.contains_key(class)))))
    })
}
