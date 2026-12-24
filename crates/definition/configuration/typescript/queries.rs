use std::collections::{BTreeMap, BTreeSet};

use genco::lang::js;
use genco::quote;
use serde_json::Value;
use zirbana_postgres::statements::{Column, Type};

use crate::queries::{Query, QueryError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Shape {
    parameter: &'static str,
    column: &'static str,
    array: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(queries: &[Query<'_>], typed: bool) -> Result<js::Tokens, QueryError> {
    let mut operations = BTreeMap::<_, Vec<_>>::new();
    for query in queries {
        operations.entry(query.resource).or_default().push((query.description.name.as_str(), operation(query, typed)?));
    }
    let parameters = typed && queries.iter().any(|query| !query.description.parameters.is_empty());
    let arrays = typed
        && queries.iter().any(|query| {
            let description = &query.description;
            description.parameters.iter().chain(description.columns.iter().map(|column| &column.data_type)).filter_map(shape).any(|shape| shape.array)
        });
    let tokens: js::Tokens = quote! {
        $(if typed =>
            import type { ISql$(if parameters => , Parameter) } from "postgres";$['\r']
            type Rows<Client extends ISql, Row extends Record<string, unknown>> = (keyof Client["typed"] extends never ? Row : { [Key in keyof Row]: unknown })[];
        )
        $(if arrays => $['\r'] type ArrayValue<Value> = readonly (Value | null | ArrayValue<Value>)[];)
        $(if typed => $['\n'])
        export const queries = {
            $(for (resource, entries) in operations join (, ) =>
                [$(literal(resource))]: {
                    $(for (name, operation) in entries join (, ) =>
                        [$(literal(name))]: $operation
                    )
                }
            )
        }$(if typed { $[' '] as const });
    };
    Ok(tokens)
}

fn operation(query: &Query<'_>, typed: bool) -> Result<js::Tokens, QueryError> {
    let description = &query.description;
    let mut names = BTreeSet::new();
    let duplicate = description.columns.iter().map(|column| column.name.as_str()).find(|&name| !names.insert(name));
    duplicate.map_or(Ok(()), |column| {
        Err(QueryError::Unsupported {
            resource: query.resource.to_owned(),
            query: description.name.clone(),
            reason: format!("PostgreSQL returns the column {column:?} more than once. Give each column a distinct alias"),
        })
    })?;
    let argument = |(index, data_type): (usize, &Type)| (format!("${}", index + 1), parameter(data_type));
    let arguments = description.parameters.iter().enumerate().map(argument).collect::<Vec<_>>();
    let fields = description.columns.iter().map(|column| (column.name.as_str(), result(column))).collect::<Vec<_>>();
    let rows = quote!(Rows<Client, { $(for (name, value) in &fields join (; ) => readonly $(literal(name)): $value) }>);
    Ok(quote! {
        $(if typed { <Client extends ISql> })
        (sql$(if typed { : Client })$(for (name, value) in &arguments => , $name$(if typed { : $value }))) => sql.unsafe$(if typed { <$rows> })(
            $(literal(&query.statement)),
            [$(for (name, _) in &arguments join (, ) => $name)],
            { simple: false },
        ).transform(false)
    })
}

fn literal(value: &str) -> String { Value::from(value).to_string() }

fn parameter(data_type: &Type) -> js::Tokens {
    let value = match shape(data_type) {
        Some(Shape { parameter, array: true, .. }) => quote!(ArrayValue<$parameter>),
        Some(Shape { parameter, array: false, .. }) => quote!($parameter),
        None => quote!(string),
    };
    quote!($value | Parameter<unknown> | null)
}

fn result(Column { data_type, is_nullable, .. }: &Column) -> js::Tokens {
    let value = match shape(data_type) {
        Some(Shape { column, array: true, .. }) => quote!(ArrayValue<$column>),
        Some(Shape { column, array: false, .. }) => quote!($column),
        None => quote!(unknown),
    };
    quote!($value$(if *is_nullable { $[' ']| null }))
}

fn shape(Type { schema, name }: &Type) -> Option<Shape> {
    let (name, array) = name.strip_prefix('_').map_or((name.as_str(), false), |element| (element, true));
    let (parameter, column) = match (schema.as_str(), name) {
        ("pg_catalog", "bool") => Some(("boolean", "boolean")),
        ("pg_catalog", "int2" | "int4" | "oid" | "float4" | "float8") => Some(("number", "number")),
        ("pg_catalog", "int8") => Some(("string | number | bigint", "string")),
        ("pg_catalog", "numeric" | "money") => Some(("string | number", "string")),
        ("pg_catalog", "bytea") => Some(("Uint8Array", "Uint8Array")),
        ("pg_catalog", "date" | "timestamp" | "timestamptz") => Some(("Date | string", "Date")),
        ("pg_catalog", "json" | "jsonb") => Some(("Parameters<ISql['json']>[0]", "unknown")),
        ("pg_catalog", "bpchar" | "char" | "name" | "text" | "varchar" | "uuid" | "inet" | "cidr" | "interval" | "time" | "timetz") => Some(("string", "string")),
        _ => None,
    }?;
    Some(Shape { parameter, column, array })
}
