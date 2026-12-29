use itertools::Itertools;
use serde_json::Value;
use zirbana_postgres::statements::{BuiltIn, Type};

use super::{literal_key, template};
use crate::queries::{Query, Shape};
use crate::variables::Variables;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Oids {
    scalar: u32,
    array: u32,
}

struct Form {
    annotation: String,
    oids: Oids,
}

struct Codec {
    accepted: Form,
    returned: Form,
}

impl Codec {
    fn new([accepted, returned]: [&str; 2], [written, read]: [Oids; 2]) -> Self {
        Self { accepted: Form { annotation: accepted.to_owned(), oids: written }, returned: Form { annotation: returned.to_owned(), oids: read } }
    }
}

impl From<BuiltIn> for Codec {
    fn from(built_in: BuiltIn) -> Self {
        const TEXT: Oids = Oids { scalar: 25, array: 1009 };
        const BYTES: Oids = Oids { scalar: 17, array: 1001 };
        const DOCUMENT: Oids = Oids { scalar: 114, array: 199 };
        const BOX: Oids = Oids { scalar: 25, array: 1020 };
        match built_in {
            BuiltIn::Bool => Self::new(["boolean"; 2], [TEXT, Oids { scalar: 16, array: 1000 }]),
            BuiltIn::Int2 | BuiltIn::Int4 | BuiltIn::Oid | BuiltIn::Float4 | BuiltIn::Float8 => Self::new(["number"; 2], [TEXT, Oids { scalar: 701, array: 1022 }]),
            BuiltIn::Int8 => Self::new(["bigint | number | `${bigint}`", "`${bigint}`"], [TEXT; 2]),
            BuiltIn::Numeric(_) | BuiltIn::Money => Self::new(["string | number | bigint", "string"], [TEXT; 2]),
            BuiltIn::Bytea => Self::new(["Uint8Array"; 2], [BYTES; 2]),
            BuiltIn::Date => Self::new(["Date | string", "Date"], [TEXT, Oids { scalar: 1082, array: 1182 }]),
            BuiltIn::Timestamp => Self::new(["Date | string", "Date"], [TEXT, Oids { scalar: 1114, array: 1115 }]),
            BuiltIn::Timestamptz => Self::new(["Date | string", "Date"], [TEXT, Oids { scalar: 1184, array: 1185 }]),
            BuiltIn::Json | BuiltIn::Jsonb => Self::new(["postgres.JSONValue", "unknown"], [DOCUMENT; 2]),
            BuiltIn::Box => Self::new(["string"; 2], [BOX; 2]),
            BuiltIn::Text
            | BuiltIn::Varchar
            | BuiltIn::Bpchar
            | BuiltIn::Char
            | BuiltIn::Name
            | BuiltIn::Time
            | BuiltIn::Timetz
            | BuiltIn::Interval
            | BuiltIn::Uuid
            | BuiltIn::Inet
            | BuiltIn::Cidr
            | BuiltIn::Bit
            | BuiltIn::Varbit
            | BuiltIn::Macaddr
            | BuiltIn::Macaddr8
            | BuiltIn::Jsonpath
            | BuiltIn::Xml
            | BuiltIn::Tsvector
            | BuiltIn::Tsquery
            | BuiltIn::Point
            | BuiltIn::Line
            | BuiltIn::Lseg
            | BuiltIn::Path
            | BuiltIn::Polygon
            | BuiltIn::Circle => Self::new(["string"; 2], [TEXT; 2]),
        }
    }
}

