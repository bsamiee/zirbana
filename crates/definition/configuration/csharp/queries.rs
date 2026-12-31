use core::iter;

use genco::quote;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::names::DOTNET_MEMBERS;
use zirbana_bindings::csharp::literal;
use zirbana_bindings::{pascal, unique_names};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::statements::{BuiltIn, Digits};

use super::{file, template};
use crate::access::Access;
use crate::queries::{Column, Database, Driver, Enumeration, Function, Items, Parameter, QueryError, Scalar, Value, resolve};

// --- [VALUES] --------------------------------------------------------------------------

const RUNTIME: [&str; 17] =
    ["CancellationToken", "Database", "Each", "Labels", "Npgsql", "NpgsqlTypes", "Numeric", "Queries", "Read", "Statement", "System", "Task", "Text", "Typed", "Unzoned", "Utc", "Zirbana"];

// --- [TYPES] ---------------------------------------------------------------------------

struct Npgsql;

impl Driver for Npgsql {
    type Text = String;
    type Reading = Reading;

    fn name(&self, file: &str) -> String { pascal(file) }

    fn reserved(&self, resource: &str, functions: &[String]) -> Vec<String> {
        let members = functions.iter().flat_map(|name| [format!("{name}Row"), format!("{name}Async")]);
        iter::chain(RUNTIME, DOTNET_MEMBERS.iter().copied()).map(str::to_owned).chain([class(resource)]).chain(members).collect()
    }

    fn parameter(&self, number: usize, value: Value<'_>) -> Result<Parameter<String>, Vec<&'static str>> {
        let codec = Codec::from(&value.scalar);
        let (value, name) = (codec.wire.carried(value), format!("p{number}"));
        let argument = match (codec.wire, value.items) {
            (Wire::Text, _) => format!("Text({name})"),
            (Wire::Numeric, _) => format!("Text(Numeric.Write({name}))"),
            (Wire::Typed { data_type, write: None, .. }, None) => format!("Typed({name}, {})", literal(&data_type)),
            (Wire::Typed { data_type, write: None, .. }, Some(_)) => format!("Typed({name}, {})", literal(&format!("{data_type}[]"))),
            (Wire::Typed { data_type, write: Some(write), .. }, None) => format!("Typed({write}({name}), {})", literal(&data_type)),
            (Wire::Typed { data_type, write: Some(write), .. }, Some(_)) => format!("Typed(Each({name}, static value => {write}(value)), {})", literal(&format!("{data_type}[]"))),
        };
        Ok(Parameter { annotation: format!("{} {name}, ", annotation(&value, codec.annotation)), argument })
    }

    fn column(&self, index: usize, value: Value<'_>) -> Result<Column<String, Reading>, Vec<&'static str>> {
        let Codec { annotation: scalar, wire } = Codec::from(&value.scalar);
        let (is_text, value) = (matches!(wire, Wire::Text | Wire::Numeric), wire.carried(value));
        let read = |annotation: &str| if value.is_nullable { format!("Read<{annotation}>(reader, {index})") } else { format!("reader.GetFieldValue<{annotation}>({index})") };
        let converted = |convert: &str| {
            if value.is_nullable { format!("{} is {{ }} value{index} ? {convert}(value{index}) : null", read("string?")) } else { format!("{convert}({})", read("string")) }
        };
        let read = match (&wire, value.items) {
            (Wire::Text | Wire::Typed { read: None, .. }, _) => read(&annotation(&value, scalar.clone())),
            (Wire::Numeric, None) => converted("Numeric.Read"),
            (Wire::Numeric, Some(_)) => converted("Numeric.ReadItems"),
            (Wire::Typed { read: Some(convert), .. }, None) => converted(convert),
            (Wire::Typed { read: Some(convert), .. }, Some(items)) => {
                let label = if items.is_nullable { format!("label is null ? ({scalar}?)null : {convert}(label)") } else { format!("{convert}(label)") };
                format!("Each({}, static label => {label})", read(&annotation(&value, "string".to_owned())))
            }
        };
        Ok(Column { annotation: annotation(&value, scalar), reading: Reading { expression: read, is_text } })
    }
}

struct Reading {
    expression: String,
    is_text: bool,
}

enum Wire {
    Text,
    Numeric,
    Typed { data_type: String, write: Option<String>, read: Option<String> },
}

impl Wire {
    fn carried<'query>(&self, value: Value<'query>) -> Value<'query> {
        let items = match self {
            Self::Text => None,
            Self::Numeric => value.items.map(|items| Items { is_nullable: true, ..items }),
            Self::Typed { .. } => value.items,
        };
        Value { items, ..value }
    }
}

