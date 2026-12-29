use std::collections::HashSet;

use genco::{lang::python, quote, tokens::quoted};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::python_identifier;
use zirbana_postgres::statements::{BuiltIn, Type, TypeName};

use super::{class, docstring, module};
use crate::queries::{Query, Shape, base};
use crate::variables::Variables;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RUNTIME: &str = "_queries";

// --- [TYPES] ---------------------------------------------------------------------------

struct Adapter {
    accepted: &'static [&'static str],
    returned: &'static [&'static str],
    kind: Option<&'static str>,
    loader: &'static str,
}

impl From<BuiltIn> for Adapter {
    fn from(built_in: BuiltIn) -> Self {
        let typed = |accepted, returned, kind| Self { accepted, returned, kind, loader: built_in.into() };
        let native = |classes| typed(classes, classes, None);
        match built_in {
            BuiltIn::Bool => native(&["bool"]),
            BuiltIn::Int2 => typed(&["int"], &["int"], Some("psycopg.types.numeric.Int2")),
            BuiltIn::Int4 => typed(&["int"], &["int"], Some("psycopg.types.numeric.Int4")),
            BuiltIn::Int8 => typed(&["int"], &["int"], Some("psycopg.types.numeric.Int8")),
            BuiltIn::Oid => typed(&["int"], &["int"], Some("psycopg.types.numeric.Oid")),
            BuiltIn::Float4 => typed(&["float"], &["float"], Some("psycopg.types.numeric.Float4")),
            BuiltIn::Float8 => typed(&["float"], &["float"], Some("psycopg.types.numeric.Float8")),
            BuiltIn::Numeric(_) => typed(&["decimal.Decimal", "int"], &["decimal.Decimal"], Some("decimal.Decimal")),
            BuiltIn::Bytea => native(&["bytes"]),
            BuiltIn::Date => native(&["datetime.date"]),
            BuiltIn::Timestamp => typed(&["datetime.datetime"], &["datetime.datetime"], Some("._queries.unzoned")),
            BuiltIn::Timestamptz => native(&["datetime.datetime"]),
            BuiltIn::Time | BuiltIn::Timetz => native(&["datetime.time"]),
            BuiltIn::Interval => native(&["datetime.timedelta"]),
            BuiltIn::Uuid => native(&["uuid.UUID"]),
            BuiltIn::Inet => native(&["ipaddress.IPv4Address", "ipaddress.IPv6Address", "ipaddress.IPv4Interface", "ipaddress.IPv6Interface"]),
            BuiltIn::Cidr => native(&["ipaddress.IPv4Network", "ipaddress.IPv6Network"]),
            BuiltIn::Json => typed(&["._queries.Document"], &["typing.Any"], Some("psycopg.types.json.Json")),
            BuiltIn::Jsonb => typed(&["._queries.Document"], &["typing.Any"], Some("psycopg.types.json.Jsonb")),
            BuiltIn::Text
            | BuiltIn::Varchar
            | BuiltIn::Bpchar
            | BuiltIn::Char
            | BuiltIn::Name
            | BuiltIn::Money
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
            | BuiltIn::Box
            | BuiltIn::Path
            | BuiltIn::Polygon
            | BuiltIn::Circle => Self { accepted: &["str"], returned: &["str"], kind: None, loader: "text" },
        }
    }
}

impl From<&Type> for Adapter {
    fn from(scalar: &Type) -> Self {
        match scalar {
            Type::BuiltIn(built_in) => (*built_in).into(),
            Type::Array(_) | Type::Domain { .. } | Type::Enumeration { .. } | Type::Composite { .. } | Type::Range { .. } | Type::Other(_) => BuiltIn::Text.into(),
        }
    }
}

struct Names(HashSet<String>);

impl Names {
    fn union(&self, classes: &[&str]) -> python::Tokens { quote!($(for path in classes join ($[' ']|$[' ']) => $(class(path, &self.0)))) }

    fn annotation(&self, scalar: &Type, classes: &[&str]) -> python::Tokens {
        match scalar {
            Type::Enumeration { labels, .. } if !labels.is_empty() => quote!($(python::import("typing", "Literal"))[$(labels.iter().map(|label| Value::from(label.as_str())).join(", "))]),
            Type::Range { name, bound } if is_catalog(name) => quote!($(python::import("psycopg.types.range", "Range"))[$(self.union(Adapter::from(base(bound)).returned))]),
            Type::Other(name) if is_catalog(name) && name.name == "record" => quote!($(class("tuple", &self.0))[$(class("str", &self.0)) | None, ...]),
            Type::Enumeration { .. } | Type::Range { .. } | Type::BuiltIn(_) | Type::Array(_) | Type::Domain { .. } | Type::Composite { .. } | Type::Other(_) => self.union(classes),
        }
    }

