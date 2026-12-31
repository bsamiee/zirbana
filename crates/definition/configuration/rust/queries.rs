use core::iter;
use std::collections::BTreeSet;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_bindings::rust::identifier;
use zirbana_bindings::{pascal, unique_names};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::statements::{BuiltIn, Digits, Type};

use super::file;
use crate::access::Access;
use crate::queries::{Column, Database, Driver, Enumeration, Function, Items, Parameter, Query, QueryError, Scalar, Value, resolve};

// --- [VALUES] --------------------------------------------------------------------------

const DRIVER: &str = "sqlx/postgres";

const NUMERIC: &[(&str, Native)] = &[("sqlx/bigdecimal", Native::Reference("sqlx::types::BigDecimal")), ("sqlx/rust_decimal", Native::Value("sqlx::types::Decimal"))];

// --- [TYPES] ---------------------------------------------------------------------------

struct Sqlx<'app> {
    features: &'app BTreeSet<String>,
}

impl Driver for Sqlx<'_> {
    type Text = String;
    type Reading = &'static str;

    fn name(&self, file: &str) -> String { pascal(file) }

    fn reserved(&self, _: &str, functions: &[String]) -> Vec<String> {
        let words = ["Citext", "Option", "Result", "Self", "String", "Vec"].map(str::to_owned);
        functions.iter().map(|name| format!("{name}Row")).chain(words).collect()
    }

    fn parameter(&self, number: usize, value: Value<'_>) -> Result<Parameter<String>, Vec<&'static str>> {
        let codec = self.codec(&value.scalar).or_else(|features| match value.scalar {
            Scalar::BuiltIn(BuiltIn::Numeric(_)) => self.enabled(NUMERIC).map(Codec::from),
            Scalar::BuiltIn(_) | Scalar::Enumeration(_) | Scalar::Range { .. } | Scalar::Extension(_) | Scalar::Unmapped => Err(features),
        });
        let (Codec { owned, borrowed, send }, name) = (codec?, format!("p{number}"));
        let convert = send.map(|send| match value.items {
            None => send.to_owned(),
            Some(Items { is_nullable: true, .. }) => format!("|items: &'q [Option<{owned}>]| items.iter().map(|item| item.as_deref().map({send})).collect::<Vec<_>>()"),
            Some(Items { is_nullable: false, .. }) => format!("|items: &'q [{owned}]| items.iter().map(|item| {send}(item)).collect::<Vec<_>>()"),
        });
        let argument = match convert {
            None => name.clone(),
            Some(convert) if value.is_nullable => format!("{name}.map({convert})"),
            Some(convert) => format!("({convert})({name})"),
        };
        let annotation = annotation(&value, if value.items.is_some() { owned } else { borrowed }, |item| format!("&'q [{item}]"));
        Ok(Parameter { annotation: format!("{name}: {annotation}"), argument: format!(".bind({argument})") })
    }

    fn column(&self, _: usize, value: Value<'_>) -> Result<Column<String, &'static str>, Vec<&'static str>> {
        let Codec { owned, .. } = self.codec(&value.scalar)?;
        let is_registered = matches!(value.scalar, Scalar::BuiltIn(_) | Scalar::Enumeration(_) | Scalar::Range { .. }) && value.items.is_none_or(|items| !items.is_domain);
        Ok(Column { annotation: annotation(&value, owned, |item| format!("Vec<{item}>")), reading: if is_registered { "try_get" } else { "try_get_unchecked" } })
    }
}

impl Sqlx<'_> {
    fn codec(&self, scalar: &Scalar<'_>) -> Result<Codec, Vec<&'static str>> {
        match scalar {
            Scalar::BuiltIn(built_in) => self.enabled(candidates(*built_in)).map(Codec::from),
            Scalar::Enumeration(Enumeration { name, .. }) => Ok(Codec { owned: name.clone(), borrowed: name.clone(), send: None }),
            Scalar::Range { subtype, .. } => {
                let subtype = self.enabled(candidates(*subtype).iter().filter(|(feature, _)| feature.starts_with("sqlx/")))?;
                let owned = format!("sqlx::postgres::types::PgRange<{}>", Codec::from(subtype).owned);
                let borrowed = format!("&'q {owned}");
                Ok(Codec { owned, borrowed, send: None })
            }
            Scalar::Extension(QualifiedName { name, .. }) => extension(name).map(Codec::from).ok_or_else(Vec::new),
            Scalar::Unmapped => Err(Vec::new()),
        }
    }

    fn enabled(&self, candidates: impl IntoIterator<Item = &'static (&'static str, Native)>) -> Result<Native, Vec<&'static str>> {
        let candidates = candidates.into_iter().collect_vec();
        let native = candidates.iter().find(|(feature, _)| self.features.contains(*feature)).map(|(_, native)| *native);
        native.ok_or_else(|| candidates.iter().map(|(feature, _)| *feature).collect())
    }
}