struct Codec {
    annotation: String,
    wire: Wire,
}

impl Codec {
    fn new(annotation: &str, data_type: String, write: Option<&str>) -> Self {
        Self { annotation: annotation.to_owned(), wire: Wire::Typed { data_type, write: write.map(str::to_owned), read: None } }
    }

    fn text() -> Self { Self { annotation: "string".to_owned(), wire: Wire::Text } }
}

impl From<&Scalar<'_>> for Codec {
    fn from(scalar: &Scalar<'_>) -> Self {
        match scalar {
            Scalar::BuiltIn(built_in) => (*built_in).into(),
            Scalar::Enumeration(Enumeration { type_name: QualifiedName { schema, name }, name: member, .. }) => {
                let [write, read] = ["Write", "Read"].map(|direction| Some(format!("{member}Labels.{direction}")));
                Self { annotation: member.clone(), wire: Wire::Typed { data_type: format!("{schema}.{name}"), write, read } }
            }
            Scalar::Range { name, subtype: subtype @ (BuiltIn::Int4 | BuiltIn::Int8 | BuiltIn::Date) } =>
                Self::new(&format!("NpgsqlTypes.NpgsqlRange<{}>", Self::from(*subtype).annotation), (*name).to_owned(), None),
            Scalar::Extension(QualifiedName { schema, name }) if name == "citext" => Self::new("string", format!("{schema}.{name}"), None),
            Scalar::Range { .. } | Scalar::Extension(_) | Scalar::Unmapped => Self::text(),
        }
    }
}

