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

use super::{BLANK_LINE, BUILTINS, class, docstring};
use crate::queries::{Query, QueryError, Values, databases, has_arrays};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn text(statement: &str) -> String {
    let escaped = statement.replace('\\', r"\\").replace('\r', r"\r");
    let mut parts = escaped.split('"');
    let first = parts.next().map(str::to_owned);
    let rest = parts.map(|part| [if part.is_empty() { r#"\""# } else { r#"""# }, part].concat());
    let body = iter::chain(first, rest).collect::<String>();
    format!("\"\"\"\\\n{body}\"\"\"")
}

fn row(query: &Query<'_>) -> String { format!("{}Row", AsUpperCamelCase(&query.description.name)) }

fn operation(query: &Query<'_>, is_query: impl Fn(&str) -> bool) -> python::Tokens {
    let class = |module: &str, name: &str| class(module, name, is_query(name));
    let union = |classes: &[(&str, &str)], is_array: bool, is_nullable: bool| -> python::Tokens {
        let classes = classes.iter().map(|(module, name)| class(module, name));
        let types = classes.map(|held| -> python::Tokens {
            if is_array { quote!(Array[$held]) } else { held }
        });
        let null = is_nullable.then(|| -> python::Tokens { quote!(None) });
        quote!($(for held in types.chain(null) join ($[' ']|$[' ']) => $held))
    };
    let Description { name, parameters, columns } = &query.description;
    let operation = &python_identifier(name);
    let numbered = &(1..=parameters.len()).map(|index| format!("p{index}")).collect::<Vec<_>>();
    let returned = (!columns.is_empty()).then(|| -> python::Tokens {
        let row = &row(query);
        let kept = columns.iter().enumerate().filter(|(index, column)| columns.iter().skip(index + 1).all(|later| later.name != column.name));
        let fields = kept.map(|(_, column)| {
            let Values { python, is_array, .. } = (&column.data_type).into();
            (Value::from(column.name.as_str()).to_string(), union(python.column, is_array, column.is_nullable))
        });
        quote! {
            $row = $(python::import("typing", "TypedDict"))(
                $(quoted(row.as_str())),
                {
                    $(for (label, held) in fields => $label: $held,$['\r'])
                },
            )
            $['\n']
        }
    });
    let signature: python::Tokens = match parameters.as_slice() {
        [] => quote!(def $operation() -> Statement:),
        parameters => {
            let typed = iter::zip(numbered, parameters).map(|(number, data_type)| {
                let Values { python, is_array, .. } = data_type.into();
                (number, union(python.parameter, is_array, true))
            });
            quote! {
                def $operation(
                    $(for (number, accepted) in typed => $number: $accepted,$['\r'])
                    /,
                ) -> Statement:
            }
        }
    };
    quote! {
        $returned
        @$(class(BUILTINS, "staticmethod"))
        $signature
            return $(text(&query.statement)), [$(numbered.join(", "))]
    }
}

pub(crate) fn render(queries: &[Query<'_>]) -> Result<python::Tokens, QueryError> {
    let named = queries.iter().map(|query| ((query.resource, row(query)), query)).sorted_unstable_by(|(left, _), (right, _)| left.cmp(right));
    let clash = named.tuple_windows().find(|((one, _), (other, _))| one == other);
    clash.map_or(Ok(()), |((_, one), (_, other))| Err(other.refused(format!("`{}` and `{}` are one name in Python. Rename one of the two files", one.description.name, other.description.name))))?;
    let databases = databases(queries).into_iter().map(|(resource, queries)| {
        let shadowing = queries.iter().map(|query| python_identifier(&query.description.name)).collect::<HashSet<_>>();
        let operations = queries.into_iter().map(|query| operation(query, |class| shadowing.contains(class))).collect::<Vec<_>>();
        (python_identifier(resource), operations)
    });
    Ok(quote! {
        type Statement = tuple[$(python::import("typing", "LiteralString")), list[object]]
        $(docstring("SQL and its parameters, for `execute` of a Psycopg `RawCursor`."))
        $['\n']
        $(if has_arrays(queries) =>
            type Array[Item] = list[Item] | list[Item | None] | list[Array[Item]]
            $(docstring("PostgreSQL array, which Psycopg takes and returns as a list."))
            $['\n']
        )
        $(BLANK_LINE)class queries:
            $(docstring("Named SQL queries of each database, and their rows for `class_row` from `psycopg.rows`."))
            $['\n']
            $(for (database, operations) in databases join ($['\n']) =>
                class $database:
                    $(for operation in operations join ($['\n']) => $operation))
    })
}
