//! The interface description as JSON Schema writes it, read into the shapes every generator reads: each node with its doc, its role, and the values it
//! admits.

use core::iter;
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_with::{OneOrMany, serde_as};

/// A node of the description that holds no shape a generator reads: a set of no word, a word or a key holding a control character, which genco 0.20.1
/// escapes wrongly in both languages, or a kind holding other than lowercase letters, digits, `.`, `_`, and `-`, which each language writes inside a
/// template of its identity.
#[derive(Debug, thiserror::Error)]
#[error("holds no shape a generator reads")]
pub(crate) struct Untyped;

/// The root of the description: the name of its shape, and the shapes it names under `$defs`.
#[derive(Debug, Deserialize)]
pub(crate) struct Root<'description> {
    pub(crate) title: &'description str,
    #[serde(borrow, rename = "$defs", default)]
    pub(crate) shapes: BTreeMap<&'description str, Node<'description>>,
}

/// One node of the description as JSON Schema writes it, before it is read: `type` is one JSON type, or several of which one is `null`.
#[serde_as]
#[derive(Debug, Deserialize)]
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
    #[serde(borrow, default)]
    required: Vec<&'description str>,
    #[serde(borrow, rename = "additionalProperties")]
    additional_properties: Option<AdditionalProperties<'description>>,
}

/// A JSON type a generator reads.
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

/// `additionalProperties` of an object: closed, or the shape of each value of a map.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AdditionalProperties<'description> {
    Closed(bool),
    Each(#[serde(borrow)] Box<Node<'description>>),
}

/// `x-zirbana` of a node: the builder it declares, the kernel value a field takes, the mark of a field that is the identity of what its builder makes,
/// the kind an identity shape holds, the field of the nearest builder holding it whose keys a map prints in place of its values, the shape the builder
/// whose record holds a map attaches to each of its values, or the named shape whose builders a field of words takes uncalled.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Role<'description> {
    Builder {
        name: &'description str,
        module: &'description str,
        #[serde(borrow)]
        positional: Vec<&'description str>,
    },
    Fill(Fill),
    Identity,
    Kind(&'description str),
    Key(&'description str),
    Attach(&'description str),
    Uncalled(&'description str),
}

/// A value the kernel of each language holds, exported under its word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub(crate) enum Fill {
    /// Release of the declaring package, which a document states as its schema.
    Version,
}

/// One shape of the description as a generator reads it, with what it means.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Raw<'description>")]
pub(crate) struct Node<'description> {
    pub(crate) doc: Option<&'description str>,
    pub(crate) role: Option<Role<'description>>,
    pub(crate) shape: Shape<'description>,
}

/// What values a node admits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Shape<'description> {
    Null,
    String,
    Integer,
    Boolean,
    /// One word of a closed set.
    Word(&'description str),
    List {
        item: Box<Node<'description>>,
        /// Whether it holds at least one item.
        non_empty: bool,
    },
    /// Text keys, each holding a value of one shape.
    Map(Box<Node<'description>>),
    Record(Fields<'description>),
    Union(Vec<Node<'description>>),
    /// A shape the description names under `$defs`.
    Named(&'description str),
}

/// The fields of a record, by key.
pub(crate) type Fields<'description> = BTreeMap<&'description str, Field<'description>>;

/// One field of a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) node: Node<'description>,
}

impl<'description> TryFrom<Raw<'description>> for Node<'description> {
    type Error = Untyped;

    fn try_from(Raw { doc, role, mut types, word, words, reference, variants, items, min_items, properties, required, additional_properties }: Raw<'description>) -> Result<Self, Untyped> {
        let quoted = iter::chain(word, words.iter().flatten().copied()).chain(properties.iter().flat_map(BTreeMap::keys).copied());
        let kind = match role {
            Some(Role::Kind(kind)) => !kind.is_empty() && kind.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-')),
            Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None => true,
        };
        if !kind || quoted.into_iter().any(|text| text.contains(char::is_control)) {
            return Err(Untyped);
        }
        let typed = !types.is_empty();
        types.retain(|json| *json != Json::Null);
        let shape = match (reference, word, words, variants, &types, items, properties, additional_properties) {
            (Some(reference), ..) => reference.strip_prefix("#/$defs/").map(Shape::Named).ok_or(Untyped)?,
            (None, Some(word), ..) => Shape::Word(word),
            (None, None, Some(words), ..) if !words.is_empty() => Shape::Union(words.into_iter().map(Shape::Word).map(|shape| Self { doc: None, role: None, shape }).collect()),
            (None, None, None, Some(variants), ..) => match <[_; 1]>::try_from(variants.into_iter().filter(|variant| !matches!(variant.shape, Shape::Null)).collect::<Vec<_>>()) {
                Ok([Self { doc: _, role: None, shape }]) => shape,
                Ok(variants) => Shape::Union(variants.into()),
                Err(variants) if variants.is_empty() => return Err(Untyped),
                Err(variants) => Shape::Union(variants),
            },
            (None, None, None, None, [], ..) if typed => Shape::Null,
            (None, None, None, None, [Json::String], ..) => Shape::String,
            (None, None, None, None, [Json::Integer], ..) => Shape::Integer,
            (None, None, None, None, [Json::Boolean], ..) => Shape::Boolean,
            (None, None, None, None, [Json::Array], Some(item), ..) if min_items <= 1 => Shape::List { item, non_empty: min_items == 1 },
            (None, None, None, None, [Json::Object], _, Some(properties), None | Some(AdditionalProperties::Closed(false))) =>
                Shape::Record(properties.into_iter().map(|(name, node)| (name, Field { required: required.contains(&name), node })).collect()),
            (None, None, None, None, [Json::Object], _, None, Some(AdditionalProperties::Each(item))) => Shape::Map(item),
            (.., None | Some(AdditionalProperties::Closed(_) | AdditionalProperties::Each(_))) => return Err(Untyped),
        };
        Ok(Self { doc, role, shape })
    }
}