#[derive(Clone, Copy)]
enum Native {
    Text(Option<&'static str>),
    Bytes,
    Value(&'static str),
    Reference(&'static str),
}

struct Codec {
    owned: String,
    borrowed: String,
    send: Option<&'static str>,
}

impl From<Native> for Codec {
    fn from(native: Native) -> Self {
        let (owned, borrowed, send) = match native {
            Native::Text(send) => ("String", "&'q str".to_owned(), send),
            Native::Bytes => ("Vec<u8>", "&'q [u8]".to_owned(), None),
            Native::Value(name) => (name, name.to_owned(), None),
            Native::Reference(name) => (name, format!("&'q {name}"), None),
        };
        Self { owned: owned.to_owned(), borrowed, send }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>) -> Result<String, NEVec<QueryError>> {
    let resolved = resolve(&Sqlx { features: access.features }, access.queries);
    if !access.features.contains(DRIVER) {
        let repeated = resolved.err().into_iter().flatten().filter(|refusal| !matches!(refusal, QueryError::UnsupportedType { .. }));
        return Err(NEVec::from((QueryError::MissingDriver, repeated.collect())));
    }
    let databases = resolved?;
    Ok(file(access, "Queries", &format!("{}\n{}", include_str!("queries/runtime.rs"), databases.iter().map(database).join("\n"))))
}

fn database(Database { resource, enumerations, functions }: &Database<'_, Sqlx<'_>>) -> String {
    let citext = functions.iter().flat_map(|function| function.query.scalars()).find_map(|scalar| if let Type::Other(name) = scalar { Some(name).filter(|name| name.name == "citext") } else { None });
    let citext = citext.map(|name| {
        let name = quoted_name(name);
        format!("    text!(Citext, with_name({name:?}), array_of({name:?}));\n")
    });
    let enumerations = enumerations.iter().map(|Enumeration { type_name, labels, name }| {
        let variants = iter::zip(unique_names(["Self"], labels.iter().map(|label| pascal(label))), *labels).map(|(variant, label)| format!("{variant} = {label:?}, "));
        format!("    enumeration!({name} = {:?} {{ {}}});\n", quoted_name(type_name), variants.format(""))
    });
    format!("/// Named SQL queries of `{resource}`.\npub mod {} {{\n{}}}\n", identifier(resource), citext.into_iter().chain(enumerations).chain(functions.iter().map(function)).join("\n"))
}

fn function(Function { query, name, parameters, columns }: &Function<'_, Sqlx<'_>>) -> String {
    let Query { description, .. } = query;
    let (file, row) = (&description.name, &format!("{name}Row"));
    let members = unique_names([], description.columns.iter().map(|column| identifier(&column.name)));
    let (declaration, output, call) = if columns.is_empty() {
        (String::new(), "Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>".to_owned(), "query::<sqlx::Postgres>".to_owned())
    } else {
        (row_type(file, row, &members, columns), format!("QueryAs<'q, sqlx::Postgres, {row}, sqlx::postgres::PgArguments>"), format!("query_as::<sqlx::Postgres, {row}>"))
    };
    format!(
        "{declaration}    /// SQL of `{file}.sql`, for any executor of `sqlx`.
    pub fn {}<'q>({}) -> sqlx::query::{output} {{ sqlx::{call}({:?}){} }}
",
        identifier(file),
        parameters.iter().map(|parameter| &parameter.annotation).join(", "),
        description.sql,
        parameters.iter().map(|parameter| &parameter.argument).join("")
    )
}

fn row_type(file: &str, row: &str, members: &[String], columns: &[Column<String, &'static str>]) -> String {
    let fields = iter::zip(members, columns).map(|(member, column)| format!("        pub {member}: {},\n", column.annotation)).join("");
    let reads = iter::zip(members, columns).enumerate().map(|(index, (member, column))| format!("{member}: sqlx::Row::{}(row, {index}_usize)?", column.reading)).join(", ");
    format!(
        "    /// Row of `{file}.sql`.
    #[derive(Debug, Clone, PartialEq)]
    pub struct {row} {{
{fields}    }}

    impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for {row} {{
        fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {{ Ok(Self {{ {reads} }}) }}
    }}

"
    )
}

const fn candidates(built_in: BuiltIn) -> &'static [(&'static str, Native)] {
    use Native::{Bytes, Reference, Text, Value};
    match built_in {
        BuiltIn::Bool => &[(DRIVER, Value("bool"))],
        BuiltIn::Char => &[(DRIVER, Value("i8"))],
        BuiltIn::Int2 => &[(DRIVER, Value("i16"))],
        BuiltIn::Int4 => &[(DRIVER, Value("i32"))],
        BuiltIn::Int8 => &[(DRIVER, Value("i64"))],
        BuiltIn::Oid => &[(DRIVER, Value("sqlx::postgres::types::Oid"))],
        BuiltIn::Float4 => &[(DRIVER, Value("f32"))],
        BuiltIn::Float8 => &[(DRIVER, Value("f64"))],
        BuiltIn::Money => &[(DRIVER, Value("sqlx::postgres::types::PgMoney"))],
        BuiltIn::Numeric(Some(Digits { precision: 0..=28, scale: 0..=28 })) => &[("sqlx/rust_decimal", Value("sqlx::types::Decimal")), ("sqlx/bigdecimal", Reference("sqlx::types::BigDecimal"))],
        BuiltIn::Numeric(_) => &[("sqlx/bigdecimal", Reference("sqlx::types::BigDecimal"))],
        BuiltIn::Text => &[(DRIVER, Text(None))],
        BuiltIn::Varchar => &[(DRIVER, Text(Some("super::Varchar")))],
        BuiltIn::Bpchar => &[(DRIVER, Text(Some("super::Bpchar")))],
        BuiltIn::Name => &[(DRIVER, Text(Some("super::Name")))],
        BuiltIn::Bytea => &[(DRIVER, Bytes)],
        BuiltIn::Date => &[("jiff-sqlx/postgres", Value("jiff_sqlx::Date")), ("sqlx/time", Value("sqlx::types::time::Date")), ("sqlx/chrono", Value("sqlx::types::chrono::NaiveDate"))],
        BuiltIn::Time => &[("jiff-sqlx/postgres", Value("jiff_sqlx::Time")), ("sqlx/time", Value("sqlx::types::time::Time")), ("sqlx/chrono", Value("sqlx::types::chrono::NaiveTime"))],
        BuiltIn::Timetz => &[
            ("sqlx/time", Value("sqlx::postgres::types::PgTimeTz<sqlx::types::time::Time, sqlx::types::time::UtcOffset>")),
            ("sqlx/chrono", Value("sqlx::postgres::types::PgTimeTz<sqlx::types::chrono::NaiveTime, sqlx::types::chrono::FixedOffset>")),
        ],
        BuiltIn::Timestamp =>
            &[("jiff-sqlx/postgres", Value("jiff_sqlx::DateTime")), ("sqlx/time", Value("sqlx::types::time::PrimitiveDateTime")), ("sqlx/chrono", Value("sqlx::types::chrono::NaiveDateTime"))],
        BuiltIn::Timestamptz => &[
            ("jiff-sqlx/postgres", Value("jiff_sqlx::Timestamp")),
            ("sqlx/time", Value("sqlx::types::time::OffsetDateTime")),
            ("sqlx/chrono", Value("sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>")),
        ],
        BuiltIn::Interval => &[(DRIVER, Value("sqlx::postgres::types::PgInterval"))],
        BuiltIn::Uuid => &[("sqlx/uuid", Value("sqlx::types::Uuid"))],
        BuiltIn::Inet | BuiltIn::Cidr => &[("sqlx/ipnetwork", Value("sqlx::types::ipnetwork::IpNetwork")), ("sqlx/ipnet", Value("sqlx::types::ipnet::IpNet"))],
        BuiltIn::Macaddr => &[("sqlx/mac_address", Value("sqlx::types::mac_address::MacAddress"))],
        BuiltIn::Bit | BuiltIn::Varbit => &[("sqlx/bit-vec", Reference("sqlx::types::BitVec"))],
        BuiltIn::Json | BuiltIn::Jsonb => &[("sqlx/json", Reference("sqlx::types::JsonValue")), ("sqlx/default", Reference("sqlx::types::JsonValue"))],
        BuiltIn::Point => &[(DRIVER, Reference("sqlx::postgres::types::PgPoint"))],
        BuiltIn::Line => &[(DRIVER, Reference("sqlx::postgres::types::PgLine"))],
        BuiltIn::Lseg => &[(DRIVER, Reference("sqlx::postgres::types::PgLSeg"))],
        BuiltIn::Box => &[(DRIVER, Reference("sqlx::postgres::types::PgBox"))],
        BuiltIn::Path => &[(DRIVER, Reference("sqlx::postgres::types::PgPath"))],
        BuiltIn::Polygon => &[(DRIVER, Reference("sqlx::postgres::types::PgPolygon"))],
        BuiltIn::Circle => &[(DRIVER, Reference("sqlx::postgres::types::PgCircle"))],
        BuiltIn::Macaddr8 | BuiltIn::Jsonpath | BuiltIn::Xml | BuiltIn::Tsvector | BuiltIn::Tsquery => &[],
    }
}

fn extension(name: &str) -> Option<Native> {
    match name {
        "citext" => Some(Native::Text(Some("Citext"))),
        "cube" => Some(Native::Reference("sqlx::postgres::types::PgCube")),
        "hstore" => Some(Native::Reference("sqlx::postgres::types::PgHstore")),
        "lquery" => Some(Native::Reference("sqlx::postgres::types::PgLQuery")),
        "ltree" => Some(Native::Reference("sqlx::postgres::types::PgLTree")),
        "void" => Some(Native::Value("()")),
        _ => None,
    }
}

fn quoted_name(QualifiedName { schema, name }: &QualifiedName) -> String { [schema, name].map(|part| format!("\"{}\"", part.replace('"', "\"\""))).join(".") }

fn annotation(value: &Value<'_>, scalar: String, list: impl Fn(String) -> String) -> String { value.annotation(scalar, |item| format!("Option<{item}>"), list) }
