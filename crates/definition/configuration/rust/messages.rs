use core::{cmp::Reverse, iter};

use itertools::Itertools;
use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use zirbana::resource::message::Scalar;

use super::{ATTRIBUTES, identifier};
use crate::messages::{Body, Declaration, Field, Messages, Others, Type, Word, pascal, unique_names};
use crate::variables::Variables;

// --- [VALUES] --------------------------------------------------------------------------

const DERIVE: &str = "#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]";

// --- [TYPES] ---------------------------------------------------------------------------

struct Module<'app> {
    messages: &'app Messages<'app>,
    contents: DiGraphMap<&'app str, ()>,
}

impl<'app> From<&'app Messages<'app>> for Module<'app> {
    fn from(messages: &'app Messages<'app>) -> Self {
        let contents = messages.declarations.iter().flat_map(|(name, declaration)| parts(messages, name, &declaration.body).into_iter().filter_map(content).map(move |part| (name.as_str(), part)));
        Self { messages, contents: DiGraphMap::from_edges(contents) }
    }
}

impl Module<'_> {
    fn declaration(&self, name: &str, Declaration { description, body }: &Declaration<'_>) -> String {
        let declared = match body {
            Body::Record { fields, others } => self.record(name, &self.messages.fields(name, fields), others),
            Body::Words(words) => enumeration(name, words),
            Body::Union { members, tag: Some(tag) } => {
                let cases = iter::zip(&tag.words, members).map(|(word, member)| (format!("    #[serde(rename = {word:?})]\n"), (*word).to_owned(), member));
                self.union(name, &format!("tag = {:?}", tag.key), &cases.collect_vec())
            }
            Body::Union { members, tag: None } => match members.iter().unique_by(|member| annotated(member)).sorted_by_key(|member| self.breadth(member)).collect_vec().as_slice() {
                [only] => newtype(name, &self.contained(name, only)),
                several => self.union(name, "untagged", &several.iter().map(|member| (String::new(), label(name, member), *member)).collect_vec()),
            },
            Body::Alias(target) => self.alias(name, target),
        };
        let constants = parts(self.messages, name, body).into_iter().filter_map(|part| if let Type::Word { name: constant, word } = part.leaf() { Some((constant, *word)) } else { None });
        let constants = constants.map(|(constant, text)| format!("\n{}", enumeration(constant, &[Word { text, description: None }])));
        format!("{}{declared}{}", documentation("", description.as_deref()), constants.format(""))
    }

    fn record(&self, name: &str, fields: &[&Field<'_>], others: &Others<'_>) -> String {
        let members = unique_names([], fields.iter().map(|field| identifier(field.key)).chain(["others".to_owned()]));
        let (refusal, rest) = match others {
            Others::Allowed => ("", None),
            Others::Refused => ("#[serde(deny_unknown_fields)]\n", None),
            Others::Typed(value) => ("", members.last().map(|member| format!("    #[serde(flatten)]\n    pub {member}: std::collections::BTreeMap<String, {}>,\n", annotated(value)))),
        };
        let fields = iter::zip(fields, &members).map(|(Field { key, description, is_required, annotation }, member)| {
            let rename = (member.trim_start_matches("r#") != *key).then(|| format!("rename = {key:?}"));
            let absence = (!is_required).then(|| r#"default, skip_serializing_if = "Option::is_none""#.to_owned());
            let attributes = iter::chain(rename, absence).join(", ");
            let attributes = if attributes.is_empty() { attributes } else { format!("    #[serde({attributes})]\n") };
            let annotation = match annotation {
                Type::Nullable(value) if !is_required => self.contained(name, value),
                annotation => self.contained(name, annotation),
            };
            let annotation = if *is_required { annotation } else { format!("Option<{annotation}>") };
            format!("{}{attributes}    pub {member}: {annotation},\n", documentation("    ", description.as_deref()))
        });
        format!("{DERIVE}\n{refusal}pub struct {name} {{\n{}}}\n", fields.chain(rest).format(""))
    }

    fn union(&self, name: &str, representation: &str, cases: &[(String, String, &Type<'_>)]) -> String {
        let variants = unique_names(["Self"], cases.iter().map(|(_, word, _)| pascal(word)));
        let variants = iter::zip(cases, variants).map(|((rename, _, member), variant)| format!("{rename}    {variant}({}),\n", self.contained(name, member)));
        format!("{DERIVE}\n#[serde({representation})]\npub enum {name} {{\n{}}}\n", variants.format(""))
    }

    fn breadth(&self, member: &Type<'_>) -> (u8, Reverse<usize>) {
        let rank = |group| (group, Reverse(0));
        match member {
            Type::Word { .. } => rank(0),
            Type::Constant(_) | Type::Scalar(Scalar::Integer | Scalar::Boolean | Scalar::Null) => rank(1),
            Type::Scalar(Scalar::Number | Scalar::String) | Type::Map(_) => rank(2),
            Type::List(part) | Type::Nullable(part) if part.declaration().is_none() => self.breadth(part),
            Type::List(_) | Type::Nullable(_) => rank(3),
            Type::Named(name) => match self.messages.declarations.get(name).map(|declaration| &declaration.body) {
                Some(Body::Words(_)) => rank(0),
                Some(Body::Record { fields, others }) => {
                    let required = fields.iter().filter(|field| field.is_required).count();
                    let is_open = !matches!(others, Others::Refused);
                    (if is_open && required == 0 { 3 } else { u8::from(is_open) }, Reverse(required))
                }
                Some(Body::Alias(target)) if !self.messages.is_recursive(name) => self.breadth(target),
                Some(Body::Alias(_) | Body::Union { .. }) | None => rank(3),
            },
        }
    }

    fn alias(&self, name: &str, target: &Type<'_>) -> String {
        let is_root = self.messages.names.values().any(|root| root == name);
        let is_nominal = matches!(target, Type::Named(next) if self.messages.target(next).is_none());
        let contained = self.contained(name, target);
        if is_nominal || !is_root && !self.messages.is_recursive(name) { format!("pub type {name} = {contained};\n") } else { newtype(name, &contained) }
    }

    fn contained(&self, owner: &str, annotation: &Type<'_>) -> String {
        match annotation {
            Type::Nullable(value) => format!("Option<{}>", self.contained(owner, value)),
            Type::Named(name) if name.as_str() <= owner && has_path_connecting(&self.contents, name.as_str(), owner, None) => format!("Box<{name}>"),
            annotation => annotated(annotation),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(variables: &Variables<'_>) -> String {
    let module = Module::from(&variables.messages);
    let declarations = variables.messages.declarations.iter().map(|(name, declaration)| module.declaration(name, declaration)).join("\n");
    format!("// {}\n{ATTRIBUTES}\n\n{declarations}", variables.heading("Messages"))
}

// --- [DECLARATIONS]

fn enumeration(name: &str, words: &[Word<'_>]) -> String {
    let variants = unique_names(["Self"], words.iter().map(|word| pascal(word.text)));
    let variants =
        iter::zip(words, variants).map(|(Word { text, description }, variant)| format!("{}    #[serde(rename = {text:?})]\n    {variant},\n", documentation("    ", description.as_deref())));
    format!("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]\npub enum {name} {{\n{}}}\n", variants.format(""))
}

fn newtype(name: &str, contained: &str) -> String { format!("{DERIVE}\n#[serde(transparent)]\npub struct {name}(pub {contained});\n") }

fn documentation(indentation: &str, text: Option<&str>) -> String { text.map_or_default(|text| format!("{indentation}/// {text}\n")) }

// --- [ANNOTATIONS]

fn annotated(annotation: &Type<'_>) -> String {
    match annotation {
        Type::Scalar(scalar) => scalar_name(*scalar).to_owned(),
        Type::Constant(value) => scalar_name(Scalar::from(*value)).to_owned(),
        Type::Word { name, .. } | Type::Named(name) => name.clone(),
        Type::List(item) => format!("Vec<{}>", annotated(item)),
        Type::Map(value) => format!("std::collections::BTreeMap<String, {}>", annotated(value)),
        Type::Nullable(value) => format!("Option<{}>", annotated(value)),
    }
}

fn parts<'part, 'app>(messages: &Messages<'app>, name: &str, body: &'part Body<'app>) -> Vec<&'part Type<'app>> {
    match body {
        Body::Record { fields, others } => {
            let others = if let Others::Typed(value) = others { Some(value) } else { None };
            messages.fields(name, fields).into_iter().map(|field| &field.annotation).chain(others).collect()
        }
        Body::Words(_) => Vec::new(),
        Body::Union { members, .. } => members.iter().collect(),
        Body::Alias(target) => vec![target],
    }
}

fn content<'part>(annotation: &'part Type<'_>) -> Option<&'part str> {
    match annotation {
        Type::Named(name) => Some(name),
        Type::Nullable(value) => content(value),
        Type::Scalar(_) | Type::Constant(_) | Type::Word { .. } | Type::List(_) | Type::Map(_) => None,
    }
}

fn label(union: &str, member: &Type<'_>) -> String {
    match member {
        Type::Scalar(scalar) => scalar.to_string(),
        Type::Constant(value) => Scalar::from(*value).to_string(),
        Type::Word { word, .. } => (*word).to_owned(),
        Type::List(_) => "list".to_owned(),
        Type::Map(_) => "map".to_owned(),
        Type::Nullable(value) => label(union, value),
        Type::Named(name) => name.strip_prefix(union).unwrap_or(name).to_owned(),
    }
}

const fn scalar_name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "String",
        Scalar::Number => "f64",
        Scalar::Integer => "i64",
        Scalar::Boolean => "bool",
        Scalar::Null => "()",
    }
}
