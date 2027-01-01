use core::iter;
use std::collections::BTreeMap;

use genco::lang::csharp;
use genco::quote;
use itertools::Itertools;
use zirbana::names::DOTNET_MEMBERS;
use zirbana_bindings::csharp::{documentation, literal};
use zirbana_bindings::{pascal, unique_names};
use zirbana_postgres::installation::QualifiedName;
use zirbana_postgres::statements::{BuiltIn, Digits};

use super::{QUERIES, file, template};
use crate::access::Access;
use crate::queries::{Database, Driver, Enumeration, Form, Function, Items, Place, Query, Scalar, Value, resolve};
use crate::reader::Files;

// --- [VALUES] --------------------------------------------------------------------------

const ROOTS: [&str; 5] = ["CancellationToken", "NpgsqlTypes", "Queries", "Sql", "System"];

// --- [TYPES] ---------------------------------------------------------------------------

struct Npgsql;

impl Driver for Npgsql {
    type Codec = Codec;

    fn reserved(&self, resource: &str, functions: &[String]) -> Vec<String> {
        let members = functions.iter().flat_map(|name| [format!("{name}Row"), format!("{name}Async")]);
        iter::chain(ROOTS, DOTNET_MEMBERS.iter().copied()).map(str::to_owned).chain([class(resource)]).chain(members).collect()
    }

    fn codec(&self, _: &Place, scalar: &Scalar<'_>) -> Result<Codec, Vec<&'static str>> {
        Ok(match scalar {
            Scalar::BuiltIn(built_in) => (*built_in).into(),
            Scalar::Enumeration(Enumeration { type_name: QualifiedName { schema, name }, name: member, .. }) => {
                let [write, read] = ["Write", "Read"].map(|direction| Some(format!("{member}Labels.{direction}")));
                Codec { annotation: member.clone(), data_type: Some(format!("{schema}.{name}")), write, read }
            }
            Scalar::Range { name, subtype: subtype @ (BuiltIn::Int4 | BuiltIn::Int8 | BuiltIn::Date) } =>
                Codec::new(&format!("NpgsqlTypes.NpgsqlRange<{}>", Codec::from(*subtype).annotation), Some((*name).to_owned()), None),
            Scalar::Extension(QualifiedName { schema, name }) if name == "citext" => Codec::new("string", Some(format!("{schema}.{name}")), None),
            Scalar::Range { .. } | Scalar::Extension(_) | Scalar::Unmapped => Codec::new("string", None, None),
        })
    }
}

struct Codec {
    annotation: String,
    data_type: Option<String>,
    write: Option<String>,
    read: Option<String>,
}

impl Codec {
    fn new(annotation: &str, data_type: Option<String>, write: Option<&str>) -> Self { Self { annotation: annotation.to_owned(), data_type, write: write.map(str::to_owned), read: None } }

