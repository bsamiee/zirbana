use core::{iter, ops::RangeInclusive};
use std::collections::BTreeSet;

use heck::AsSnakeCase;
use itertools::Itertools;
use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use serde_json::Value;
use zirbana::resource::message::{Integer, JsonType, Scalar};

use crate::names::{pascal, unique_names};
use crate::types::{Body, Case, Declaration, Field, Mark, Others, Shape, Tag, Type, Types, Union, Word, constant_type};

// --- [VALUES] --------------------------------------------------------------------------

const DERIVE: &str = "#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]\n";

pub(crate) const JSON: &str = "serde_json::Value";

const UNRECOGNIZED: &str = "Unrecognized";

const UNTAGGED: &str = "#[serde(untagged)]\n";

// --- [TYPES] ---------------------------------------------------------------------------

struct Spelled {
    boxed: String,
    plain: String,
}

struct Module<'types> {
    types: &'types Types,
    messages: BTreeSet<&'types str>,
    contents: DiGraphMap<&'types str, ()>,
}

impl<'types> Module<'types> {
    fn new(types: &'types Types, messages: BTreeSet<&'types str>) -> Self {
        let contents = types.declarations.iter().flat_map(|(name, declaration)| {
            let parts = declaration.body.annotations().into_iter().flat_map(contents);
            parts.map(move |part| (name.as_str(), part))
        });
        Self { types, messages, contents: DiGraphMap::from_edges(contents) }
    }

    fn tag(&self, case: &str) -> Option<&'types Tag> { self.types.union_of(case)?.1.tag.as_ref() }

    fn fields(&self, record: &str, fields: &'types [Field]) -> Vec<&'types Field> {
        let key = if let Some(Tag::Internal(key)) = self.tag(record) { Some(key) } else { None };
        fields.iter().filter(|field| Some(&field.key) != key).collect()
    }

    fn annotations(&self) -> impl Iterator<Item = &'types Type> {
        let written = self.types.declarations.iter().flat_map(move |(name, declaration)| match &declaration.body {
            Body::Record { fields, others } => self.fields(name, fields).into_iter().map(|field| &field.annotation).chain(others.typed()).collect_vec(),
            Body::Union(Union { tag: Some(Tag::External), .. }) => Vec::new(),
            body @ (Body::Words { .. } | Body::Union(_) | Body::Alias(_)) => body.annotations(),
        });
        written.chain(&self.types.inline)
    }

    // --- [DECLARATIONS]

    fn declaration(&self, name: &str, Declaration { description, body, .. }: &'types Declaration) -> Option<String> {
        let declared = match body {
            Body::Record { .. } | Body::Words { .. } if matches!(self.tag(name), Some(Tag::External)) => return None,
            Body::Record { fields, others } => self.record(name, &self.fields(name, fields), others),
            Body::Words { words, is_open } => enumeration(name, words, *is_open),
            Body::Union(union) => self.union(name, union),
            Body::Alias(target) => {
                let contained = self.contained(name, target);
                let is_nominal = self.messages.contains(name) || self.types.is_recursive(name);
                if is_nominal { format!("{DERIVE}#[serde(transparent)]\npub struct {name}(pub {contained});\n") } else { format!("pub type {name} = {contained};\n") }
            }
        };
        Some(format!("{}{declared}", documentation("", description.as_deref())))
    }