    fn accepted(&self, data_type: &Type) -> python::Tokens {
        let shape = Shape::from(data_type);
        let Adapter { accepted, returned, .. } = shape.scalar().into();
        let annotation: python::Tokens = match shape {
            Shape::Scalar(scalar) => self.annotation(scalar, accepted),
            Shape::Array(element) => {
                let item = &self.annotation(base(element), if returned.iter().all(|path| accepted.contains(path)) { returned } else { accepted });
                let array = &class("._queries.Array", &self.0);
                quote!($array[$item]$(if !element.is_required() { $[' ']| $array[$item | None] }))
            }
        };
        quote!($annotation$(if !data_type.is_required() { $[' ']| None }))
    }

    fn returned(&self, data_type: &Type, is_nullable: bool) -> python::Tokens {
        let shape = Shape::from(data_type);
        let item = self.annotation(shape.scalar(), Adapter::from(shape.scalar()).returned);
        let annotation: python::Tokens = match shape {
            Shape::Scalar(_) => item,
            Shape::Array(element) => quote!($(class("._queries.Array", &self.0))[$item$(if !element.is_required() { $[' ']| None })]),
        };
        quote!($annotation$(if is_nullable { $[' ']| None }))
    }

    fn argument(&self, data_type: &Type, parameter: &str) -> python::Tokens {
        let shape = Shape::from(data_type);
        let Adapter { kind, .. } = shape.scalar().into();
        let send = match (&shape, shape.scalar()) {
            (Shape::Scalar(_), _) => "._queries.exact",
            (Shape::Array(_), Type::BuiltIn(BuiltIn::Json | BuiltIn::Jsonb)) => "._queries.documents",
            (Shape::Array(_), _) => "._queries.each",
        };
        kind.map_or_else(|| quote!($parameter), |kind| quote!($(class(send, &self.0))($(class(kind, &self.0)), $parameter)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn runtime(variables: &Variables<'_>) -> String {
    let template = include_str!("queries.py").lines().filter(|line| !line.starts_with("# ---"));
    module(variables, "Queries", &quote!($(template.collect_vec().join("\n"))))
}

pub(crate) fn render(variables: &Variables<'_>, queries: &[Query<'_>]) -> String {
    let databases = Query::databases(queries);
    let names = &Names(databases.iter().flat_map(|(resource, queries)| queries.iter().map(|query| query.description.name.as_str()).chain([*resource])).map(python_identifier).collect());
    let databases = databases.into_iter().map(|(resource, queries)| -> python::Tokens {
        quote! {
            class $(python_identifier(resource)):
                $(docstring(&format!("Named SQL queries of `{resource}`.")))
                $['\n']
                $(for query in queries join ($['\n']) => $(function(query, names)))
        }
    });
    module(variables, "Queries", &quote!($("\n")$(for database in databases join ($("\n\n")) => $database$['\r'])))
}

fn function(query: &Query<'_>, names: &Names) -> python::Tokens {
    let (parameters, columns) = (&query.description.parameters, &query.description.columns);
    let row = &format!("{}Row", AsUpperCamelCase(&query.description.name));
    let numbered = &parameters.iter().zip(1..).map(|(data_type, number)| (format!("p{number}"), data_type)).collect_vec();
    let arrays = columns.iter().filter_map(|column| Some(format!("{}: {:?}", Value::from(column.name.as_str()), unregistered(&column.data_type)?))).join(", ");
    let arrays = if arrays.is_empty() { arrays } else { format!(", {{{arrays}}}") };
    let signature: python::Tokens = quote!($(for (parameter, data_type) in numbered join (, ) => $parameter: $(names.accepted(data_type)))$(if !numbered.is_empty() { , / }));
    let row_class: python::Tokens = if columns.is_empty() { class("dict", &names.0) } else { quote!($row) };
    let statement = query.statement.replace('\\', r"\\").replace('\r', r"\r").replace(r#"""""#, r#"""\""#);
    quote! {
        $(if !columns.is_empty() =>
            $row = $(python::import("typing", "TypedDict"))(
                $(quoted(row)),
                {
                    $(for column in columns => $(Value::from(column.name.as_str()).to_string()): $(names.returned(&column.data_type, column.is_nullable)),$['\r'])
                },
            )
            $['\n']
        )
        @$(class("._queries.query", &names.0))($row_class$arrays)
        def $(python_identifier(&query.description.name))($signature) -> $(class("._queries.Statement", &names.0)):
            return $(format!("\"\"\"\\\n{statement}\\\n\"\"\"")), [$(for (parameter, data_type) in numbered join (, ) => $(names.argument(data_type, parameter)))]
    }
}

fn unregistered(data_type: &Type) -> Option<&'static str> {
    match Shape::from(data_type) {
        Shape::Scalar(_) | Shape::Array(Type::BuiltIn(_)) => None,
        Shape::Array(Type::Range { name, .. }) if is_catalog(name) => None,
        Shape::Array(element) => Some(Adapter::from(base(element)).loader),
    }
}

fn is_catalog(name: &TypeName) -> bool { name.schema == "pg_catalog" }
