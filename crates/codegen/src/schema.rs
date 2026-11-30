use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{OneOrMany, serde_as};
use zirbana_document::Role;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Json {
    Null,
    String,
    Integer,
    Boolean,
    Array,
    Object,
}

pub(crate) type Fields<'description> = BTreeMap<&'description str, Field<'description>>;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(try_from = "Raw<'description>")]
pub(crate) struct Root<'description> {
    pub(crate) title: &'description str,
    pub(crate) shapes: BTreeMap<&'description str, Node<'description>>,
    pub(crate) node: Node<'description>,
}

impl<'description> TryFrom<Raw<'description>> for Root<'description> {
    type Error = Untyped;

    fn try_from(value: Raw<'description>) -> Result<Self, Untyped> {
        let (Some(title), shapes) = (value.title, value.shapes.unwrap_or_default()) else { return Err(Untyped) };
        Ok(Self { title, shapes, node: Node::try_from(Raw { title: None, shapes: None, ..value })? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Raw<'description>")]
pub(crate) struct Node<'description> {
    pub(crate) doc: Option<&'description str>,
    pub(crate) role: Option<Role<'description>>,
    pub(crate) shape: Shape<'description>,
}

impl<'description> TryFrom<Raw<'description>> for Node<'description> {
    type Error = Untyped;

    fn try_from(
        Raw {
            doc,
            role,
            mut types,
            word,
            words,
            reference,
            variants,
            items,
            min_items,
            properties,
            patterns,
            required,
            additional,
            title: _,
            shapes,
            dialect,
            default: _,
            format,
            pattern,
            minimum,
            maximum,
            min_properties,
            unique_items,
            not,
        }: Raw<'description>,
    ) -> Result<Self, Untyped> {
        let joined = |members: Vec<Self>| match <[_; 1]>::try_from(members) {
            Ok([Self { doc: _, role: None, shape }]) => Ok(shape),
            Ok(members) => Ok(Shape::Union(members.into())),
            Err(members) if members.is_empty() => Err(Untyped),
            Err(members) => Ok(Shape::Union(members)),
        };
        let null = |member: &Self| matches!(member.shape, Shape::Null);
        let optional = |stated: Shape<'description>| match stated {
            Shape::Union(members) if members.iter().any(null) => joined(members.into_iter().filter(|member| !null(member)).collect()),
            held @ (Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Map(_)
            | Shape::Record(_)
            | Shape::Union(_)
            | Shape::Named { name: _, required: _ }) => Ok(held),
        };
        let unkind = matches!(&role, Some(Role::Kind { word: kind, part: _ })
            if kind.is_empty() || kind.contains(|letter: char| !matches!(letter, 'a'..='z' | '0'..='9' | '.' | '_' | '-')));
        let checks = [dialect, format, pattern, minimum, maximum, min_properties, unique_items, not];
        let stray = (!required.is_empty() && properties.is_none() && reference.is_none()) || shapes.is_some();
        let mut texts = iter::chain(word, words.iter().flatten().copied()).chain(properties.iter().flat_map(BTreeMap::keys).copied());
        if unkind || stray || texts.any(|text| text.contains(char::is_control)) {
            return Err(Untyped);
        }
        let nullable = types.iter().any(|json| matches!(json, Json::Null));
        types.retain(|json| !matches!(json, Json::Null));
        let wrapped = nullable && !types.is_empty();
        let patterned = patterns.map(|patterns| <[_; 1]>::try_from(patterns.into_values().collect::<Vec<_>>()));
        let bare = |shape| Self { doc: None, role: None, shape };
        let shape = match (reference, word, words, variants, &types, items, properties, patterned, additional) {
            (Some(reference), None, None, None, [], None, None, None, None) if checks.iter().all(Option::is_none) && !nullable && min_items == 0 =>
                reference.strip_prefix("#/$defs/").map(|name| Shape::Named { name, required }).ok_or(Untyped)?,
            (None, Some(word), ..) => Shape::Word(word),
            (None, None, Some(words), ..) if !words.is_empty() => Shape::Union(words.into_iter().map(Shape::Word).map(bare).collect()),
            (None, None, None, Some(variants), ..) => joined(variants)?,
            (None, None, None, None, [], ..) if nullable => Shape::Null,
            (None, None, None, None, [Json::String], ..) => Shape::String,
            (None, None, None, None, [Json::Integer], ..) => Shape::Integer,
            (None, None, None, None, [Json::Boolean], ..) => Shape::Boolean,
            (None, None, None, None, [Json::Array], Some(item), ..) if min_items <= 1 => Shape::List { item, non_empty: min_items == 1 },
            (None, None, None, None, [Json::Object], _, Some(properties), None, None | Some(Additional::Closed(false))) => Shape::Record(
                properties
                    .into_iter()
                    .map(|(name, node)| {
                        if required.contains(name) {
                            Ok((name, Field { required: true, node }))
                        } else {
                            optional(node.shape).map(|shape| (name, Field { required: false, node: Self { shape, ..node } }))
                        }
                    })
                    .try_collect()?,
            ),
            (None, None, None, None, [Json::Object], _, None, Some(Ok([item])), Some(Additional::Closed(false))) => Shape::Map(Box::new(item)),
            (None, None, None, None, [Json::Object], _, None, None, Some(Additional::Each(item))) => Shape::Map(item),
            (.., None | Some(Additional::Closed(_) | Additional::Each(_))) => return Err(Untyped),
        };
        Ok(Self { doc, role, shape: if wrapped { Shape::Union(vec![bare(shape), bare(Shape::Null)]) } else { shape } })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Shape<'description> {
    Null,
    String,
    Integer,
    Boolean,
    Word(&'description str),
    List { item: Box<Node<'description>>, non_empty: bool },
    Map(Box<Node<'description>>),
    Record(Fields<'description>),
    Union(Vec<Node<'description>>),
    Named { name: &'description str, required: BTreeSet<&'description str> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) node: Node<'description>,
}

#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw<'description> {
    #[serde(borrow, rename = "description")]
    doc: Option<&'description str>,
    #[serde(borrow, rename = "x-zirbana")]
    role: Option<Role<'description>>,
    #[serde_as(as = "OneOrMany<_>")]
    #[serde(rename = "type", default)]
    types: Vec<Json>,
    #[serde(borrow, rename = "const")]
    word: Option<&'description str>,
    #[serde(borrow, rename = "enum")]
    words: Option<Vec<&'description str>>,
    #[serde(borrow, rename = "$ref")]
    reference: Option<&'description str>,
    #[serde(borrow, rename = "anyOf", alias = "oneOf")]
    variants: Option<Vec<Node<'description>>>,
    #[serde(borrow)]
    items: Option<Box<Node<'description>>>,
    #[serde(rename = "minItems", default)]
    min_items: u64,
    #[serde(borrow)]
    properties: Option<BTreeMap<&'description str, Node<'description>>>,
    #[serde(borrow, rename = "patternProperties")]
    patterns: Option<BTreeMap<&'description str, Node<'description>>>,
    #[serde(borrow, default)]
    required: BTreeSet<&'description str>,
    #[serde(borrow, rename = "additionalProperties")]
    additional: Option<Additional<'description>>,
    #[serde(borrow)]
    title: Option<&'description str>,
    #[serde(borrow, rename = "$defs")]
    shapes: Option<BTreeMap<&'description str, Node<'description>>>,
    #[serde(rename = "$schema")]
    dialect: Option<IgnoredAny>,
    #[expect(dead_code, reason = "JSON Schema's `default` annotates a value and narrows no shape, so the reader takes it beside any shape and reads none of it")]
    default: Option<IgnoredAny>,
    format: Option<IgnoredAny>,
    pattern: Option<IgnoredAny>,
    minimum: Option<IgnoredAny>,
    maximum: Option<IgnoredAny>,
    #[serde(rename = "minProperties")]
    min_properties: Option<IgnoredAny>,
    #[serde(rename = "uniqueItems")]
    unique_items: Option<IgnoredAny>,
    not: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Additional<'description> {
    Closed(bool),
    Each(#[serde(borrow)] Box<Node<'description>>),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("holds no shape a generator reads")]
pub(crate) struct Untyped;
