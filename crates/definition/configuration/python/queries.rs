use core::iter;
use std::collections::HashSet;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::python_identifier;
use zirbana_postgres::statements::Description;

use super::{class, docstring};
use crate::queries::{Query, QueryError, Values};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(queries: &[Query<'_>]) -> Result<python::Tokens, QueryError> {
    let repeated = queries.iter().duplicates_by(|query| (query.resource, row(query))).next();
    repeated.map_or(Ok(()), |query| Err(query.refused(format!("another query has rows named `{}` in Python too. Rename one of the two files", row(query)))))?;
    let names = &queries.iter().map(|query| python_identifier(&query.description.name)).collect();
    let databases = queries.iter().chunk_by(|query| query.resource);
    Ok(quote! {
        type Statement = tuple[$(python::import("typing", "LiteralString")), list[object]]
        $(docstring("SQL and its parameters, for `execute` of a Psycopg `RawCursor`."))
        $['\n']
        type Array[Item] = list[Item] | list[Item | None] | list[Array[Item]]
        $("\n\n")class queries:
            $(docstring("Named SQL queries of each database, and their rows for `class_row` from `psycopg.rows`."))
            $['\n']
            $(for (resource, named) in &databases join ($['\n']) =>
                class $(python_identifier(resource)):
                    $(for query in named join ($['\n']) => $(operation(query, names))))
    })
}

fn row(query: &Query<'_>) -> String { format!("{}Row", AsUpperCamelCase(&query.description.name)) }

fn operation(query: &Query<'_>, names: &HashSet<String>) -> python::Tokens {
    let union = |paths: &str, is_array: bool, is_nullable: bool| -> python::Tokens {
        let classes = paths.split(" | ").map(|path| class(path, names));
        quote!($(for held in classes join ($[' ']|$[' ']) => $(if is_array { Array[$held] } else { $held }))$(if is_nullable { $[' ']| None }))
    };
    let Description { name, parameters, columns } = &query.description;
    let numbered = &(1..=parameters.len()).map(|index| format!("p{index}")).collect::<Vec<_>>();
    let last = columns.iter().enumerate().filter(|(index, column)| columns.iter().skip(index + 1).all(|later| later.name != column.name));
    let statement = query.statement.replace('\\', r"\\").replace('\r', r"\r").replace(r#"""""#, r#"""\""#);
    quote! {
        $(if !columns.is_empty() =>
            $(row(query)) = $(python::import("typing", "TypedDict"))(
                $(quoted(row(query))),
                {
                    $(for (_, column) in last =>
                        $(let Values { python: [_, returned], is_array, .. } = (&column.data_type).into())
                        $(Value::from(column.name.as_str()).to_string()): $(union(returned, is_array, column.is_nullable)),
                        $['\r']
                    )
                },
            )
            $['\n']
        )
        @$(class("staticmethod", names))
        def $(python_identifier(name))(
            $(for (number, data_type) in iter::zip(numbered, parameters) =>
                $(let Values { python: [accepted, _], is_array, .. } = data_type.into())
                $number: $(union(accepted, is_array, true)),
                $['\r']
            )
            $(if !numbered.is_empty() => /,)
        ) -> Statement:
            return $(format!("\"\"\"\\\n{statement}\\\n\"\"\"")), [$(numbered.join(", "))]
    }
}
