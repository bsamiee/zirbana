use core::iter;
use std::collections::HashSet;

use genco::{lang::python, quote, tokens::quoted};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::json;
use zirbana_bindings::pascal;
use zirbana_bindings::python::{blocks, documentation, identifier};
use zirbana_postgres::statements::BuiltIn;

use super::{class, document, module};
use crate::access::Access;
use crate::errors::RenderError;
use crate::queries::{Database, Driver, Function, Items, Place, Query, Scalar, Value, resolve};

// --- [TYPES] ---------------------------------------------------------------------------

struct Psycopg {
    members: HashSet<String>,
}

impl Driver for Psycopg {
    type Codec = Adapter;

    fn name(&self, file: &str) -> String { pascal(file) }

    fn codec(&self, _: &Place, scalar: &Scalar<'_>) -> Result<Adapter, Vec<&'static str>> { Ok(scalar.into()) }
}

impl Psycopg {
    fn parameter(&self, name: &str, Value { scalar, form, codec: Adapter { accepted, returned, kind, .. } }: &Value<'_, Adapter>) -> (python::Tokens, python::Tokens) {
        let sent = if form.items.is_some() && returned.iter().all(|path| accepted.contains(path)) { returned } else { accepted };
        let item = self.scalar(scalar, sent);
        let widest = form.annotation(item.clone(), optional, |item| self.array(&item));
        let annotation = if let Some(Items { is_nullable: true, .. }) = form.items { quote!($(self.array(&item)) | $widest) } else { widest };
        let send = match (form.items, scalar) {
            (None, _) => "._queries.exact",
            (Some(_), Scalar::BuiltIn(BuiltIn::Json | BuiltIn::Jsonb)) => "._queries.documents",
            (Some(_), _) => "._queries.each",
        };
        let argument = kind.map_or_else(|| quote!($name), |kind| quote!($(self.class(send))($(self.class(kind)), $name)));
        (quote!($name: $annotation), argument)
    }

    fn column(&self, Value { scalar, form, codec: Adapter { returned, loader, .. } }: &Value<'_, Adapter>) -> (python::Tokens, Option<&'static str>) {
        let is_unknown = |items: &Items| items.is_domain || !matches!(scalar, Scalar::BuiltIn(_) | Scalar::Range { .. });
        (form.annotation(self.scalar(scalar, returned), optional, |item| self.array(&item)), form.items.filter(is_unknown).map(|_| *loader))
    }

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

pub(super) fn render(access: &Access<'_>, queries: &[Query<'_>]) -> Result<[(&'static str, String); 2], NEVec<RenderError>> {
    let members = queries.iter().flat_map(|query| [query.resource, query.description.name.as_str()]).map(identifier).collect();
    let driver = &Psycopg { members };
    let databases = resolve(driver, queries).ok()?.into_iter().map(|Database { resource, functions, .. }| -> python::Tokens {
        quote! {
            class $(identifier(resource)):
                $(documentation(&format!("Named SQL queries of `{resource}`.")))
                $['\n']
                $(for function in &functions join ($['\n']) => $(definition(driver, function)))
        }
    });
    Ok([("_queries.py", document(&access.heading("Queries"), include_str!("queries.py"))), ("queries.py", module(access, "Queries", &blocks(databases)))])
}

fn optional(annotation: python::Tokens) -> python::Tokens { quote!($annotation | None) }

fn definition(driver: &Psycopg, Function { query, name, parameters, columns }: &Function<'_, Psycopg>) -> python::Tokens {
    let row = &format!("{name}Row");
    let columns = iter::zip(&query.description.columns, columns).map(|(column, value)| (json!(column.name).to_string(), driver.column(value)));
    let columns = &columns.collect_vec();
    let loaders = columns.iter().filter_map(|(column, (_, loader))| Some(format!("{column}: {:?}", loader.as_ref()?))).join(", ");
    let loaders = if loaders.is_empty() { loaders } else { format!(", {{{loaders}}}") };
    let row_class: python::Tokens = if columns.is_empty() { driver.class("dict") } else { quote!($row) };
    let parameters = iter::zip(1.., parameters).map(|(number, value)| driver.parameter(&format!("p{number}"), value));
    let (signature, arguments): (Vec<_>, Vec<_>) = parameters.unzip();
    let statement = query.description.sql.replace('\\', r"\\").replace('\r', r"\r").replace(r#"""""#, r#"""\""#);
    quote! {
        $(if !columns.is_empty() =>
            $row = $(python::import("typing", "TypedDict"))(
                $(quoted(row)),
                {
                    $(for (column, (annotation, _)) in columns => $column: $annotation,$['\r'])
                },
            )
            $['\n']
        )
        @$(driver.class("._queries.query"))($row_class$loaders)
        def $(identifier(&query.description.name))($(for parameter in &signature join (, ) => $parameter)$(if !signature.is_empty() { , / })) -> $(driver.class("._queries.Statement")):
            return $(format!("\"\"\"\\\n{statement}\\\n\"\"\"")), [$(for argument in arguments join (, ) => $argument)]
    }
}
