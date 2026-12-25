use core::iter;

use genco::lang::js;
use genco::quote;
use genco::tokens::static_literal;
use itertools::Itertools;
use zirbana_postgres::statements::{Column, Description, Type};

use super::property;
use crate::queries::{Query, QueryError, Values, databases, has_arrays};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(queries: &[Query<'_>], typed: bool) -> Result<js::Tokens, QueryError> {
    let databases = databases(queries).into_iter().map(|(resource, queries)| Ok((resource, queries.into_iter().map(|query| operation(query, typed)).collect::<Result<Vec<_>, _>>()?)));
    let databases = databases.collect::<Result<Vec<_>, QueryError>>()?;
    let (query, list) = if typed {
        (
            r#"type Query<Client extends postgres.ISql<{}>, Row extends postgres.Row> = postgres.PendingQuery<
    (keyof Client["typed"] extends never ? Row : { [Column in keyof Row]: unknown })[]
>;"#,
            "type List<Value> = readonly (Value | null | List<Value>)[];",
        )
    } else {
        (
            r#"/**
 * @template {postgres.ISql<{}>} Client
 * @template {postgres.Row} Row
 * @typedef {postgres.PendingQuery<
 *     (keyof Client["typed"] extends never ? Row : { [Column in keyof Row]: unknown })[]
 * >} Query
 */"#,
            "/**\n * @template Value\n * @typedef {readonly (Value | null | List<Value>)[]} List\n */",
        )
    };
    Ok(quote! {
        $(if !typed =>
            $(static_literal(r#"/** @import postgres from "postgres" */"#))
            $['\n']
        )
        $(static_literal("/** Named SQL queries of each database, for a Postgres.js client or transaction. */"))
        export const queries = {
            $(for (resource, operations) in databases =>
                $(property(resource)): {
                    $(for operation in operations => $operation,$['\r'])
                },
                $['\r']
            )
        }$(if typed { $[' ']as const });
        $['\n']
        $(static_literal(query))
        $['\n']
        $(if has_arrays(queries) => $(static_literal(list))$['\n'])
        $(if typed {
            const query = <Rows extends postgres.Row[]>(
                sql: postgres.ISql,
                values: postgres.ParameterOrJSON<never>[],
                text: string,
            ): postgres.PendingQuery<Rows> => sql.unsafe<Rows>(text, values, { prepare: true, simple: false }).transform(false);
        } else {
            const query = (sql, values, text) => sql.unsafe(text, values, { prepare: true, simple: false }).transform(false);
        })
    })
}

fn operation(query: &Query<'_>, typed: bool) -> Result<js::Tokens, QueryError> {
    let Description { name, parameters, columns } = &query.description;
    let repeated = columns.iter().map(|column| &column.name).duplicates().next();
    repeated.map_or(Ok(()), |column| Err(query.refused(format!("it returns more than one column named {column:?}, and a row in Node keeps the last. Give each a name of its own with `AS`"))))?;
    let numbered = &(1..=parameters.len()).map(|index| format!("${index}")).collect::<Vec<_>>();
    let row: js::Tokens = match columns.as_slice() {
        [] => quote!({}),
        columns => quote! {
            {
                $(for column in columns => readonly $(property(&column.name).replace("*/", r"*\/")): $(returned(column));$['\r'])
            }
        },
    };
    let signature: js::Tokens = quote! {
        <Client extends postgres.ISql<{}>>(
            sql: Client,
            $(for (number, data_type) in iter::zip(numbered, parameters) => $number: $(accepted(data_type)) | postgres.Parameter<unknown> | null,$['\r'])
        )
    };
    let call: js::Tokens = quote!(query(sql, [$(numbered.join(", "))], $(template(&query.statement))));
    Ok(if typed {
        quote!($(property(name)): $signature: Query<Client, $row> => $call)
    } else {
        let received = iter::once("sql").chain(numbered.iter().map(String::as_str)).join(", ");
        quote! {
            $(static_literal("/** @type {"))$signature => Query<Client, $row>$(static_literal("} */"))
            $(property(name)): ($received) => $call
        }
    })
}

fn template(sql: &str) -> String { format!("`\\\n{}`", sql.replace('\\', r"\\").replace('`', r"\`").replace("${", r"\${").replace('\r', r"\r")) }

fn accepted(data_type: &Type) -> String {
    let Values { node, is_array, .. } = data_type.into();
    listed(node.parameter, is_array)
}

fn returned(Column { data_type, is_nullable, .. }: &Column) -> String {
    let Values { node, is_array, .. } = data_type.into();
    let value = listed(node.column, is_array);
    if *is_nullable && value != "unknown" { format!("{value} | null") } else { value }
}

fn listed(value: &str, is_array: bool) -> String { if is_array { format!("List<{value}>") } else { value.to_owned() } }
