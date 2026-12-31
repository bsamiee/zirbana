use core::iter;

use genco::lang::csharp;
use genco::quote;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::names::DOTNET_MEMBERS;
use zirbana_bindings::csharp::{documentation, literal};
use zirbana_bindings::{pascal, unique_names};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::statements::{BuiltIn, Digits};

use super::{file, template};
use crate::access::Access;
use crate::errors::RenderError;
use crate::queries::{Database, Driver, Enumeration, Form, Function, Items, Place, Query, Scalar, Value, resolve};

// --- [VALUES] --------------------------------------------------------------------------

const ROOTS: [&str; 5] = ["CancellationToken", "NpgsqlTypes", "Queries", "Sql", "System"];

// --- [TYPES] ---------------------------------------------------------------------------

struct Npgsql;

impl Driver for Npgsql {
    type Codec = Codec;

    fn name(&self, file: &str) -> String { pascal(file) }

    fn reserved(&self, resource: &str, functions: &[String]) -> Vec<String> {
        let members = functions.iter().flat_map(|name| [format!("{name}Row"), format!("{name}Async")]);
        iter::chain(ROOTS, DOTNET_MEMBERS.iter().copied()).map(str::to_owned).chain([class(resource)]).chain(members).collect()
    }

    fn codec(&self, _: &Place, scalar: &Scalar<'_>) -> Result<Codec, Vec<&'static str>> { Ok(scalar.into()) }
}

enum Wire {
    Text,
    Numeric,
    Typed { data_type: String, write: Option<String>, read: Option<String> },
}

impl Wire {
    fn carried(&self, form: Form) -> Form {
        let items = match self {
            Self::Text => None,
            Self::Numeric => form.items.map(|items| Items { is_nullable: true, ..items }),
            Self::Typed { .. } => form.items,
        };
        Form { items, ..form }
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
            BuiltIn::Numeric(_) => Self { annotation: "Sql.Numeric".to_owned(), wire: Wire::Numeric },
            BuiltIn::Money => native("decimal"),
            BuiltIn::Bytea => native("byte[]"),
            BuiltIn::Date => native("System.DateOnly"),
            BuiltIn::Time => native("System.TimeOnly"),
            BuiltIn::Timetz => native("System.DateTimeOffset"),
            BuiltIn::Timestamp => Self::new("System.DateTime", "timestamp".to_owned(), Some("Sql.Unzoned")),
            BuiltIn::Timestamptz => Self::new("System.DateTimeOffset", "timestamptz".to_owned(), Some("Sql.Utc")),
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

pub(super) fn render(access: &Access<'_>, queries: &[Query<'_>]) -> Result<String, NEVec<RenderError>> {
    let databases = resolve(&Npgsql, queries).ok()?;
    let body = quote! {
        $(template(include_str!("Queries.cs"), access))
        $['\n']
        $(documentation("summary", "Named SQL queries of each database, for Npgsql."))
        public static class Queries
        {
            $(for database in &databases join ($['\n']) => $(self::database(database)))
        }
    };
    Ok(file(&access.heading("Queries"), &body))
}

fn class(resource: &str) -> String {
    match pascal(resource) {
        name if ROOTS.contains(&name.as_str()) => format!("{name}_"),
        name => name,
    }
}

fn database(Database { resource, enumerations, functions }: &Database<'_, Npgsql>) -> csharp::Tokens {
    let members = iter::chain(enumerations.iter().map(enumeration), functions.iter().map(method));
    quote! {
        $(documentation("summary", &format!("Named SQL queries of `{resource}`.")))
        public static class $(class(resource))
        {
            $(for member in members join ($['\n']) => $member)
        }
    }
}

fn enumeration(Enumeration { labels, name, .. }: &Enumeration<'_>) -> csharp::Tokens {
    let members = &iter::zip(unique_names([name.as_str()], labels.iter().map(|label| pascal(label))), *labels).collect_vec();
    quote! {
        public enum $name
        {
            $(for (member, _) in members => $member,$['\r'])
        }
        $['\n']
        private static readonly Sql.Labels<$name> $(name)Labels = new($(for (member, label) in members join (, ) => ($name.$member, $(literal(label)))));
    }
}

// --- [METHODS]

fn method(Function { query, name, parameters, columns }: &Function<'_, Npgsql>) -> csharp::Tokens {
    let file = &query.description.name;
    let (parameters, arguments): (Vec<_>, Vec<_>) = iter::zip(1.., parameters).map(|(number, value)| parameter(&format!("p{number}"), value)).unzip();
    let texts = columns.iter().map(|value| matches!(value.codec.wire, Wire::Text | Wire::Numeric)).collect_vec();
    let texts = if texts.contains(&true) { format!(", [{}]", texts.iter().format(", ")) } else { String::new() };
    let statement = &format!("new Sql.Statement({}, [{}]{texts})", literal(&query.description.sql), arguments.iter().format(", "));
    let signature = &format!("{name}Async(Sql.Database database, {}CancellationToken cancellationToken = default)", parameters.iter().format(""));
    if columns.is_empty() {
        return quote! {
            $(documentation("summary", &format!("Runs `{file}.sql` and returns the number of rows it changed.")))
            public static Task<int> $signature =>
                $statement.ExecuteAsync(database, cancellationToken);
        };
    }
    let row = &format!("{name}Row");
    let members = unique_names(DOTNET_MEMBERS.iter().copied().chain([row.as_str()]), query.description.columns.iter().map(|column| pascal(&column.name)));
    let fields = iter::zip(columns, members).map(|(value, member)| format!("{} {member}", annotation(value.codec.wire.carried(value.form), &value.codec.annotation))).join(", ");
    let values = columns.iter().enumerate().map(|(index, value)| reading(index, value)).join(", ");
    quote! {
        public sealed record $row($fields);
        $['\n']
        $(documentation("summary", &format!("Runs `{file}.sql` when its rows are read, and holds one row at a time.")))
        public static IAsyncEnumerable<$row> $signature =>
            $statement.ReadAsync(database, static reader => new $row($values), cancellationToken);
    }
}

fn parameter(name: &str, Value { form, codec: Codec { annotation: scalar, wire }, .. }: &Value<'_, Codec>) -> (String, String) {
    let argument = match wire {
        Wire::Text => format!("Sql.Text({name})"),
        Wire::Numeric => format!("Sql.Text(Sql.Numeric.Write({name}))"),
        Wire::Typed { data_type, write, .. } => {
            let (value, brackets) = match (write, form.items) {
                (None, items) => (name.to_owned(), items.map_or("", |_| "[]")),
                (Some(write), None) => (format!("{write}({name})"), ""),
                (Some(write), Some(_)) => (format!("Sql.Each({name}, static value => {write}(value))"), "[]"),
            };
            format!("Sql.Typed({value}, {})", literal(&format!("{data_type}{brackets}")))
        }
    };
    (format!("{} {name}, ", annotation(wire.carried(*form), scalar)), argument)
}

fn reading(index: usize, Value { form, codec: Codec { annotation: scalar, wire }, .. }: &Value<'_, Codec>) -> String {
    let form = wire.carried(*form);
    let read = |annotation: &str| if form.is_nullable { format!("Sql.Read<{annotation}>(reader, {index})") } else { format!("reader.GetFieldValue<{annotation}>({index})") };
    let converted = |convert: &str| {
        if form.is_nullable { format!("{} is {{ }} value{index} ? {convert}(value{index}) : null", read("string?")) } else { format!("{convert}({})", read("string")) }
    };
    match (wire, form.items) {
        (Wire::Text | Wire::Typed { read: None, .. }, _) => read(&annotation(form, scalar)),
        (Wire::Numeric, None) => converted("Sql.Numeric.Read"),
        (Wire::Numeric, Some(_)) => converted("Sql.Numeric.ReadItems"),
        (Wire::Typed { read: Some(convert), .. }, None) => converted(convert),
        (Wire::Typed { read: Some(convert), .. }, Some(items)) => {
            let label = if items.is_nullable { format!("label is null ? ({scalar}?)null : {convert}(label)") } else { format!("{convert}(label)") };
            format!("Sql.Each({}, static label => {label})", read(&annotation(form, "string")))
        }
    }
}

fn annotation(form: Form, scalar: &str) -> String { form.annotation(scalar.to_owned(), |value| format!("{value}?"), |item| format!("{item}[]")) }

fn fits_decimal(Digits { precision, scale }: Digits) -> bool {
    const DIGITS: i32 = 28;
    i32::from(scale) <= DIGITS && i32::from(precision) - i32::from(scale.min(0)) <= DIGITS
}
