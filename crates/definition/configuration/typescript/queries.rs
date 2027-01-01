use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana_bindings::typescript::{literal_key, text};
use zirbana_postgres::statements::BuiltIn;

use super::{exported, join, object, titled};
use crate::access::Access;
use crate::queries::{Database, Driver, Form, Function, Place, Query, Scalar, resolve};
use crate::reader::Files;

// --- [TYPES] ---------------------------------------------------------------------------

struct PostgresJs;

impl Driver for PostgresJs {
    type Codec = Codec;

    fn name(&self, file: &str) -> String { file.to_owned() }

    fn codec(&self, _: &Place, scalar: &Scalar<'_>) -> Result<Codec, Vec<&'static str>> {
        Ok(match scalar {
            Scalar::BuiltIn(built_in) => (*built_in).into(),
            Scalar::Enumeration(enumeration) => Codec::new([&enumeration.labels.iter().map(|label| text(label)).join(" | "); 2], [Codec::TEXT; 2]),
            Scalar::Range { .. } | Scalar::Extension(_) | Scalar::Unmapped => BuiltIn::Text.into(),
        })
    }
}

#[derive(Clone, Copy)]
struct Oids {
    scalar: u32,
    array: u32,
}

struct Encoding {
    annotation: String,
    oids: Oids,
}

impl Encoding {
    fn annotation(&self, form: Form) -> String { form.annotation(self.annotation.clone(), |value| format!("{value} | null"), |item| format!("List<{item}>")) }
    const fn oid(&self, form: Form) -> u32 { if form.items.is_some() { self.oids.array } else { self.oids.scalar } }
}

struct Codec {
    accepted: Encoding,
    returned: Encoding,
}

impl Codec {
    const TEXT: Oids = Oids { scalar: 25, array: 1009 };

    fn new([accepted, returned]: [&str; 2], [written, read]: [Oids; 2]) -> Self {
        Self { accepted: Encoding { annotation: accepted.to_owned(), oids: written }, returned: Encoding { annotation: returned.to_owned(), oids: read } }
    }
}

impl From<BuiltIn> for Codec {
    fn from(built_in: BuiltIn) -> Self {
        use BuiltIn::{
            Bit, Bool, Box, Bpchar, Bytea, Char, Cidr, Circle, Date, Float4, Float8, Inet, Int2, Int4, Int8, Interval, Json, Jsonb, Jsonpath, Line, Lseg, Macaddr, Macaddr8, Money, Name, Numeric, Oid,
            Path, Point, Polygon, Text, Time, Timestamp, Timestamptz, Timetz, Tsquery, Tsvector, Uuid, Varbit, Varchar, Xml,
        };
        const BYTES: Oids = Oids { scalar: 17, array: 1001 };
        const DOCUMENT: Oids = Oids { scalar: 114, array: 199 };
        const BOX: Oids = Oids { scalar: 25, array: 1020 };
        match built_in {
            Bool => Self::new(["boolean"; 2], [Self::TEXT, Oids { scalar: 16, array: 1000 }]),
            Int2 | Int4 | Oid | Float4 | Float8 => Self::new(["number"; 2], [Self::TEXT, Oids { scalar: 701, array: 1022 }]),
            Int8 => Self::new(["bigint | number | `${bigint}`", "`${bigint}`"], [Self::TEXT; 2]),
            Numeric(_) | Money => Self::new(["string | number | bigint", "string"], [Self::TEXT; 2]),
            Bytea => Self::new(["Uint8Array"; 2], [BYTES; 2]),
            Date => Self::new(["Date | string", "Date"], [Self::TEXT, Oids { scalar: 1082, array: 1182 }]),
            Timestamp => Self::new(["Date | string", "Date"], [Self::TEXT, Oids { scalar: 1114, array: 1115 }]),
            Timestamptz => Self::new(["Date | string", "Date"], [Self::TEXT, Oids { scalar: 1184, array: 1185 }]),
            Json | Jsonb => Self::new(["postgres.JSONValue", "unknown"], [DOCUMENT; 2]),
            Box => Self::new(["string"; 2], [BOX; 2]),
            Text | Varchar | Bpchar | Char | Name | Time | Timetz | Interval | Uuid | Inet | Cidr | Bit | Varbit | Macaddr | Macaddr8 | Jsonpath | Xml | Tsvector | Tsquery | Point | Line | Lseg
            | Path | Polygon | Circle => Self::new(["string"; 2], [Self::TEXT; 2]),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>, queries: &BTreeMap<&str, Vec<&Query<'_>>>) -> Files {
    let databases = resolve(&PostgresJs, queries)?;
    let types = format!("export interface Queries {}", object(databases.iter().map(|database| member("readonly ", database, signature, ";")), ""));
    let queries = object(databases.iter().map(|database| member("", database, function, ",")), "");
    let queries = exported(Some("Named SQL queries of each database, for a Postgres.js client or transaction."), "queries", "Queries", &queries);
    let source = join(["import { default as postgres } from \"postgres\";".to_owned(), include_str!("queries.ts").to_owned(), types, queries]);
    Ok(vec![access.beside("queries.ts", titled(access, "Queries", &source))])
}

fn member(modifier: &str, database: &Database<'_, PostgresJs>, render: fn(&Function<'_, PostgresJs>) -> String, end: &str) -> String {
    format!("{modifier}{}: {}{end}", literal_key(database.resource), object(database.functions.iter().map(render), "    "))
}

fn signature(Function { query, name, parameters, columns }: &Function<'_, PostgresJs>) -> String {
    let parameters = iter::zip(1.., parameters).map(|(number, parameter)| format!(", ${number}: {}", parameter.codec.accepted.annotation(parameter.form)));
    let columns = iter::zip(&query.description.columns, columns).map(|(column, value)| format!("readonly {}: {};", literal_key(&column.name), value.codec.returned.annotation(value.form)));
    format!(
        "/** SQL of `{name}.sql`. */
        readonly {}: (sql: postgres.ISql<{{}}>{}) => postgres.PendingQuery<{}[]>;",
        literal_key(name),
        parameters.format(""),
        object(columns, "        ")
    )
}

fn function(Function { query, name, parameters, columns }: &Function<'_, PostgresJs>) -> String {
    let names = (1..=parameters.len()).map(|number| format!(", ${number}"));
    let parameters = iter::zip(1.., parameters).map(|(number, parameter)| format!("[{}, ${number}]", parameter.codec.accepted.oid(parameter.form)));
    let columns = columns.iter().map(|column| column.codec.returned.oid(column.form));
    let statement = query.description.sql.replace('\\', r"\\").replace('`', r"\`").replace("${", r"\${").replace('\r', r"\r");
    format!("{}: (sql{}) => driver.run(sql, `\\\n{statement}`, [{}], [{}]),", literal_key(name), names.format(""), parameters.format(", "), columns.format(", "))
}
