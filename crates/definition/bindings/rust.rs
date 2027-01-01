use core::{iter, ops::RangeInclusive, slice};
use std::collections::BTreeSet;

use heck::AsSnakeCase;
use itertools::Itertools;
use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use serde_json::Value;
use zirbana::resource::message::{Integer, JsonType, Scalar};

use crate::names::{pascal, unique_names};
use crate::types::{Body, Case, Declaration, Field, Mark, Others, Reading, Shape, Type, Types, Union, Word, constant_type};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const JSON: &str = "serde_json::Value";

const UNRECOGNIZED: &str = "Unrecognized";
const UNTAGGED_VARIANT: &str = "    #[serde(untagged)]\n";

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
    const DERIVE: &str = "#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]\n";

    fn new(types: &'types Types, messages: BTreeSet<&'types str>) -> Self {
        let contents = types.declarations.iter().flat_map(|(name, declaration)| {
            let parts = declaration.body.annotations().into_iter().flat_map(contents);
            parts.map(move |part| (name.as_str(), part))
        });
        Self { types, messages, contents: DiGraphMap::from_edges(contents) }
    }

    fn fields(&self, record: &str, fields: &'types [Field]) -> Vec<&'types Field> {
        let key = self.types.union_of(record).and_then(|(_, union)| if let Reading::Tag(key) = &union.reading { Some(key) } else { None });
        fields.iter().filter(|field| Some(&field.key) != key).collect()
    }

    fn annotations(&self) -> impl Iterator<Item = &'types Type> {
        let written = self.types.declarations.iter().flat_map(move |(name, declaration)| match &declaration.body {
            Body::Record { fields, others } => self.fields(name, fields).into_iter().map(|field| &field.annotation).chain(others.typed()).collect_vec(),
            Body::Union(Union { reading: Reading::Key, .. }) => Vec::new(),
            body @ (Body::Words { .. } | Body::Union(_) | Body::Alias(_) | Body::Recursive(_)) => body.annotations(),
        });
        written.chain(&self.types.roots)
    }

    fn contained(&self, owner: &str, annotation: &Type) -> String {
        let is_holder = |name: &str| name <= owner && has_path_connecting(&self.contents, name, owner, None);
        annotation.render(&|shape| spelled(shape, is_holder)).boxed
    }

    // --- [DECLARATIONS]

    fn declaration(&self, name: &str, Declaration { description, body, .. }: &'types Declaration) -> Option<String> {
        let is_variant = self.types.union_of(name).is_some_and(|(_, union)| union.reading == Reading::Key);
        let declared = match body {
            Body::Record { .. } | Body::Words { .. } if is_variant => return None,
            Body::Record { fields, others } => self.record(name, &self.fields(name, fields), others),
            Body::Words { words, is_open } => enumeration(name, words, *is_open),
            Body::Union(union) => self.union(name, union),
            Body::Alias(target) if !self.messages.contains(name) => format!("pub type {name} = {};\n", self.contained(name, target)),
            Body::Alias(target) | Body::Recursive(target) => format!("{}#[serde(transparent)]\npub struct {name}(pub {});\n", Self::DERIVE, self.contained(name, target)),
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
            let content = self.contained(name, annotation);
            let content = if *is_required || matches!(annotation.0, Shape::Nullable(_)) { content } else { format!("Option<{content}>") };
            format!("{}{deprecation}{attributes}    pub {member}: {content},\n", documentation("    ", description.as_deref()))
        });
        format!("#[derive(Debug, Clone, {default}PartialEq, serde::Deserialize, serde::Serialize)]\n{refusal}pub struct {name} {{\n{}}}\n", fields.chain(rest).format(""))
    }

    // --- [UNIONS]

    fn union(&self, name: &str, Union { cases, reading, is_open }: &Union) -> String {
        let names = unique_names(["Self", UNRECOGNIZED], cases.iter().map(|case| pascal(&case.label)));
        let variants = iter::zip(cases, &names).map(|(case, variant)| {
            let rename = if matches!(reading, Reading::Tag(_)) { format!("    #[serde(rename = {:?})]\n", case.label) } else { String::new() };
            format!("{rename}    {variant}({}),\n", self.contained(name, &case.annotation))
        });
        let untagged = if matches!(reading, Reading::Tag(_) | Reading::Key) { UNTAGGED_VARIANT } else { "" };
        let other = is_open.then(|| format!("{untagged}    {UNRECOGNIZED}({JSON}),\n"));
        let (head, reader) = match reading {
            Reading::Tag(key) => (format!("{}#[serde(tag = {key:?})]\n", Self::DERIVE), String::new()),
            Reading::Key => return format!("{}pub enum {name} {{\n{}}}\n", Self::DERIVE, self.external(name, cases).into_iter().chain(other).format("")),
            Reading::Type | Reading::Trial => (format!("{}#[serde(untagged)]\n", Self::DERIVE), String::new()),
            Reading::Mark => ("#[derive(Debug, Clone, PartialEq, serde::Serialize)]\n#[serde(untagged)]\n".to_owned(), format!("\n{}", reader(name, iter::zip(cases, &names), *is_open))),
        };
        format!("{head}pub enum {name} {{\n{}}}\n{reader}", variants.chain(other).format(""))
    }

    fn external(&self, name: &str, cases: &[Case]) -> Vec<String> {
        let words = cases.iter().flat_map(|case| match &case.annotation.0 {
            Shape::Word { word, .. } => vec![(&word.text, None, word.description.as_deref())],
            Shape::Named(declared) => self.types.declarations.get(declared).map_or_default(|Declaration { description, body, .. }| match body {
                Body::Record { fields, .. } => fields.iter().map(|field| (&field.key, Some(&field.annotation), description.as_deref())).collect_vec(),
                Body::Words { words, .. } => words.iter().map(|word| (&word.text, None, word.description.as_deref())).collect_vec(),
                Body::Union(_) | Body::Alias(_) | Body::Recursive(_) => Vec::new(),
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub fn declarations<'types>(types: &'types Types, messages: impl IntoIterator<Item = &'types str>) -> String {
    let module = Module::new(types, messages.into_iter().collect());
    let declarations = types.declarations.iter().filter_map(|(name, declaration)| module.declaration(name, declaration));
    declarations.chain(constants(module.annotations())).join("\n")
}

pub fn documentation(indentation: &str, text: Option<&str>) -> String { text.unwrap_or_default().lines().map(|line| [format!("{indentation}/// {line}").trim_end(), "\n"].concat()).collect() }

fn constants<'types>(types: impl Iterator<Item = &'types Type>) -> impl Iterator<Item = String> {
    let words = types.flat_map(Type::parts).filter_map(|part| if let Shape::Word { name, word } = &part.0 { Some((name, word)) } else { None });
    words.unique().map(|(name, word)| enumeration(name, slice::from_ref(word), false))
}

fn enumeration(name: &str, words: &[Word], is_open: bool) -> String {
    let variants = unique_names(["Self", UNRECOGNIZED], words.iter().map(|word| pascal(&word.text)));
    let variants =
        iter::zip(words, variants).map(|(Word { text, description }, variant)| format!("{}    #[serde(rename = {text:?})]\n    {variant},\n", documentation("    ", description.as_deref())));
    let (copy, other) = if is_open { ("", Some(format!("{UNTAGGED_VARIANT}    {UNRECOGNIZED}(String),\n"))) } else { ("Copy, ", None) };
    let derive = format!("#[derive(Debug, Clone, {copy}PartialEq, Eq, PartialOrd, Ord, Hash, serde::Deserialize, serde::Serialize)]\n");
    format!("{derive}pub enum {name} {{\n{}}}\n", variants.chain(other).format(""))
}

fn reader<'case>(name: &str, cases: impl Iterator<Item = (&'case Case, &'case String)>, is_open: bool) -> String {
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
        Mark::Types { key, types } => {
            let value = key.as_ref().map_or_else(|| "value".to_owned(), |key| format!("value[{key:?}]"));
            types.iter().map(|word| is_type(&value, word)).join(" || ")
        }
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

// --- [ANNOTATIONS]

pub fn annotation(annotation: &Type) -> String { annotation.render(&|shape| spelled(shape, |_| false)).plain }

pub(crate) fn scalar_name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "String",
        Scalar::Number => "f64",
        Scalar::Integer(integer) => integer_name(integer),
        Scalar::Boolean => "bool",
        Scalar::Null => "()",
    }
}

fn spelled(shape: Shape<Spelled>, is_holder: impl Fn(&str) -> bool) -> Spelled {
    let alike = |plain: String| Spelled { boxed: plain.clone(), plain };
    match shape {
        Shape::Any => alike(JSON.to_owned()),
        Shape::Scalar(scalar) => alike(scalar_name(scalar).to_owned()),
        Shape::Formatted(_) => alike("String".to_owned()),
        Shape::Constants(values) => alike(scalar_name(constant_type(&values)).to_owned()),
        Shape::Named(name) if is_holder(&name) => Spelled { boxed: format!("Box<{name}>"), plain: name },
        Shape::Word { name, .. } | Shape::Named(name) => alike(name),
        Shape::List { item, .. } | Shape::OneOrMany(item) => alike(format!("Vec<{}>", item.plain)),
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