    fn record(&self, name: &str, fields: &[&Field], others: &Others) -> String {
        let members = unique_names([], fields.iter().map(|field| identifier(&field.key)).chain(["others".to_owned()]));
        let refusal = if matches!(others, Others::Refused) { "#[serde(deny_unknown_fields)]\n" } else { "" };
        let default = if fields.iter().any(|field| field.is_required) { "" } else { "Default, " };
        let rest = others.typed().zip(members.last()).map(|(value, member)| format!("    #[serde(flatten)]\n    pub {member}: std::collections::BTreeMap<String, {}>,\n", annotation(value)));
        let fields = iter::zip(fields, &members).map(|(Field { key, description, is_required, is_deprecated, annotation, .. }, member)| {
            let rename = (member.trim_start_matches("r#") != key).then(|| format!("rename = {key:?}"));
            let absence = (!is_required).then(|| r#"default, skip_serializing_if = "Option::is_none""#.to_owned());
            let attributes = iter::chain(rename, absence).join(", ");
            let attributes = if attributes.is_empty() { attributes } else { format!("    #[serde({attributes})]\n") };
            let deprecation = if *is_deprecated { "    #[deprecated]\n" } else { "" };
            let annotation = match annotation {
                annotation if *is_required || matches!(annotation.0, Shape::Nullable(_)) => self.contained(name, annotation),
                annotation => format!("Option<{}>", self.contained(name, annotation)),
            };
            format!("{}{deprecation}{attributes}    pub {member}: {annotation},\n", documentation("    ", description.as_deref()))
        });
        format!("#[derive(Debug, Clone, {default}PartialEq, serde::Deserialize, serde::Serialize)]\n{refusal}pub struct {name} {{\n{}}}\n", fields.chain(rest).format(""))
    }

    // --- [UNIONS]

    fn union(&self, name: &str, union: &Union) -> String {
        let Union { cases, tag, is_open } = union;
        let names = unique_names(["Self", UNRECOGNIZED], cases.iter().map(|case| pascal(&case.label)));
        let variants = iter::zip(cases, &names).map(|(case, variant)| (case, format!("    {variant}({}),\n", self.contained(name, &case.annotation))));
        let other = is_open.then(|| format!("    {UNRECOGNIZED}({JSON}),\n"));
        match tag {
            Some(tag) => {
                let other = other.map(|variant| format!("    {UNTAGGED}{variant}"));
                match tag {
                    Tag::Internal(key) => {
                        let variants = variants.map(|(case, variant)| format!("    #[serde(rename = {:?})]\n{variant}", case.label));
                        format!("{DERIVE}#[serde(tag = {key:?})]\npub enum {name} {{\n{}}}\n", variants.chain(other).format(""))
                    }
                    Tag::External => format!("{DERIVE}pub enum {name} {{\n{}}}\n", self.external(name, cases).into_iter().chain(other).format("")),
                }
            }
            None if union.is_read_by_mark() => {
                let derive = "#[derive(Debug, Clone, PartialEq, serde::Serialize)]\n";
                let reading = reading(name, iter::zip(cases, &names), *is_open);
                format!("{derive}{UNTAGGED}pub enum {name} {{\n{}}}\n\n{reading}", variants.map(|(_, variant)| variant).chain(other).format(""))
            }
            None => format!("{DERIVE}{UNTAGGED}pub enum {name} {{\n{}}}\n", variants.map(|(_, variant)| variant).chain(other).format("")),
        }
    }

    fn external(&self, name: &str, cases: &[Case]) -> Vec<String> {
        let words = cases.iter().flat_map(|case| match &case.annotation.0 {
            Shape::Word { word, .. } => vec![(word, None, None)],
            Shape::Named(declared) => self.types.declarations.get(declared).map_or_default(|Declaration { description, body, .. }| match body {
                Body::Record { fields, .. } => fields.iter().map(|field| (&field.key, Some(&field.annotation), description.as_deref())).collect_vec(),
                Body::Words { words, .. } => words.iter().map(|word| (&word.text, None, word.description.as_deref())).collect_vec(),
                Body::Union(_) | Body::Alias(_) => Vec::new(),
            }),
            _ => Vec::new(),
        });
        let words = words.collect_vec();
        let names = unique_names(["Self", UNRECOGNIZED], words.iter().map(|(word, ..)| pascal(word)));
        let variants = iter::zip(words, names).map(|((word, content, description), variant)| {
            let content = content.map_or_default(|content| format!("({})", self.contained(name, content)));
            format!("{}    #[serde(rename = {word:?})]\n    {variant}{content},\n", documentation("    ", description))
        });
        variants.collect()
    }

    // --- [CONTENTS]

    fn contained(&self, owner: &str, annotation: &Type) -> String {
        let is_holder = |name: &str| name <= owner && has_path_connecting(&self.contents, name, owner, None);
        annotation.render(&|shape| spelled(shape, is_holder)).boxed
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn declarations<'types>(types: &'types Types, messages: impl IntoIterator<Item = &'types str>) -> String {
    let module = Module::new(types, messages.into_iter().collect());
    let declarations = types.declarations.iter().filter_map(|(name, declaration)| module.declaration(name, declaration));
    declarations.chain(constants(module.annotations())).join("\n")
}

// --- [DECLARATIONS]

fn constants<'types>(types: impl Iterator<Item = &'types Type>) -> impl Iterator<Item = String> {
    let words = types.flat_map(Type::parts).filter_map(|part| if let Shape::Word { name, word } = &part.0 { Some((name, word)) } else { None });
    words.unique().map(|(name, word)| enumeration(name, &[Word { text: word.clone(), description: None }], false))
}

fn enumeration(name: &str, words: &[Word], is_open: bool) -> String {
    let variants = unique_names(["Self", UNRECOGNIZED], words.iter().map(|word| pascal(&word.text)));
    let variants =
        iter::zip(words, variants).map(|(Word { text, description }, variant)| format!("{}    #[serde(rename = {text:?})]\n    {variant},\n", documentation("    ", description.as_deref())));
    let (copy, other) = if is_open { ("", Some(format!("    {UNTAGGED}    {UNRECOGNIZED}(String),\n"))) } else { ("Copy, ", None) };
    let derive = format!("#[derive(Debug, Clone, {copy}PartialEq, Eq, PartialOrd, Ord, Hash, serde::Deserialize, serde::Serialize)]\n");
    format!("{derive}pub enum {name} {{\n{}}}\n", variants.chain(other).format(""))
}

fn reading<'case>(name: &str, cases: impl Iterator<Item = (&'case Case, &'case String)>, is_open: bool) -> String {
    let cases = cases.filter_map(|(case, variant)| Some(format!("if {} {{\n            serde_json::from_value(value).map(Self::{variant})\n        }} else ", condition(case.mark.as_ref()?))));
    let other = if is_open { format!("Ok(Self::{UNRECOGNIZED}(value))") } else { format!("Err(serde::de::Error::custom(\"no case of `{name}` has this form\"))") };
    format!(
        "impl<'de> serde::Deserialize<'de> for {name} {{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {{
        let value = <{JSON} as serde::Deserialize>::deserialize(deserializer)?;
        let case: Result<Self, serde_json::Error> = {}{{
            {other}
        }};
        case.map_err(serde::de::Error::custom)
    }}
}}
",
        cases.format("")
    )
}

