use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana_postgres::statements::{BuiltIn, Digits, Type, TypeName};

use super::{ATTRIBUTES, identifier};
use crate::messages::{pascal, unique_names};
use crate::queries::{Place, Query, QueryError, Shape, base, enumerations, type_name};
use crate::variables::Variables;

// --- [VALUES] --------------------------------------------------------------------------

const DRIVER: &str = "sqlx/postgres";

const NUMERIC: &[(&str, Native)] = &[("sqlx/bigdecimal", Native::Reference("sqlx::types::BigDecimal")), ("sqlx/rust_decimal", Native::Value("sqlx::types::Decimal"))];

const RUNTIME: &str = r#"macro_rules! text {
    ($name:ident, $type:expr, $array:expr) => {
        struct $name<'q>(&'q str);

        impl sqlx::Type<sqlx::Postgres> for $name<'_> {
            fn type_info() -> sqlx::postgres::PgTypeInfo { $type }
        }

        impl sqlx::postgres::PgHasArrayType for $name<'_> {
            fn array_type_info() -> sqlx::postgres::PgTypeInfo { $array }
        }

        impl sqlx::Encode<'_, sqlx::Postgres> for $name<'_> {
            fn encode_by_ref(&self, buffer: &mut sqlx::postgres::PgArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
                <&str as sqlx::Encode<'_, sqlx::Postgres>>::encode(self.0, buffer)
            }
        }
    };
}

macro_rules! enumeration {
    ($name:ident = $type:literal { $($variant:ident = $label:literal,)* }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant,)*
        }

        impl sqlx::Type<sqlx::Postgres> for $name {
            fn type_info() -> sqlx::postgres::PgTypeInfo { sqlx::postgres::PgTypeInfo::with_name($type) }

            fn compatible(described: &sqlx::postgres::PgTypeInfo) -> bool { matches!(described.kind(), sqlx::postgres::PgTypeKind::Enum(_)) }
        }

        impl sqlx::postgres::PgHasArrayType for $name {
            fn array_type_info() -> sqlx::postgres::PgTypeInfo { sqlx::postgres::PgTypeInfo::array_of($type) }

            fn array_compatible(described: &sqlx::postgres::PgTypeInfo) -> bool {
                matches!(described.kind(), sqlx::postgres::PgTypeKind::Array(item) if matches!(item.kind(), sqlx::postgres::PgTypeKind::Enum(_)))
            }
        }

        impl sqlx::Encode<'_, sqlx::Postgres> for $name {
            fn encode_by_ref(&self, buffer: &mut sqlx::postgres::PgArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
                let label = match *self {
                    $(Self::$variant => $label,)*
                };
                <&str as sqlx::Encode<'_, sqlx::Postgres>>::encode(label, buffer)
            }
        }

        impl sqlx::Decode<'_, sqlx::Postgres> for $name {
            fn decode(value: sqlx::postgres::PgValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
                match value.as_str()? {
                    $($label => Ok(Self::$variant),)*
                    label => Err(format!("`{label}` is no {}. Run `zirbana generate` again", stringify!($name)).into()),
                }
            }
        }
    };
}