    fn carried(&self, form: Form) -> Form {
        let items = match (&self.data_type, &self.read) {
            (Some(_), _) => form.items,
            (None, Some(_)) => form.items.map(|items| Items { is_nullable: true, ..items }),
            (None, None) => None,
        };
        Form { items, ..form }
    }
}

impl From<BuiltIn> for Codec {
    fn from(built_in: BuiltIn) -> Self {
        let native = |annotation: &str| Self::new(annotation, Some(<&str>::from(built_in).to_owned()), None);
        match built_in {
            BuiltIn::Bool => native("bool"),
            BuiltIn::Int2 => native("short"),
            BuiltIn::Int4 => native("int"),
            BuiltIn::Int8 => native("long"),
            BuiltIn::Oid => native("uint"),
            BuiltIn::Float4 => native("float"),
            BuiltIn::Float8 => native("double"),
            BuiltIn::Numeric(Some(digits)) if fits_decimal(digits) => native("decimal"),
            BuiltIn::Numeric(_) => Self { read: Some("Sql.Numeric.Read".to_owned()), ..Self::new("Sql.Numeric", None, Some("Sql.Numeric.Write")) },
            BuiltIn::Money => native("decimal"),
            BuiltIn::Bytea => native("byte[]"),
            BuiltIn::Date => native("System.DateOnly"),
            BuiltIn::Time => native("System.TimeOnly"),
            BuiltIn::Timetz => native("System.DateTimeOffset"),
            BuiltIn::Timestamp => Self::new("System.DateTime", Some("timestamp".to_owned()), Some("Sql.Unzoned")),
            BuiltIn::Timestamptz => Self::new("System.DateTimeOffset", Some("timestamptz".to_owned()), Some("Sql.Utc")),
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
            BuiltIn::Char => Self::new("string", None, None),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>, queries: &BTreeMap<&str, Vec<&Query<'_>>>) -> Files {
    let databases = resolve(&Npgsql, queries)?;
    let body = quote! {
        $(template(include_str!("Queries.cs"), access))
        $['\n']
        $(documentation("summary", "Named SQL queries of each database, for Npgsql."))
        public static class Queries
        {
            $(for database in &databases join ($['\n']) => $(self::database(database)))
        }
    };
    Ok(vec![access.beside(QUERIES, file(&access.heading("Queries"), &body))])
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

fn method(Function { query, name, parameters, columns }: &Function<'_, Npgsql>) -> csharp::Tokens {
    let file = &query.description.name;
    let (parameters, arguments): (Vec<_>, Vec<_>) = iter::zip(1.., parameters).map(|(number, value)| parameter(&format!("p{number}"), value)).unzip();
    let texts = columns.iter().map(|value| value.codec.data_type.is_none()).collect_vec();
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
    let fields = iter::zip(columns, members).map(|(value, member)| format!("{} {member}", annotation(value.codec.carried(value.form), &value.codec.annotation))).join(", ");
    let values = columns.iter().enumerate().map(|(index, value)| reading(index, value)).join(", ");
    quote! {
        public sealed record $row($fields);
        $['\n']
        $(documentation("summary", &format!("Runs `{file}.sql` when its rows are read, and holds one row at a time.")))
        public static IAsyncEnumerable<$row> $signature =>
            $statement.ReadAsync(database, static reader => new $row($values), cancellationToken);
    }
}

fn parameter(name: &str, Value { form, codec, .. }: &Value<'_, Codec>) -> (String, String) {
    let value = match (&codec.write, &codec.data_type, form.items) {
        (None, ..) => name.to_owned(),
        (Some(write), Some(_), Some(_)) => format!("Sql.Each({name}, static value => {write}(value))"),
        (Some(write), ..) => format!("{write}({name})"),
    };
    let typed = |data_type: &String| format!("Sql.Typed({value}, {})", literal(&format!("{data_type}{}", form.items.map_or("", |_| "[]"))));
    let argument = codec.data_type.as_ref().map_or_else(|| format!("Sql.Text({value})"), typed);
    (format!("{} {name}, ", annotation(codec.carried(*form), &codec.annotation)), argument)
}

fn reading(index: usize, Value { form, codec, .. }: &Value<'_, Codec>) -> String {
    let (form, scalar) = (codec.carried(*form), &codec.annotation);
    let read = |annotation: &str| if form.is_nullable { format!("Sql.Read<{annotation}>(reader, {index})") } else { format!("reader.GetFieldValue<{annotation}>({index})") };
    let converted = |convert: &str| {
        if form.is_nullable { format!("{} is {{ }} value{index} ? {convert}(value{index}) : null", read("string?")) } else { format!("{convert}({})", read("string")) }
    };
    match (&codec.read, &codec.data_type, form.items) {
        (None, ..) => read(&annotation(form, scalar)),
        (Some(convert), _, None) => converted(convert),
        (Some(convert), None, Some(_)) => converted(&format!("{convert}Items")),
        (Some(convert), Some(_), Some(items)) => {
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