impl From<BuiltIn> for Codec {
    fn from(built_in: BuiltIn) -> Self {
        let native = |annotation: &str| Self::new(annotation, <&str>::from(built_in).to_owned(), None);
        match built_in {
            BuiltIn::Bool => native("bool"),
            BuiltIn::Int2 => native("short"),
            BuiltIn::Int4 => native("int"),
            BuiltIn::Int8 => native("long"),
            BuiltIn::Oid => native("uint"),
            BuiltIn::Float4 => native("float"),
            BuiltIn::Float8 => native("double"),
            BuiltIn::Numeric(Some(digits)) if fits_decimal(digits) => native("decimal"),
            BuiltIn::Numeric(_) => Self { annotation: "Numeric".to_owned(), wire: Wire::Numeric },
            BuiltIn::Money => native("decimal"),
            BuiltIn::Bytea => native("byte[]"),
            BuiltIn::Date => native("System.DateOnly"),
            BuiltIn::Time => native("System.TimeOnly"),
            BuiltIn::Timetz => native("System.DateTimeOffset"),
            BuiltIn::Timestamp => Self::new("System.DateTime", "timestamp".to_owned(), Some("Unzoned")),
            BuiltIn::Timestamptz => Self::new("System.DateTimeOffset", "timestamptz".to_owned(), Some("Utc")),
            BuiltIn::Interval => native("NpgsqlTypes.NpgsqlInterval"),
            BuiltIn::Uuid => native("System.Guid"),
            BuiltIn::Inet => native("NpgsqlTypes.NpgsqlInet"),
            BuiltIn::Cidr => native("System.Net.IPNetwork"),
            BuiltIn::Macaddr | BuiltIn::Macaddr8 => native("System.Net.NetworkInformation.PhysicalAddress"),
            BuiltIn::Json | BuiltIn::Jsonb => native("System.Text.Json.JsonElement"),
            BuiltIn::Bit | BuiltIn::Varbit => native("System.Collections.BitArray"),
            BuiltIn::Tsvector => native("NpgsqlTypes.NpgsqlTsVector"),
            BuiltIn::Tsquery => native("NpgsqlTypes.NpgsqlTsQuery"),
            BuiltIn::Point => native("NpgsqlTypes.NpgsqlPoint"),
            BuiltIn::Line => native("NpgsqlTypes.NpgsqlLine"),
            BuiltIn::Lseg => native("NpgsqlTypes.NpgsqlLSeg"),
            BuiltIn::Box => native("NpgsqlTypes.NpgsqlBox"),
            BuiltIn::Path => native("NpgsqlTypes.NpgsqlPath"),
            BuiltIn::Polygon => native("NpgsqlTypes.NpgsqlPolygon"),
            BuiltIn::Circle => native("NpgsqlTypes.NpgsqlCircle"),
            BuiltIn::Text | BuiltIn::Varchar | BuiltIn::Bpchar | BuiltIn::Name | BuiltIn::Jsonpath | BuiltIn::Xml => native("string"),
            BuiltIn::Char => Self::text(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>) -> Result<String, NEVec<QueryError>> {
    let databases = resolve(&Npgsql, access.queries)?;
    let runtime = template(include_str!("Queries.cs"), access);
    let databases = databases.iter().map(database).join("\n");
    Ok(file(&access.heading("Queries"), &quote!($(format!("{runtime}\npublic static partial class Queries\n{{\n{databases}}}")))))
}

fn class(resource: &str) -> String {
    match pascal(resource) {
        name if RUNTIME.contains(&name.as_str()) => format!("{name}_"),
        name => name,
    }
}

fn database(Database { resource, enumerations, functions }: &Database<'_, Npgsql>) -> String {
    let members = iter::chain(enumerations.iter().map(enumeration), functions.iter().map(method)).join("\n");
    format!(
        "    /// <summary>Named SQL queries of `{resource}`.</summary>
    public static class {}
    {{
{members}    }}
",
        class(resource)
    )
}

fn enumeration(Enumeration { labels, name, .. }: &Enumeration<'_>) -> String {
    let members = iter::zip(unique_names([name.as_str()], labels.iter().map(|label| pascal(label))), *labels).collect_vec();
    format!(
        "        public enum {name}
        {{
{}        }}

        private static readonly Labels<{name}> {name}Labels = new({});
",
        members.iter().format_with("", |(member, _), format| format(&format_args!("            {member},\n"))),
        members.iter().format_with(", ", |(member, label), format| format(&format_args!("({name}.{member}, {})", literal(label))))
    )
}

fn method(Function { query, name, parameters, columns }: &Function<'_, Npgsql>) -> String {
    let file = &query.description.name;
    let text_columns = if columns.iter().any(|column| column.reading.is_text) { format!(", [{}]", columns.iter().map(|column| column.reading.is_text).join(", ")) } else { String::new() };
    let statement = format!("new Statement({}, [{}]{text_columns})", literal(&query.description.sql), parameters.iter().map(|parameter| &parameter.argument).join(", "));
    let signature = format!("{name}Async(Database database, {}CancellationToken cancellationToken = default)", parameters.iter().map(|parameter| &parameter.annotation).join(""));
    if columns.is_empty() {
        return format!(
            "        /// <summary>Runs `{file}.sql` and returns the number of rows it changed.</summary>
        public static Task<int> {signature} =>
            {statement}.ExecuteAsync(database, cancellationToken);
"
        );
    }
    let row = &format!("{name}Row");
    let members = unique_names(DOTNET_MEMBERS.iter().copied().chain([row.as_str()]), query.description.columns.iter().map(|column| pascal(&column.name)));
    let fields = iter::zip(columns, members).map(|(column, member)| format!("{} {member}", column.annotation)).join(", ");
    let values = columns.iter().map(|column| &column.reading.expression).join(", ");
    format!(
        "        public sealed record {row}({fields});

        /// <summary>Runs `{file}.sql` when its rows are read, and holds one row at a time.</summary>
        public static IAsyncEnumerable<{row}> {signature} =>
            {statement}.ReadAsync(database, static reader => new {row}({values}), cancellationToken);
"
    )
}

fn annotation(value: &Value<'_>, scalar: String) -> String { value.annotation(scalar, |value| format!("{value}?"), |item| format!("{item}[]")) }

fn fits_decimal(Digits { precision, scale }: Digits) -> bool {
    const DIGITS: i32 = 28;
    i32::from(scale) <= DIGITS && i32::from(precision) - i32::from(scale.min(0)) <= DIGITS
}