impl From<&Type> for Codec {
    fn from(scalar: &Type) -> Self {
        let text = Self::from(BuiltIn::Text);
        match scalar {
            Type::BuiltIn(built_in) => (*built_in).into(),
            Type::Enumeration { labels, .. } if !labels.is_empty() => {
                let annotation = labels.iter().map(|label| Value::from(label.as_str())).join(" | ");
                Self { accepted: Form { annotation: annotation.clone(), ..text.accepted }, returned: Form { annotation, ..text.returned } }
            }
            Type::Enumeration { .. } | Type::Domain { .. } | Type::Array(_) | Type::Composite { .. } | Type::Range { .. } | Type::Other(_) => text,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(variables: &Variables<'_>, queries: &[Query<'_>], typed: bool) -> String {
    let (check, types, annotation) = if typed { ("", format!("{}\n", interface(queries)), ": Queries") } else { ("// @ts-nocheck\n", String::new(), "") };
    let databases = Query::databases(queries).into_iter().map(|(resource, queries)| {
        let functions = queries.iter().map(|query| format!("        {},\n", function(query))).join("");
        format!("    {}: {{\n{functions}    }},\n", literal_key(resource))
    });
    format!(
        r#"// {}
{check}/* eslint-disable */

import postgres from "postgres";

{types}{}

/** Named SQL queries of each database, for a Postgres.js client or transaction. */
export const queries{annotation} = {{
{}}};
"#,
        variables.heading("Queries"),
        template(include_str!("queries.ts"), typed).trim_end(),
        databases.format("")
    )
}

pub(crate) fn declarations(variables: &Variables<'_>, queries: &[Query<'_>]) -> String {
    format!(
        r#"// {}
/* eslint-disable */

import type postgres from "postgres";

{}
/** Named SQL queries of each database, for a Postgres.js client or transaction. */
export declare const queries: Queries;
"#,
        variables.heading("Queries"),
        interface(queries)
    )
}

fn interface(queries: &[Query<'_>]) -> String {
    let databases = Query::databases(queries).into_iter().map(|(resource, queries)| {
        let signatures = queries.iter().map(|query| signature(query)).join("");
        format!("    readonly {}: {{\n{signatures}    }};\n", literal_key(resource))
    });
    let databases = itertools::join(databases, "");
    let has_arrays = queries.iter().flat_map(Query::types).any(|data_type| matches!(Shape::from(data_type), Shape::Array(_)));
    let list = if has_arrays { "/** Array of any number of dimensions. */\nexport type List<Item> = readonly (Item | List<Item>)[];\n\n" } else { "" };
    format!("{list}export interface Queries {{\n{databases}}}\n")
}

fn signature(query: &Query<'_>) -> String {
    let parameters = query.description.parameters.iter().zip(1..).map(|(data_type, number)| {
        let (annotation, _) = annotated(data_type, |codec| codec.accepted);
        format!(", ${number}: {annotation}{}", nullable(!data_type.is_required()))
    });
    let columns = query.description.columns.iter().map(|column| {
        let (annotation, _) = annotated(&column.data_type, |codec| codec.returned);
        format!("            readonly {}: {annotation}{};\n", literal_key(&column.name), nullable(column.is_nullable))
    });
    let name = &query.description.name;
    format!(
        "        /** SQL of `{name}.sql`. */
        readonly {}: (sql: postgres.ISql<{{}}>{}) => postgres.PendingQuery<{{
{}        }}[]>;
",
        literal_key(name),
        parameters.format(""),
        columns.format("")
    )
}

fn function(query: &Query<'_>) -> String {
    let parameters = query.description.parameters.iter().zip(1..).map(|(data_type, number)| {
        let (_, oid) = annotated(data_type, |codec| codec.accepted);
        format!("[{oid}, ${number}]")
    });
    let columns = query.description.columns.iter().map(|column| annotated(&column.data_type, |codec| codec.returned).1);
    let names = (1..=query.description.parameters.len()).map(|number| format!(", ${number}"));
    let statement = query.statement.replace('\\', r"\\").replace('`', r"\`").replace("${", r"\${").replace('\r', r"\r");
    format!("{}: (sql{}) => run(sql, `\\\n{statement}`, [{}], [{}])", literal_key(&query.description.name), names.format(""), parameters.format(", "), columns.format(", "))
}

fn annotated(data_type: &Type, direction: fn(Codec) -> Form) -> (String, u32) {
    let shape = Shape::from(data_type);
    let Form { annotation, oids } = direction(shape.scalar().into());
    match shape {
        Shape::Scalar(_) => (annotation, oids.scalar),
        Shape::Array(element) => (format!("List<{annotation}{}>", nullable(!element.is_required())), oids.array),
    }
}

const fn nullable(is_nullable: bool) -> &'static str { if is_nullable { " | null" } else { "" } }
