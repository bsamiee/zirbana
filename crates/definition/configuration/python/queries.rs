use core::iter;
use std::collections::HashSet;

use genco::{lang::python, quote, tokens::quoted};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::json;
use zirbana::names::python_identifier;
use zirbana_bindings::pascal;
use zirbana_bindings::python::blocks;
use zirbana_postgres::statements::BuiltIn;

use super::{class, docstring, module};
use crate::access::Access;
use crate::queries::{Column, Database, Driver, Function, Items, Parameter, QueryError, Scalar, Value, resolve};

// --- [TYPES] ---------------------------------------------------------------------------

struct Psycopg {
    members: HashSet<String>,
}

impl Driver for Psycopg {
    type Text = python::Tokens;
    type Reading = Option<&'static str>;

    fn name(&self, file: &str) -> String { pascal(file) }

    fn parameter(&self, number: usize, value: Value<'_>) -> Result<Parameter<python::Tokens>, Vec<&'static str>> {
        let Adapter { accepted, returned, kind, .. } = Adapter::from(&value.scalar);
        let name = &format!("p{number}");
        let sent = if value.items.is_some() && returned.iter().all(|path| accepted.contains(path)) { returned } else { accepted };
        let item = self.scalar(&value.scalar, sent);
        let widest = value.annotation(item.clone(), optional, |item| self.array(&item));
        let annotation = if let Some(Items { is_nullable: true, .. }) = value.items { quote!($(self.array(&item)) | $widest) } else { widest };
        let send = match (value.items, &value.scalar) {
            (None, _) => "._queries.exact",
            (Some(_), Scalar::BuiltIn(BuiltIn::Json | BuiltIn::Jsonb)) => "._queries.documents",
            (Some(_), _) => "._queries.each",
        };
        let argument = kind.map_or_else(|| quote!($name), |kind| quote!($(self.class(send))($(self.class(kind)), $name)));
        Ok(Parameter { annotation: quote!($name: $annotation), argument })
    }

    fn column(&self, _: usize, value: Value<'_>) -> Result<Column<python::Tokens, Option<&'static str>>, Vec<&'static str>> {
        let Adapter { returned, loader, .. } = Adapter::from(&value.scalar);
        let is_unknown = |items: &Items| items.is_domain || !matches!(value.scalar, Scalar::BuiltIn(_) | Scalar::Range { .. });
        let reading = value.items.filter(is_unknown).map(|_| loader);
        Ok(Column { annotation: value.annotation(self.scalar(&value.scalar, returned), optional, |item| self.array(&item)), reading })
    }
}

impl Psycopg {
    fn class(&self, path: &str) -> python::Tokens { class(path, &self.members) }

    fn array(&self, item: &python::Tokens) -> python::Tokens { quote!($(self.class("._queries.Array"))[$item]) }

    fn union(&self, classes: &[&str]) -> python::Tokens { quote!($(for path in classes join ($[' ']|$[' ']) => $(self.class(path)))) }

    fn scalar(&self, scalar: &Scalar<'_>, classes: &[&str]) -> python::Tokens {
        match scalar {
            Scalar::Enumeration(enumeration) => quote!($(python::import("typing", "Literal"))[$(enumeration.labels.iter().map(|label| json!(label)).join(", "))]),
            Scalar::Range { subtype, .. } => quote!($(python::import("psycopg.types.range", "Range"))[$(self.union(Adapter::from(*subtype).returned))]),
            Scalar::Extension(name) if name.schema == "pg_catalog" && name.name == "record" => quote!($(self.class("tuple"))[$(self.class("str")) | None, ...]),
            Scalar::BuiltIn(_) | Scalar::Extension(_) | Scalar::Unmapped => self.union(classes),
        }
    }
}

struct Adapter {
    accepted: &'static [&'static str],
    returned: &'static [&'static str],
    kind: Option<&'static str>,
    loader: &'static str,
}

impl From<&Scalar<'_>> for Adapter {
    fn from(scalar: &Scalar<'_>) -> Self {
        match scalar {
            Scalar::BuiltIn(built_in) => (*built_in).into(),
            Scalar::Enumeration(_) | Scalar::Range { .. } | Scalar::Extension(_) | Scalar::Unmapped => BuiltIn::Text.into(),
        }
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>) -> Result<String, NEVec<QueryError>> {
    let members = access.queries.iter().flat_map(|query| [query.resource, query.description.name.as_str()]).map(python_identifier).collect();
    let driver = &Psycopg { members };
    let databases = resolve(driver, access.queries)?.into_iter().map(|Database { resource, functions, .. }| -> python::Tokens {
        quote! {
            class $(python_identifier(resource)):
                $(docstring(&format!("Named SQL queries of `{resource}`.")))
                $['\n']
                $(for function in &functions join ($['\n']) => $(definition(driver, function)))
        }
    });
    Ok(module(access, "Queries", &blocks(databases)))
}

fn optional(annotation: python::Tokens) -> python::Tokens { quote!($annotation | None) }

fn definition(driver: &Psycopg, Function { query, name, parameters, columns }: &Function<'_, Psycopg>) -> python::Tokens {
    let row = &format!("{name}Row");
    let columns = &iter::zip(&query.description.columns, columns).map(|(column, value)| (json!(column.name).to_string(), value)).collect_vec();
    let loaders = columns.iter().filter_map(|(column, value)| Some(format!("{column}: {:?}", value.reading?))).join(", ");
    let loaders = if loaders.is_empty() { loaders } else { format!(", {{{loaders}}}") };
    let row_class: python::Tokens = if columns.is_empty() { driver.class("dict") } else { quote!($row) };
    let signature: python::Tokens = quote!($(for parameter in parameters join (, ) => $(&parameter.annotation))$(if !parameters.is_empty() { , / }));
    let statement = query.description.sql.replace('\\', r"\\").replace('\r', r"\r").replace(r#"""""#, r#"""\""#);
    quote! {
        $(if !columns.is_empty() =>
            $row = $(python::import("typing", "TypedDict"))(
                $(quoted(row)),
                {
                    $(for (column, value) in columns => $column: $(&value.annotation),$['\r'])
                },
            )
            $['\n']
        )
        @$(driver.class("._queries.query"))($row_class$loaders)
        def $(python_identifier(&query.description.name))($signature) -> $(driver.class("._queries.Statement")):
            return $(format!("\"\"\"\\\n{statement}\\\n\"\"\"")), [$(for parameter in parameters join (, ) => $(&parameter.argument))]
    }
}
