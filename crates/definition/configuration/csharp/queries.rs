use core::iter;
use std::collections::BTreeMap;

use genco::quote;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::DOTNET_MEMBERS;
use zirbana_postgres::statements::{BuiltIn, Digits, Type, TypeName};

use super::{file, namespace};
use crate::messages::{pascal, unique_names};
use crate::queries::{Query, Shape, enumerations};
use crate::variables::Variables;

// --- [VALUES] --------------------------------------------------------------------------

const RUNTIME: [&str; 17] =
    ["CancellationToken", "Database", "Each", "Labels", "Npgsql", "NpgsqlTypes", "Numeric", "Queries", "Read", "Statement", "System", "Task", "Text", "Typed", "Unzoned", "Utc", "Zirbana"];

// --- [TYPES] ---------------------------------------------------------------------------

enum Wire {
    Text,
    Items { data_type: String, write: Option<String>, read: Option<String> },
    Numeric,
}

struct Mapping {
    annotation: String,
    wire: Wire,
}

impl Mapping {
    fn new(annotation: &str, data_type: String, write: Option<&str>) -> Self {
        Self { annotation: annotation.to_owned(), wire: Wire::Items { data_type, write: write.map(str::to_owned), read: None } }
    }

    fn text() -> Self { Self { annotation: "string".to_owned(), wire: Wire::Text } }

    fn annotated(&self, scalar: &str, shape: &Shape<'_>, is_nullable: bool) -> String {
        let array = match (&self.wire, shape) {
            (Wire::Text, _) | (Wire::Items { .. } | Wire::Numeric, Shape::Scalar(_)) => "",
            (Wire::Items { .. }, Shape::Array(element)) if element.is_required() => "[]",
            (Wire::Items { .. } | Wire::Numeric, Shape::Array(_)) => "?[]",
        };
        format!("{scalar}{array}{}", nullable(is_nullable))
    }

    fn argument(&self, shape: &Shape<'_>, parameter: &str) -> String {
        match (&self.wire, shape) {
            (Wire::Text, _) => format!("Text({parameter})"),
            (Wire::Numeric, _) => format!("Text(Numeric.Write({parameter}))"),
            (Wire::Items { data_type, write: None, .. }, Shape::Scalar(_)) => format!("Typed({parameter}, {})", literal(data_type)),
            (Wire::Items { data_type, write: None, .. }, Shape::Array(_)) => format!("Typed({parameter}, {})", literal(&format!("{data_type}[]"))),
            (Wire::Items { data_type, write: Some(write), .. }, Shape::Scalar(_)) => format!("Typed({write}({parameter}), {})", literal(data_type)),
            (Wire::Items { data_type, write: Some(write), .. }, Shape::Array(_)) => format!("Typed(Each({parameter}, static value => {write}(value)), {})", literal(&format!("{data_type}[]"))),
        }
    }

    fn column(&self, shape: &Shape<'_>, index: usize, is_nullable: bool) -> String {
        let read = |annotation: &str| if is_nullable { format!("Read<{annotation}>(reader, {index})") } else { format!("reader.GetFieldValue<{annotation}>({index})") };
        let converted = |convert: &str, annotation: &str| {
            if is_nullable { format!("{} is {{ }} value{index} ? {convert}(value{index}) : null", read(annotation)) } else { format!("{convert}({})", read(annotation)) }
        };
        match (&self.wire, shape) {
            (Wire::Text | Wire::Items { read: None, .. }, _) => read(&self.annotated(&self.annotation, shape, is_nullable)),
            (Wire::Numeric, Shape::Scalar(_)) => converted("Numeric.Read", &format!("string{}", nullable(is_nullable))),
            (Wire::Numeric, Shape::Array(_)) => converted("Numeric.ReadItems", &format!("string{}", nullable(is_nullable))),
            (Wire::Items { read: Some(convert), .. }, Shape::Scalar(_)) => converted(convert, &format!("string{}", nullable(is_nullable))),
            (Wire::Items { read: Some(convert), .. }, Shape::Array(element)) => {
                let label = if element.is_required() { format!("{convert}(label)") } else { format!("label is null ? ({}?)null : {convert}(label)", self.annotation) };
                format!("Each({}, static label => {label})", read(&self.annotated("string", shape, is_nullable)))
            }
        }
    }
}