text!(Varchar, sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(1043)), sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(1015)));
text!(Bpchar, sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(1042)), sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(1014)));
text!(Name, sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(19)), sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(1003)));
"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Native {
    Text(Option<&'static str>),
    Bytes,
    Value(&'static str),
    Reference(&'static str),
}

struct Mapping {
    owned: String,
    borrowed: String,
    send: Option<&'static str>,
}

impl From<Native> for Mapping {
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

struct Types<'query> {
    features: &'query BTreeSet<String>,
    enumerations: BTreeMap<(&'query str, &'query str), String>,
}

impl Types<'_> {
    fn mapping(&self, scalar: &Type) -> Result<Mapping, Vec<&'static str>> {
        match scalar {
            Type::BuiltIn(built_in) => self.enabled(candidates(*built_in)).map(Mapping::from),
            Type::Enumeration { name: TypeName { schema, name }, .. } => {
                let member = self.enumerations.get(&(schema.as_str(), name.as_str())).cloned().ok_or_else(Vec::new)?;
                Ok(Mapping { owned: member.clone(), borrowed: member, send: None })
            }
            Type::Range { name, bound } if name.schema == "pg_catalog" => {
                let Type::BuiltIn(bound) = base(bound) else { return Err(Vec::new()) };
                let bound = self.enabled(candidates(*bound).iter().filter(|(feature, _)| feature.starts_with("sqlx/")))?;
                let owned = format!("sqlx::postgres::types::PgRange<{}>", Mapping::from(bound).owned);
                let borrowed = format!("&'q {owned}");
                Ok(Mapping { owned, borrowed, send: None })
            }
            Type::Other(TypeName { name, .. }) => extension(name).map(Mapping::from).ok_or_else(Vec::new),
            Type::Array(_) | Type::Domain { .. } | Type::Composite { .. } | Type::Range { .. } => Err(Vec::new()),
        }
    }

    fn enabled(&self, candidates: impl IntoIterator<Item = &'static (&'static str, Native)>) -> Result<Native, Vec<&'static str>> {
        let candidates = candidates.into_iter().collect_vec();
        let native = candidates.iter().find(|(feature, _)| self.features.contains(*feature)).map(|(_, native)| *native);
        native.ok_or_else(|| candidates.iter().map(|(feature, _)| *feature).collect())
    }

    fn parameter(&self, data_type: &Type, name: &str) -> Result<(String, String), Vec<&'static str>> {
        let shape = Shape::from(data_type);
        let Mapping { owned, borrowed, send } = self.mapping(shape.scalar()).or_else(|features| match shape.scalar() {
            Type::BuiltIn(BuiltIn::Numeric(_)) => self.enabled(NUMERIC).map(Mapping::from),
            Type::BuiltIn(_) | Type::Array(_) | Type::Domain { .. } | Type::Enumeration { .. } | Type::Composite { .. } | Type::Range { .. } | Type::Other(_) => Err(features),
        })?;
        let is_nullable = !data_type.is_required();
        let converted = |convert: String| if is_nullable { format!("{name}.map({convert})") } else { format!("({convert})({name})") };
        let (annotation, value) = match (shape, send) {
            (Shape::Scalar(_), None) => (borrowed, name.to_owned()),
            (Shape::Scalar(_), Some(send)) => (borrowed, converted(send.to_owned())),
            (Shape::Array(element), None) => (format!("&'q [{}]", optional(&owned, !element.is_required())), name.to_owned()),
            (Shape::Array(element), Some(send)) => {
                let item = if element.is_required() { format!("{send}(item)") } else { format!("item.as_deref().map({send})") };
                let items = format!("|items: &'q [{}]| items.iter().map(|item| {item}).collect::<Vec<_>>()", optional(&owned, !element.is_required()));
                (format!("&'q [{}]", optional(&owned, !element.is_required())), converted(items))
            }
        };
        Ok((format!("{name}: {}", optional(&annotation, is_nullable)), format!(".bind({value})")))
    }

    fn column(&self, data_type: &Type, is_nullable: bool) -> Result<(String, &'static str), Vec<&'static str>> {
        let shape = Shape::from(data_type);
        let Mapping { owned, .. } = self.mapping(shape.scalar())?;
        let (annotation, declared) = match shape {
            Shape::Scalar(scalar) => (owned, scalar),
            Shape::Array(element) => (format!("Vec<{}>", optional(&owned, !element.is_required())), element),
        };
        let read = match declared {
            Type::BuiltIn(_) | Type::Enumeration { .. } | Type::Range { .. } => "try_get",
            Type::Array(_) | Type::Domain { .. } | Type::Composite { .. } | Type::Other(_) => "try_get_unchecked",
        };
        Ok((optional(&annotation, is_nullable), read))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(variables: &Variables<'_>, queries: &[Query<'_>], features: &BTreeSet<String>) -> (String, Vec<QueryError>) {
    if !features.contains(DRIVER) {
        return (String::new(), vec![QueryError::MissingDriver]);
    }
    let (modules, refusals): (Vec<_>, Vec<_>) = Query::databases(queries).into_iter().map(|(resource, queries)| database(resource, &queries, features)).unzip();
    (format!("// {}\n{ATTRIBUTES}\n\n{RUNTIME}\n{}", variables.heading("Queries"), modules.join("\n")), refusals.concat())
}

fn database(resource: &str, queries: &[&Query<'_>], features: &BTreeSet<String>) -> (String, Vec<QueryError>) {
    let rows = queries.iter().map(|query| format!("{}Row", pascal(&query.description.name))).collect_vec();
    let enumerations = enumerations(queries);
    let names = unique_names(rows.iter().map(String::as_str).chain(["Citext", "Option", "Result", "Self", "String", "Vec"]), enumerations.iter().map(|(name, _)| pascal(&name.name)));
    let declarations = iter::zip(&enumerations, &names).map(|((TypeName { schema, name }, labels), member)| {
        let variants = iter::zip(unique_names(["Self"], labels.iter().map(|label| pascal(label))), *labels).map(|(variant, label)| format!("{variant} = {label:?}, "));
        format!("    enumeration!({member} = {:?} {{ {}}});\n", quoted_name(schema, name), variants.format(""))
    });
    let citext = queries
        .iter()
        .flat_map(|query| query.types())
        .find_map(|data_type| if let Type::Other(name) = Shape::from(data_type).scalar() { Some(name).filter(|name| name.name == "citext") } else { None });
    let citext = citext.map(|TypeName { schema, name }| {
        let name = quoted_name(schema, name);
        format!("    text!(Citext, sqlx::postgres::PgTypeInfo::with_name({name:?}), sqlx::postgres::PgTypeInfo::array_of({name:?}));\n")
    });
    let declarations = citext.into_iter().chain(declarations).collect_vec();
    let types = Types { features, enumerations: iter::zip(enumerations, names).map(|((TypeName { schema, name }, _), member)| ((schema.as_str(), name.as_str()), member)).collect() };
    let (functions, refusals): (Vec<_>, Vec<_>) = iter::zip(queries, &rows).map(|(query, row)| function(query, row, &types)).partition_result();
    (format!("/// Named SQL queries of `{resource}`.\npub mod {} {{\n{}}}\n", identifier(resource), declarations.into_iter().chain(functions).join("\n")), refusals.concat())
}

fn function(query: &Query<'_>, row: &str, types: &Types<'_>) -> Result<String, Vec<QueryError>> {
    let refused = |place: Place, data_type: &Type, features: Vec<&'static str>| QueryError::UnsupportedType { file: query.file(), place, data_type: type_name(data_type), features };
    let parameters = query
        .description
        .parameters
        .iter()
        .zip(1..)
        .map(|(data_type, number)| types.parameter(data_type, &format!("p{number}")).map_err(|features| refused(Place::Parameter(number), data_type, features)));
    let columns =
        query.description.columns.iter().map(|column| types.column(&column.data_type, column.is_nullable).map_err(|features| refused(Place::Column(column.name.clone()), &column.data_type, features)));
    let (parameters, refused_parameters): (Vec<_>, Vec<_>) = parameters.partition_result();
    let (columns, refused_columns): (Vec<_>, Vec<_>) = columns.partition_result();
    let refusals = iter::chain(refused_parameters, refused_columns).collect_vec();
    if !refusals.is_empty() {
        return Err(refusals);
    }
    let (signature, bindings): (Vec<_>, Vec<_>) = parameters.into_iter().unzip();
    let (name, file, statement) = (identifier(&query.description.name), &query.description.name, &query.statement);
    let members = unique_names([], query.description.columns.iter().map(|column| identifier(&column.name)));
    let fields = iter::zip(&members, &columns).map(|(member, (annotation, _))| format!("        pub {member}: {annotation},\n")).join("");
    let reads = iter::zip(&members, &columns).enumerate().map(|(index, (member, (_, read)))| format!("{member}: sqlx::Row::{read}(row, {index}_usize)?")).join(", ");
    let (declaration, output, call) = if columns.is_empty() {
        (String::new(), "Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>".to_owned(), "query::<sqlx::Postgres>".to_owned())
    } else {
        let declaration = format!(
            "    /// Row of `{file}.sql`.
    #[derive(Debug, Clone, PartialEq)]
    pub struct {row} {{
{fields}    }}

    impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for {row} {{
        fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {{ Ok(Self {{ {reads} }}) }}
    }}

"
        );
        (declaration, format!("QueryAs<'q, sqlx::Postgres, {row}, sqlx::postgres::PgArguments>"), format!("query_as::<sqlx::Postgres, {row}>"))
    };
    Ok(format!(
        "{declaration}    /// SQL of `{file}.sql`, for any executor of `sqlx`.
    pub fn {name}<'q>({}) -> sqlx::query::{output} {{ sqlx::{call}({statement:?}){} }}
",
        signature.join(", "),
        bindings.concat()
    ))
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

fn quoted_name(schema: &str, name: &str) -> String { [schema, name].map(|part| format!("\"{}\"", part.replace('"', "\"\""))).join(".") }

fn optional(annotation: &str, is_nullable: bool) -> String { if is_nullable { format!("Option<{annotation}>") } else { annotation.to_owned() } }
