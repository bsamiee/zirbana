use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Deserialize;
use zirbana::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct Root<'description> {
    pub(crate) title: &'description str,
    #[serde(borrow, default, rename = "$defs")]
    pub(crate) shapes: BTreeMap<&'description str, SchemaNode<'description>>,
    #[serde(borrow, flatten)]
    pub(crate) node: SchemaNode<'description>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "Keywords<'description>")]
pub(crate) struct SchemaNode<'description> {
    pub(crate) doc: Option<&'description str>,
    pub(crate) role: Option<Annotation<'description>>,
    pub(crate) name: Option<(&'description str, String)>,
    pub(crate) shape: SchemaType<'description>,
}

impl<'description> SchemaNode<'description> {
    pub(crate) const fn bare(shape: SchemaType<'description>) -> Self { Self { doc: None, role: None, name: None, shape } }

    pub(crate) fn union(members: impl IntoIterator<Item = Self>) -> Self { members.into_iter().unique().exactly_one().unwrap_or_else(|members| Self::bare(SchemaType::Union(members.collect()))) }

    pub(crate) fn members(&self) -> &[Self] { if let SchemaType::Union(members) = &self.shape { members } else { &[] } }

    pub(crate) fn children(&self) -> Vec<&Self> {
        match &self.shape {
            SchemaType::List { item, .. } | SchemaType::Map(item) => vec![item],
            SchemaType::Record(fields) => fields.values().map(|field| &field.node).collect(),
            SchemaType::Union(members) => members.iter().collect(),
            SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Word(_) | SchemaType::Named(_) | SchemaType::Handle(_) | SchemaType::Identifier(_) =>
                Vec::new(),
        }
    }

    pub(crate) fn nested(&self) -> impl Iterator<Item = &Self> {
        let mut pending = vec![self];
        iter::from_fn(move || pending.pop().inspect(|node| pending.extend(node.children().into_iter().rev())))
    }

    pub(crate) fn positional(&self) -> Option<&[&'description str]> { if let Some(Annotation::Builder(positional)) = &self.role { Some(positional) } else { None } }

    pub(crate) fn tagged(&self) -> Option<(&'description str, &Self)> {
        self.positional()?;
        let (tag, field) = self.shape.record().filter(|fields| fields.len() == 1)?.first_key_value()?;
        Some((*tag, &field.node))
    }
}

impl<'description> TryFrom<Keywords<'description>> for SchemaNode<'description> {
    type Error = &'static str;

    fn try_from(Keywords { doc, role, ty, word, words, reference, variants, items, min_items, properties, patterns, required, additional }: Keywords<'description>) -> Result<Self, Self::Error> {
        let field = |(name, node)| (name, Field { required: required.contains(name), node });
        let shape = match (reference, properties, variants, items, word, words) {
            (Some(reference), ..) => SchemaType::Named(reference.strip_prefix("#/$defs/").ok_or("refers to no local definition")?),
            (_, Some(properties), ..) => SchemaType::Record(properties.into_iter().map(field).collect()),
            (_, _, Some(variants), ..) => SchemaType::Union(variants),
            (_, _, _, Some(item), ..) => SchemaType::List { item, non_empty: min_items > 0 },
            (.., Some(word), _) => SchemaType::Word(word),
            (.., Some(words)) => SchemaType::Union(words.into_iter().map(SchemaType::Word).map(Self::bare).collect()),
            _ => match (ty, patterns.and_then(|patterns| patterns.into_values().next()), additional) {
                (Some(Json::Object), Some(item), _) => SchemaType::Map(Box::new(item)),
                (Some(Json::Object), None, Some(Additional::Each(item))) => SchemaType::Map(item),
                (Some(Json::Object), None, Some(Additional::Allowed(false))) => SchemaType::Record(BTreeMap::new()),
                (Some(Json::String), ..) => SchemaType::String,
                (Some(Json::Integer), ..) => SchemaType::Integer,
                (Some(Json::Number), ..) => SchemaType::Number,
                (Some(Json::Boolean), ..) => SchemaType::Boolean,
                _ => return Err("holds a shape no generator reads"),
            },
        };
        let shape = match shape {
            SchemaType::Union(mut members) if matches!(members.as_slice(), [Self { doc: None, role: None, .. }]) => members.swap_remove(0).shape,
            shape => shape,
        };
        Ok(Self { doc, role, name: None, shape })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum SchemaType<'description> {
    String,
    Integer,
    Number,
    Boolean,
    Word(&'description str),
    List { item: Box<SchemaNode<'description>>, non_empty: bool },
    Map(Box<SchemaNode<'description>>),
    Record(BTreeMap<&'description str, Field<'description>>),
    Union(Vec<SchemaNode<'description>>),
    Named(&'description str),
    Handle(&'description str),
    Identifier(&'description str),
}

impl<'description> SchemaType<'description> {
    pub(crate) const fn named(&self) -> Option<&'description str> { if let Self::Named(name) = self { Some(name) } else { None } }

    pub(crate) const fn record(&self) -> Option<&BTreeMap<&'description str, Field<'description>>> { if let Self::Record(fields) = self { Some(fields) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) node: SchemaNode<'description>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Json {
    String,
    Integer,
    Number,
    Boolean,
    Array,
    Object,
}

#[derive(Debug, Deserialize)]
struct Keywords<'description> {
    #[serde(borrow, rename = "description")]
    doc: Option<&'description str>,
    #[serde(borrow, rename = "x-builder")]
    role: Option<Annotation<'description>>,
    #[serde(rename = "type")]
    ty: Option<Json>,
    #[serde(borrow, rename = "const")]
    word: Option<&'description str>,
    #[serde(borrow, rename = "enum")]
    words: Option<Vec<&'description str>>,
    #[serde(borrow, rename = "$ref")]
    reference: Option<&'description str>,
    #[serde(borrow, rename = "anyOf", alias = "oneOf")]
    variants: Option<Vec<SchemaNode<'description>>>,
    #[serde(borrow)]
    items: Option<Box<SchemaNode<'description>>>,
    #[serde(rename = "minItems", default)]
    min_items: u64,
    #[serde(borrow)]
    properties: Option<BTreeMap<&'description str, SchemaNode<'description>>>,
    #[serde(borrow, rename = "patternProperties")]
    patterns: Option<BTreeMap<&'description str, SchemaNode<'description>>>,
    #[serde(borrow, default)]
    required: BTreeSet<&'description str>,
    #[serde(borrow, rename = "additionalProperties")]
    additional: Option<Additional<'description>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Additional<'description> {
    Allowed(bool),
    Each(#[serde(borrow)] Box<SchemaNode<'description>>),
}