impl From<BuiltIn> for Mapping {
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

struct Enumerations<'query>(BTreeMap<(&'query str, &'query str), String>);

impl Enumerations<'_> {
    fn mapping(&self, scalar: &Type) -> Mapping {
        match scalar {
            Type::BuiltIn(built_in) => (*built_in).into(),
            Type::Enumeration { name: TypeName { schema, name }, .. } => self.0.get(&(schema.as_str(), name.as_str())).map_or_else(Mapping::text, |member| {
                let [write, read] = ["Write", "Read"].map(|direction| Some(format!("{member}Labels.{direction}")));
                Mapping { annotation: member.clone(), wire: Wire::Items { data_type: format!("{schema}.{name}"), write, read } }
            }),
            Type::Range { name, bound: deref!(Type::BuiltIn(bound @ (BuiltIn::Int4 | BuiltIn::Int8 | BuiltIn::Date))) } if name.schema == "pg_catalog" =>
                Mapping::new(&format!("NpgsqlTypes.NpgsqlRange<{}>", Mapping::from(*bound).annotation), name.name.clone(), None),
            Type::Other(TypeName { schema, name }) if name == "citext" => Mapping::new("string", format!("{schema}.{name}"), None),
            Type::Array(_) | Type::Domain { .. } | Type::Composite { .. } | Type::Range { .. } | Type::Other(_) => Mapping::text(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(variables: &Variables<'_>, queries: &[Query<'_>]) -> String {
    let databases = Query::databases(queries);
    let names = unique_names(RUNTIME, databases.keys().map(|resource| pascal(resource)));
    let databases = iter::zip(databases, names).map(|((resource, queries), name)| {
        format!(
            "    /// <summary>Named SQL queries of `{resource}`.</summary>
    public static class {name}
    {{
{}    }}
",
            database(&name, &queries)
        )
    });
    let databases = itertools::join(databases, "\n");
    let template = include_str!("Queries.cs").replacen("namespace Zirbana;", &format!("namespace {};", namespace(variables)), 1);
    let template = template.lines().filter(|line| !line.trim_start().starts_with("// ---")).join("\n");
    file(&variables.heading("Queries"), &quote!($(format!("{template}\n\npublic static partial class Queries\n{{\n{databases}}}"))))
}

fn database(class: &str, queries: &[&Query<'_>]) -> String {
    let members = queries.iter().map(|query| pascal(&query.description.name)).flat_map(|name| [format!("{name}Row"), format!("{name}Async")]).collect_vec();
    let enumerations = enumerations(queries);
    let reserved = RUNTIME.into_iter().chain(DOTNET_MEMBERS.iter().copied()).chain([class]).chain(members.iter().map(String::as_str));
    let names = unique_names(reserved, enumerations.iter().map(|(name, _)| pascal(&name.name)));
    let declarations = iter::zip(&enumerations, &names).map(|((_, labels), name)| enumeration(name, labels)).collect_vec();
    let types = &Enumerations(iter::zip(enumerations, names).map(|((TypeName { schema, name }, _), member)| ((schema.as_str(), name.as_str()), member)).collect());
    iter::chain(declarations, queries.iter().map(|query| method(query, types))).join("\n")
}

fn enumeration(name: &str, labels: &[String]) -> String {
    let members = iter::zip(unique_names([name], labels.iter().map(|label| pascal(label))), labels).collect_vec();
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

fn method(query: &Query<'_>, enumerations: &Enumerations<'_>) -> String {
    let (name, file) = (pascal(&query.description.name), &query.description.name);
    let (parameters, arguments): (Vec<_>, Vec<_>) = query
        .description
        .parameters
        .iter()
        .zip(1..)
        .map(|(data_type, number)| {
            let (shape, parameter) = (Shape::from(data_type), format!("p{number}"));
            let mapping = enumerations.mapping(shape.scalar());
            (format!("{} {parameter}, ", mapping.annotated(&mapping.annotation, &shape, !data_type.is_required())), mapping.argument(&shape, &parameter))
        })
        .unzip();
    let columns = query.description.columns.iter().map(|column| (Shape::from(&column.data_type), column)).map(|(shape, column)| (enumerations.mapping(shape.scalar()), shape, column)).collect_vec();
    let is_text = columns.iter().map(|(mapping, ..)| matches!(mapping.wire, Wire::Text | Wire::Numeric)).collect_vec();
    let text_columns = if is_text.contains(&true) { format!(", [{}]", is_text.iter().join(", ")) } else { String::new() };
    let statement = format!("new Statement({}, [{}]{text_columns})", literal(&query.statement), arguments.join(", "));
    let signature = format!("{name}Async(Database database, {}CancellationToken cancellationToken = default)", parameters.concat());
    if columns.is_empty() {
        return format!(
            "        /// <summary>Runs `{file}.sql` and returns the number of rows it changed.</summary>
        public static Task<int> {signature} =>
            {statement}.ExecuteAsync(database, cancellationToken);
"
        );
    }
    let row = &format!("{name}Row");
    let members = unique_names(DOTNET_MEMBERS.iter().copied().chain([row.as_str()]), columns.iter().map(|(.., column)| pascal(&column.name)));
    let fields = iter::zip(&columns, members).map(|((mapping, shape, column), member)| format!("{} {member}", mapping.annotated(&mapping.annotation, shape, column.is_nullable))).join(", ");
    let values = columns.iter().enumerate().map(|(index, (mapping, shape, column))| mapping.column(shape, index, column.is_nullable)).join(", ");
    format!(
        "        public sealed record {row}({fields});

        /// <summary>Runs `{file}.sql` when its rows are read, and holds one row at a time.</summary>
        public static IAsyncEnumerable<{row}> {signature} =>
            {statement}.ReadAsync(database, static reader => new {row}({values}), cancellationToken);
"
    )
}

fn literal(text: &str) -> String {
    let quoted = Value::from(text).to_string();
    ['\u{85}', '\u{2028}', '\u{2029}'].into_iter().fold(quoted, |quoted, separator| quoted.replace(separator, &format!("\\u{:04x}", u32::from(separator))))
}

fn fits_decimal(Digits { precision, scale }: Digits) -> bool {
    const DIGITS: i32 = 28;
    i32::from(scale) <= DIGITS && i32::from(precision) - i32::from(scale.min(0)) <= DIGITS
}

const fn nullable(is_nullable: bool) -> &'static str { if is_nullable { "?" } else { "" } }
