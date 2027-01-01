use core::iter;
use std::collections::{BTreeMap, HashSet};

use genco::{lang::python, quote, tokens::quoted};
use itertools::Itertools;
use serde_json::json;
use zirbana_bindings::python::{blocks, documentation, identifier};
use zirbana_postgres::statements::BuiltIn;

use super::{class, document, module};
use crate::access::Access;
use crate::queries::{Database, Driver, Function, Items, Place, Query, Scalar, Value, resolve};
use crate::reader::Files;

// --- [TYPES] ---------------------------------------------------------------------------

struct Psycopg {
    members: HashSet<String>,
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

impl Driver for Psycopg {
    type Codec = Adapter;

    fn codec(&self, _: &Place, scalar: &Scalar<'_>) -> Result<Adapter, Vec<&'static str>> { Ok(if let Scalar::BuiltIn(built_in) = scalar { *built_in } else { BuiltIn::Text }.into()) }
}

struct Adapter {
    accepted: &'static [&'static str],
    returned: &'static [&'static str],
    kind: Option<&'static str>,
    loader: &'static str,
}

impl From<BuiltIn> for Adapter {
    fn from(built_in: BuiltIn) -> Self {
        use BuiltIn::{
            Bit, Bool, Box, Bpchar, Bytea, Char, Cidr, Circle, Date, Float4, Float8, Inet, Int2, Int4, Int8, Interval, Json, Jsonb, Jsonpath, Line, Lseg, Macaddr, Macaddr8, Money, Name, Numeric, Oid,
            Path, Point, Polygon, Text, Time, Timestamp, Timestamptz, Timetz, Tsquery, Tsvector, Uuid, Varbit, Varchar, Xml,
        };
        let typed = |accepted, returned, kind| Self { accepted, returned, kind, loader: built_in.into() };
        let native = |classes| typed(classes, classes, None);
        match built_in {
            Bool => native(&["bool"]),
            Int2 => typed(&["int"], &["int"], Some("psycopg.types.numeric.Int2")),
            Int4 => typed(&["int"], &["int"], Some("psycopg.types.numeric.Int4")),
            Int8 => typed(&["int"], &["int"], Some("psycopg.types.numeric.Int8")),
            Oid => typed(&["int"], &["int"], Some("psycopg.types.numeric.Oid")),
            Float4 => typed(&["float"], &["float"], Some("psycopg.types.numeric.Float4")),
            Float8 => typed(&["float"], &["float"], Some("psycopg.types.numeric.Float8")),
            Numeric(_) => typed(&["decimal.Decimal", "int"], &["decimal.Decimal"], Some("decimal.Decimal")),
            Bytea => native(&["bytes"]),
            Date => native(&["datetime.date"]),
            Timestamp => typed(&["datetime.datetime"], &["datetime.datetime"], Some("._queries.unzoned")),
            Timestamptz => native(&["datetime.datetime"]),
            Time | Timetz => native(&["datetime.time"]),
            Interval => native(&["datetime.timedelta"]),
            Uuid => native(&["uuid.UUID"]),
            Inet => native(&["ipaddress.IPv4Address", "ipaddress.IPv6Address", "ipaddress.IPv4Interface", "ipaddress.IPv6Interface"]),
            Cidr => native(&["ipaddress.IPv4Network", "ipaddress.IPv6Network"]),
            Json => typed(&["._queries.Document"], &["typing.Any"], Some("psycopg.types.json.Json")),
            Jsonb => typed(&["._queries.Document"], &["typing.Any"], Some("psycopg.types.json.Jsonb")),
            Text | Varchar | Bpchar | Char | Name | Money | Bit | Varbit | Macaddr | Macaddr8 | Jsonpath | Xml | Tsvector | Tsquery | Point | Line | Lseg | Box | Path | Polygon | Circle =>
                Self { accepted: &["str"], returned: &["str"], kind: None, loader: "text" },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>, queries: &BTreeMap<&str, Vec<&Query<'_>>>) -> Files {
    let members = queries.iter().flat_map(|(resource, queries)| iter::once(*resource).chain(queries.iter().map(|query| query.description.name.as_str()))).map(identifier).collect();
    let driver = &Psycopg { members };
    let databases = resolve(driver, queries)?.into_iter().map(|Database { resource, functions, .. }| -> python::Tokens {
        quote! {
            class $(identifier(resource)):
                $(documentation(&format!("Named SQL queries of `{resource}`.")))
                $['\n']
                $(for function in &functions join ($['\n']) => $(definition(driver, function)))
        }
    });
    let runtime = document(&access.heading("Queries"), include_str!("queries.py"));
    Ok(vec![access.beside("_queries.py", runtime), access.beside("queries.py", module(access, "Queries", &blocks(databases)))])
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
