use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::de::{Error, IgnoredAny};
use serde::{Deserialize, Deserializer};
use serde_untagged::UntaggedEnumVisitor;
use zirbana::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct Root<'description> {
    pub(crate) title: &'description str,
    #[serde(default, rename = "$defs")]
    pub(crate) shapes: BTreeMap<&'description str, SchemaNode<'description>>,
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

    fn try_from(keywords: Keywords<'description>) -> Result<Self, Self::Error> {
        let Keywords { description: doc, role, r#type, reference, r#const, r#enum, any_of, all_of, items, min_items, properties, pattern_properties, additional_properties, required } = keywords;
        let field = |(name, node)| (name, Field { required: required.contains(name), node });
        let stated = [
            reference.map(|target| SchemaType::Named(target.strip_prefix("#/$defs/").unwrap_or(target))),
            properties.map(|fields| SchemaType::Record(fields.into_iter().map(field).collect())),
            any_of.map(SchemaType::Union),
            items.map(|item| SchemaType::List { item, non_empty: min_items > 0 }),
            r#const.map(SchemaType::Word),
            r#enum.map(|words| SchemaType::Union(words.into_iter().map(SchemaType::Word).map(Self::bare).collect())),
        ];
        let maps = pattern_properties.into_values().chain(additional_properties).map(|item| SchemaType::Map(Box::new(item)));
        let shape = match (all_of, stated.into_iter().flatten().chain(maps).at_most_one()) {
            (None, Ok(shape)) => shape.or(r#type).ok_or("states no type. Give it a `type` other than `null`, a `$ref`, words, variants, items, fields or a map"),
            _ => Err("states more than one type, as a flattened enum or map does. Give each a field of its own"),
        }?;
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

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", expecting = "a schema that states one type")]
struct Keywords<'description> {
    description: Option<&'description str>,
    #[serde(rename = "x-builder")]
    role: Option<Annotation<'description>>,
    #[serde(deserialize_with = "plain")]
    r#type: Option<SchemaType<'description>>,
    #[serde(rename = "$ref")]
    reference: Option<&'description str>,
    r#const: Option<&'description str>,
    r#enum: Option<Vec<&'description str>>,
    #[serde(alias = "oneOf")]
    any_of: Option<Vec<SchemaNode<'description>>>,
    all_of: Option<IgnoredAny>,
    items: Option<Box<SchemaNode<'description>>>,
    min_items: u64,
    properties: Option<BTreeMap<&'description str, SchemaNode<'description>>>,
    pattern_properties: BTreeMap<&'description str, SchemaNode<'description>>,
    #[serde(deserialize_with = "additional")]
    additional_properties: Option<SchemaNode<'description>>,
    required: BTreeSet<&'description str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn plain<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<SchemaType<'de>>, D::Error> {
    let word = UntaggedEnumVisitor::new().expecting("the name of one type, without `null`").string(|word| {
        Ok(match word {
            "string" => Some(SchemaType::String),
            "integer" => Some(SchemaType::Integer),
            "number" => Some(SchemaType::Number),
            "boolean" => Some(SchemaType::Boolean),
            "object" => Some(SchemaType::Record(BTreeMap::new())),
            _ => None,
        })
    });
    word.deserialize(deserializer)
}

fn additional<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<SchemaNode<'de>>, D::Error> {
    UntaggedEnumVisitor::new()
        .bool(|is_open| if is_open { Err(Error::custom("admits fields of any value, which no type states")) } else { Ok(None) })
        .map(|schema| schema.deserialize().map(Some))
        .deserialize(deserializer)
}
