use core::iter;

use genco::{lang::js, quote, tokens::static_literal};
use itertools::Itertools;
use serde_json::Value;
use zirbana_postgres::statements::Description;

use crate::queries::{Query, QueryError, QueryTypes};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(queries: &[Query<'_>], typed: bool) -> Result<js::Tokens, QueryError> {
    let duplicate_column = queries.iter().find_map(|query| Some((query, query.description.columns.iter().map(|column| &column.name).duplicates().next()?)));
    duplicate_column.map_or(Ok(()), |(query, column)| Err(query.refused(format!("it returns more than one column named {column:?}. Give each a name of its own with `AS`"))))?;
    let repeated = queries.iter().duplicates_by(|query| (query.resource, &query.description.name)).next();
    repeated.map_or(Ok(()), |query| Err(query.refused("another statement has the same name in this database".to_owned())))?;
    let of = |annotation: &'static str| typed.then(|| static_literal(annotation));
    Ok(quote! {
        $(static_literal("/** Named SQL queries of each database, for a Postgres.js client or transaction. */"))
        export const queries = {
            $(for (resource, named) in Query::databases(queries) =>
                $resource: {
                    $(for query in named => $(operation(query, typed)),$['\r'])
                },
                $['\r']
            )
        }$(of(" as const"));$['\n']
        $(if typed =>
            type Query<Client extends postgres.ISql<{}>, Row extends postgres.Row> = postgres.PendingQuery<
                (keyof Client["typed"] extends never ? Row : { [Column in keyof Row]: unknown })[]
            >;$['\n']
            export type List<Value> = readonly (Value | null | List<Value>)[];$['\n']
        )
        const query = (sql$(of(": postgres.ISql")), values$(of(": any[]")), text$(of(": string")))$(of(": any")) =>
            sql.unsafe(text, values, { prepare: true, simple: false }).transform(false);
    })
}

fn operation(query: &Query<'_>, typed: bool) -> js::Tokens {
    let Description { name, parameters, columns } = &query.description;
    let listed = |QueryTypes { node, is_array, .. }: QueryTypes| node.map(|held| if is_array { format!("List<{held}>") } else { held.to_owned() });
    let numbered = &(1..=parameters.len()).map(|index| format!("${index}")).collect::<Vec<_>>();
    let statement = query.statement.replace('\\', r"\\").replace('`', r"\`").replace("${", r"\${").replace('\r', r"\r");
    quote! {
        $name: $(if typed { <Client extends postgres.ISql<{}>> })(
            sql$(if typed { : Client }),
            $(for (number, data_type) in iter::zip(numbered, parameters) =>
                $(let [accepted, _] = listed(data_type.into()))
                $number$(if typed { : $accepted | postgres.Parameter<unknown> | null }),
                $['\r']
            )
        )$(if typed =>
            : Query<Client, {
                $(for column in columns =>
                    $(let [_, returned] = listed((&column.data_type).into()))
                    readonly $(Value::from(column.name.as_str()).to_string()): $returned$(if column.is_nullable { $[' ']| null });
                    $['\r']
                )
            }>
        ) => query(sql, [$(numbered.join(", "))], $(format!("`\\\n{statement}`")))
    }
}
