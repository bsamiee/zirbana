use std::collections::BTreeMap;

use genco::lang::js;
use genco::quote;
use itertools::Itertools;
use zirbana_postgres::statements::{Column, Type};

use super::property;
use crate::queries::{Query, QueryError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Shape {
    parameter: &'static str,
    column: &'static str,
    is_array: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(queries: &[Query<'_>], typed: bool) -> Result<js::Tokens, QueryError> {
    let mut databases = BTreeMap::<_, Vec<_>>::new();
    for query in queries {
        databases.entry(query.resource).or_default().push(operation(query, typed)?);
    }
    let used = queries.iter().flat_map(|Query { description, .. }| description.parameters.iter().chain(description.columns.iter().map(|column| &column.data_type)));
    let has_lists = used.filter_map(shape).any(|shape| shape.is_array);
    Ok(quote! {
        export const queries = {
            $(for (resource, operations) in databases =>
                $(property(resource)): {
                    $(for operation in operations => $operation,$['\r'])
                },
                $['\r']
            )
        }$(if typed { $[' ']as const });
        $['\n']
        $(if typed {
            type Query<Client extends postgres.ISql, Row extends postgres.Row> = postgres.PendingQuery<
                (keyof Client["typed"] extends never ? Row : { [Column in keyof Row]: unknown })[]
            >;
            $['\n']
            $(if has_lists => type List<Value> = readonly (Value | null | List<Value>)[];$['\n'])
            const query = <Rows extends postgres.Row[]>(
                sql: postgres.ISql,
                values: postgres.ParameterOrJSON<never>[],
                text: string,
            ): postgres.PendingQuery<Rows> => sql.unsafe<Rows>(text, values, { simple: false }).transform(false);
        } else {
            const query = (sql, values, text) => sql.unsafe(text, values, { simple: false }).transform(false);
        })
    })
}

fn operation(Query { resource, statement, description }: &Query<'_>, typed: bool) -> Result<js::Tokens, QueryError> {
    let duplicate = description.columns.iter().map(|column| &column.name).duplicates().next();
    duplicate.map_or(Ok(()), |column| {
        Err(QueryError::Unsupported {
            resource: (*resource).to_owned(),
            query: description.name.clone(),
            reason: format!("PostgreSQL returns the column {column:?} more than once. Give each column a distinct alias"),
        })
    })?;
    let parameters = &description.parameters.iter().enumerate().map(|(index, data_type)| (format!("${}", index + 1), written(data_type, "string", |shape| shape.parameter))).collect::<Vec<_>>();
    let row: js::Tokens = match description.columns.as_slice() {
        [] => quote!({}),
        columns => quote! {
            {
                $(for column in columns => readonly $(property(&column.name)): $(held(column));$['\r'])
            }
        },
    };
    Ok(quote! {
        $(property(&description.name)): $(if typed { <Client extends postgres.ISql> })(
            sql$(if typed { : Client }),
            $(for (name, value) in parameters => $name$(if typed { : $value | postgres.Parameter<unknown> | null }),$['\r'])
        )$(if typed { : Query<Client, $row> }) => query(sql, [$(for (name, _) in parameters join (, ) => $name)], $(template(statement)))
    })
}

fn template(sql: &str) -> String { format!("`{}`", sql.replace('\\', r"\\").replace('`', r"\`").replace("${", r"\${").replace('\r', r"\r")) }

fn held(Column { data_type, is_nullable, .. }: &Column) -> String {
    let value = written(data_type, "unknown", |shape| shape.column);
    if *is_nullable && value != "unknown" { format!("{value} | null") } else { value }
}

fn written(data_type: &Type, other: &str, side: impl Fn(&Shape) -> &'static str) -> String {
    match shape(data_type) {
        Some(shape @ Shape { is_array: true, .. }) => format!("List<{}>", side(&shape)),
        Some(shape) => side(&shape).to_owned(),
        None => other.to_owned(),
    }
}

fn shape(Type { schema, name }: &Type) -> Option<Shape> {
    let (name, is_array) = name.strip_prefix('_').map_or((name.as_str(), false), |element| (element, true));
    let (parameter, column) = match (schema.as_str(), name) {
        ("pg_catalog", "bool") => Some(("boolean", "boolean")),
        ("pg_catalog", "int2" | "int4" | "oid" | "float4" | "float8") => Some(("number", "number")),
        ("pg_catalog", "int8") => Some(("string | number | bigint", "string")),
        ("pg_catalog", "numeric" | "money") => Some(("string | number", "string")),
        ("pg_catalog", "bytea") => Some(("Uint8Array", "Uint8Array")),
        ("pg_catalog", "date" | "timestamp" | "timestamptz") => Some(("Date | string", "Date")),
        ("pg_catalog", "json" | "jsonb") => Some(("postgres.JSONValue", "unknown")),
        ("pg_catalog", "bpchar" | "char" | "name" | "text" | "varchar" | "uuid" | "inet" | "cidr" | "interval" | "time" | "timetz") => Some(("string", "string")),
        _ => None,
    }?;
    Some(Shape { parameter, column, is_array })
}
