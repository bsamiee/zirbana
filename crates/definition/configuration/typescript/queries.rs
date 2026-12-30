use core::iter;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_postgres::statements::BuiltIn;

use super::{Binding, Import, Module, Runtime, app_heading, literal_key, object, text};
use crate::access::Access;
use crate::queries::{Column, Database, Driver, Function, Parameter, QueryError, Scalar, Value, resolve};

// --- [TYPES] ---------------------------------------------------------------------------

struct PostgresJs;

impl Driver for PostgresJs {
    type Text = String;
    type Reading = u32;

    fn name(&self, file: &str) -> String { file.to_owned() }

    fn parameter(&self, number: usize, value: Value<'_>) -> Result<Parameter<String>, Vec<&'static str>> {
        let (annotation, oid) = Codec::from(&value.scalar).accepted.typed(&value);
        Ok(Parameter { annotation: format!(", ${number}: {annotation}"), argument: format!("[{oid}, ${number}]") })
    }

    fn column(&self, _: usize, value: Value<'_>) -> Result<Column<String, u32>, Vec<&'static str>> {
        let (annotation, reading) = Codec::from(&value.scalar).returned.typed(&value);
        Ok(Column { annotation, reading })
    }
}

#[derive(Clone, Copy)]
struct Oids {
    scalar: u32,
    array: u32,
}

struct Form {
    annotation: String,
    oids: Oids,
}

impl Form {
    fn typed(self, value: &Value<'_>) -> (String, u32) {
        let annotation = value.annotation(self.annotation, |value| format!("{value} | null"), |item| format!("List<{item}>"));
        (annotation, if value.items.is_some() { self.oids.array } else { self.oids.scalar })
    }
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

impl From<&Scalar<'_>> for Codec {
    fn from(scalar: &Scalar<'_>) -> Self {
        match scalar {
            Scalar::BuiltIn(built_in) => (*built_in).into(),
            Scalar::Enumeration(enumeration) => Self::new([&enumeration.labels.iter().map(|label| text(label)).join(" | "); 2], [TEXT; 2]),
            Scalar::Range { .. } | Scalar::Extension(_) | Scalar::Unmapped => BuiltIn::Text.into(),
        }
    }
}

impl From<BuiltIn> for Codec {
    fn from(built_in: BuiltIn) -> Self {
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

// --- [VALUES] --------------------------------------------------------------------------

const TEXT: Oids = Oids { scalar: 25, array: 1009 };

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn module(access: &Access<'_>) -> Result<Module, NEVec<QueryError>> {
    let databases = resolve(&PostgresJs, access.queries)?;
    let queries = Binding::exported(
        Some("Named SQL queries of each database, for a Postgres.js client or transaction.".to_owned()),
        "queries".to_owned(),
        "Queries".to_owned(),
        object(databases.iter().map(|database| member("", database, function, ",")), ""),
    );
    Ok(Module {
        heading: app_heading(access, "Queries"),
        imports: vec![Import::values(["default as postgres"], "postgres")],
        runtimes: vec![Runtime { types: include_str!("queries.d.ts"), code: include_str!("queries.js"), annotation: "Driver" }],
        types: vec![format!("export interface Queries {}", object(databases.iter().map(|database| member("readonly ", database, signature, ";")), ""))],
        bindings: vec![queries],
        ..
    })
}

fn member(modifier: &str, database: &Database<'_, PostgresJs>, render: fn(&Function<'_, PostgresJs>) -> String, end: &str) -> String {
    format!("{modifier}{}: {}{end}", literal_key(database.resource), object(database.functions.iter().map(render), "    "))
}

fn signature(function: &Function<'_, PostgresJs>) -> String {
    let Function { query, name, parameters, columns } = function;
    let columns = iter::zip(&query.description.columns, columns).map(|(column, typed)| format!("readonly {}: {};", literal_key(&column.name), typed.annotation));
    format!(
        "/** SQL of `{name}.sql`. */
        readonly {}: (sql: postgres.ISql<{{}}>{}) => postgres.PendingQuery<{}[]>;",
        literal_key(name),
        parameters.iter().map(|parameter| &parameter.annotation).join(""),
        object(columns, "        ")
    )
}

fn function(function: &Function<'_, PostgresJs>) -> String {
    let Function { query, name, parameters, columns } = function;
    let names = (1..=parameters.len()).map(|number| format!(", ${number}")).join("");
    let statement = query.description.sql.replace('\\', r"\\").replace('`', r"\`").replace("${", r"\${").replace('\r', r"\r");
    format!(
        "{}: (sql{names}) => driver.run(sql, `\\\n{statement}`, [{}], [{}]),",
        literal_key(name),
        parameters.iter().map(|parameter| &parameter.argument).join(", "),
        columns.iter().map(|column| column.reading).join(", ")
    )
}
