use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{OneOrMany, serde_as};
use zirbana_document::contract::Role;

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
        let (title, shapes) = (value.title.ok_or(Untyped)?, value.shapes.unwrap_or_default());
        Ok(Self { title, shapes, node: Node::try_from(Raw { title: None, shapes: None, ..value })? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Raw<'description>")]
pub(crate) struct Node<'description> {
    pub(crate) doc: Option<&'description str>,
    pub(crate) role: Option<Role<'description>>,
    pub(crate) shape: Shape<'description>,
    pub(crate) exclusive: Option<[&'description str; 2]>,
    pub(crate) dependencies: BTreeMap<&'description str, Vec<&'description str>>,
}

impl Node<'_> {
    pub(crate) fn members(&self) -> &[Self] {
        match &self.shape {
            Shape::Union(members) => members,
            Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Map(_)
            | Shape::Record(_)
            | Shape::Named { name: _, required: _ } => &[],
        }
    }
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
            examples,
            format,
            pattern,
            minimum,
            maximum,
            max_length,
            min_properties,
            unique_items,
            dependent_required,
            not,
        }: Raw<'description>,
    ) -> Result<Self, Untyped> {
        let joined = |members: Vec<Self>| match <[_; 1]>::try_from(members) {
            Ok([Self { role: None, shape, exclusive: None, dependencies, .. }]) if dependencies.is_empty() => Ok(shape),
            Ok(members) => Ok(Shape::Union(members.into())),
            Err(members) if members.is_empty() => Err(Untyped),
            Err(members) => Ok(Shape::Union(members)),
        };
        let null = |member: &Self| matches!(member.shape, Shape::Null);
        let unkind = matches!(&role, Some(Role::Kind { word: kind, part: _ })
            if kind.is_empty() || kind.contains(|letter: char| !matches!(letter, 'a'..='z' | '0'..='9' | '.' | '_' | '-')));
        let checks = [dialect, examples, format, pattern, minimum, maximum, max_length, min_properties, unique_items];
        let stray = (!required.is_empty() && properties.is_none() && reference.is_none()) || shapes.is_some();
        let mut texts = iter::chain(word, words.iter().flatten().copied()).chain(properties.iter().flat_map(BTreeMap::keys).copied());
        (!unkind && !stray && !texts.any(|text| text.contains(char::is_control))).ok_or(Untyped)?;
        let nullable = types.iter().any(|json| matches!(json, Json::Null));
        types.retain(|json| !matches!(json, Json::Null));
        let wrapped = nullable && !types.is_empty();
        let patterned = patterns.map(|patterns| <[_; 1]>::try_from(patterns.into_values().collect::<Vec<_>>()));
        let bare = |shape| Self { doc: None, role: None, shape, exclusive: None, dependencies: BTreeMap::new() };
        let field = |(name, node): (&'description str, Self)| {
            let required = required.contains(name);
            let (shape, accepts_null) = match node.shape {
                Shape::Union(members) if members.iter().any(null) => (joined(members.into_iter().filter(|member| !null(member)).collect())?, true),
                shape => (shape, false),
            };
            Ok((name, Field { required, nullable: accepts_null, node: Self { shape, ..node } }))
        };
        let shape = match (reference, word, words, variants, &types, items) {
            (Some(reference), None, None, None, [], None)
                if properties.is_none() && patterned.is_none() && additional.is_none() && checks.iter().all(Option::is_none) && not.is_none() && !nullable && min_items == 0 =>
                reference.strip_prefix("#/$defs/").map(|name| Shape::Named { name, required }).ok_or(Untyped),
            (None, Some(word), ..) => Ok(Shape::Word(word)),
            (None, None, Some(words), ..) if !words.is_empty() => Ok(Shape::Union(words.into_iter().map(Shape::Word).map(bare).collect())),
            (None, None, None, Some(variants), ..) => joined(variants),
            (None, None, None, None, [], _) if nullable => Ok(Shape::Null),
            (None, None, None, None, [Json::String], _) => Ok(Shape::String),
            (None, None, None, None, [Json::Integer], _) => Ok(Shape::Integer),
            (None, None, None, None, [Json::Boolean], _) => Ok(Shape::Boolean),
            (None, None, None, None, [Json::Array], Some(item)) if min_items <= 1 => Ok(Shape::List { item, non_empty: min_items == 1 }),
            (None, None, None, None, [Json::Object], _) => match (properties, patterned, additional) {
                (Some(properties), None, None | Some(Additional::Closed(false))) => properties.into_iter().map(field).collect::<Result<_, _>>().map(Shape::Record),
                (None, Some(Ok([item])), Some(Additional::Closed(false))) => Ok(Shape::Map(Box::new(item))),
                (None, None, Some(Additional::Each(item))) => Ok(Shape::Map(item)),
                (_, _, None | Some(Additional::Closed(_) | Additional::Each(_))) => Err(Untyped),
            },
            _ => Err(Untyped),
        }?;
        let exclusive = not.and_then(|not| <[_; 2]>::try_from(not.required).ok());
        Ok(Self { doc, role, shape: if wrapped { Shape::Union(vec![bare(shape), bare(Shape::Null)]) } else { shape }, exclusive, dependencies: dependent_required })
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
    Record(BTreeMap<&'description str, Field<'description>>),
    Union(Vec<Node<'description>>),
    Named { name: &'description str, required: BTreeSet<&'description str> },
}

impl<'description> Shape<'description> {
    pub(crate) fn item(&self) -> Option<&Node<'description>> {
        match self {
            Self::List { item, non_empty: _ } => Some(item),
            Self::Null | Self::String | Self::Integer | Self::Boolean | Self::Word(_) | Self::Map(_) | Self::Record(_) | Self::Union(_) | Self::Named { name: _, required: _ } => None,
        }
    }

    pub(crate) fn map_value(&self) -> Option<&Node<'description>> {
        match self { Self::Map(item) => Some(item), _ => None }
    }

    pub(crate) const fn named(&self) -> Option<(&'description str, &BTreeSet<&'description str>)> {
        match self {
            Self::Named { name, required } => Some((name, required)),
            Self::Null | Self::String | Self::Integer | Self::Boolean | Self::Word(_) | Self::List { item: _, non_empty: _ } | Self::Map(_) | Self::Record(_) | Self::Union(_) => None,
        }
    }

    pub(crate) const fn record(&self) -> Option<&BTreeMap<&'description str, Field<'description>>> {
        match self {
            Self::Record(fields) => Some(fields),
            Self::Null | Self::String | Self::Integer | Self::Boolean | Self::Word(_) | Self::List { item: _, non_empty: _ } | Self::Map(_) | Self::Union(_) | Self::Named { name: _, required: _ } =>
                None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) nullable: bool,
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
    examples: Option<IgnoredAny>,
    format: Option<IgnoredAny>,
    pattern: Option<IgnoredAny>,
    minimum: Option<IgnoredAny>,
    maximum: Option<IgnoredAny>,
    #[serde(rename = "maxLength")]
    max_length: Option<IgnoredAny>,
    #[serde(rename = "minProperties")]
    min_properties: Option<IgnoredAny>,
    #[serde(rename = "uniqueItems")]
    unique_items: Option<IgnoredAny>,
    #[serde(borrow, default, rename = "dependentRequired")]
    dependent_required: BTreeMap<&'description str, Vec<&'description str>>,
    #[serde(borrow)]
    not: Option<Forbidden<'description>>,
}

#[derive(Debug, Deserialize)]
struct Forbidden<'description> {
    #[serde(borrow, default)]
    required: Vec<&'description str>,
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