fn condition(mark: &Mark) -> String {
    match mark {
        Mark::Constant { key, values } => values.iter().map(|value| format!("value[{key:?}] == {}", literal(value))).join(" || "),
        Mark::Property(keys) => keys.iter().map(|key| format!("value.get({key:?}).is_some()")).join(" || "),
        Mark::Kind { key, types } => types.iter().map(|word| is_type(&format!("value[{key:?}]"), word)).join(" || "),
        Mark::Types(types) => types.iter().map(|word| is_type("value", word)).join(" || "),
    }
}

fn is_type(value: &str, word: JsonType) -> String {
    match word {
        JsonType::Integer => format!("{value}.is_i64() || {value}.is_u64()"),
        word => format!("{value}.is_{word}()"),
    }
}

fn literal(value: &Value) -> String {
    match value {
        Value::String(text) => format!("{text:?}"),
        Value::Number(number) => format!("{number}_{}", if number.is_i64() { "i64" } else { "u64" }),
        Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

pub fn documentation(indentation: &str, text: Option<&str>) -> String { text.map_or_default(|text| format!("{indentation}/// {}\n", text.split_whitespace().format(" "))) }

// --- [ANNOTATIONS]

pub fn annotation(annotation: &Type) -> String { annotation.render(&|shape| spelled(shape, |_| false)).plain }

fn spelled(shape: Shape<Spelled>, is_holder: impl Fn(&str) -> bool) -> Spelled {
    let alike = |plain: String| Spelled { boxed: plain.clone(), plain };
    match shape {
        Shape::Any => alike(JSON.to_owned()),
        Shape::Scalar(scalar) => alike(scalar_name(scalar).to_owned()),
        Shape::Formatted(_) => alike("String".to_owned()),
        Shape::Constants(values) => alike(scalar_name(constant_type(&values)).to_owned()),
        Shape::Named(name) if is_holder(&name) => Spelled { boxed: format!("Box<{name}>"), plain: name },
        Shape::Word { name, .. } | Shape::Named(name) => alike(name),
        Shape::List { item, .. } => alike(format!("Vec<{}>", item.plain)),
        Shape::Map { names, values } => alike(format!("std::collections::BTreeMap<{}, {}>", names.as_deref().unwrap_or("String"), values.plain)),
        Shape::Tuple { items, .. } => {
            let [boxed, plain] = [|item: &Spelled| format!("{},", item.boxed), |item: &Spelled| format!("{},", item.plain)].map(|part| format!("({})", items.iter().map(part).join(" ")));
            Spelled { boxed, plain }
        }
        Shape::Nullable(Spelled { boxed, plain }) => Spelled { boxed: format!("Option<{boxed}>"), plain: format!("Option<{plain}>") },
        Shape::Applied { name, argument } => alike(format!("{name}<{}>", argument.plain)),
        Shape::Parameter => alike("T".to_owned()),
    }
}

fn contents(annotation: &Type) -> Vec<&str> {
    match &annotation.0 {
        Shape::Named(name) => vec![name],
        Shape::Nullable(value) => contents(value),
        Shape::Tuple { items, .. } => items.iter().flat_map(|item| contents(item)).collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn scalar_name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "String",
        Scalar::Number => "f64",
        Scalar::Integer(integer) => integer_name(integer),
        Scalar::Boolean => "bool",
        Scalar::Null => "()",
    }
}

fn integer_name(integer: Integer) -> &'static str {
    let widths: [(&str, RangeInclusive<i128>); 6] = [
        ("u8", 0..=u8::MAX.into()),
        ("i8", i8::MIN.into()..=i8::MAX.into()),
        ("u16", 0..=u16::MAX.into()),
        ("i16", i16::MIN.into()..=i16::MAX.into()),
        ("u32", 0..=u32::MAX.into()),
        ("i32", i32::MIN.into()..=i32::MAX.into()),
    ];
    let narrowest = widths.iter().find(|(_, range)| integer.is_within(range)).map(|(name, _)| *name);
    narrowest.unwrap_or(if integer.is_unsigned() { "u64" } else { "i64" })
}

// --- [NAMES]

pub fn identifier(key: &str) -> String {
    let name = AsSnakeCase(key).to_string();
    match name.chars().next() {
        None => "field".to_owned(),
        Some('0'..='9') => format!("_{name}"),
        Some(_) if matches!(name.as_str(), "crate" | "self" | "super") => format!("{name}_"),
        Some(_) if is_keyword(&name) => format!("r#{name}"),
        Some(_) => name,
    }
}

pub(crate) fn is_keyword(name: &str) -> bool { name == "gen" || syn::parse_str::<syn::Ident>(name).is_err() }
