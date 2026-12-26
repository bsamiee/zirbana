use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use percent_encoding::percent_decode_str;
use serde::de::{Error, IgnoredAny};
use serde::{Deserialize, Deserializer};
use serde_untagged::UntaggedEnumVisitor;
use zirbana::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct SchemaDocument<'description> {
    pub(crate) title: &'description str,
    #[serde(default, rename = "$defs")]
    pub(crate) definitions: BTreeMap<&'description str, SchemaNode<'description>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "Keywords<'description>")]
pub(crate) struct SchemaNode<'description> {
    pub(crate) description: Option<&'description str>,
    pub(crate) annotation: Option<Annotation<'description>>,
    pub(crate) name: Option<String>,
    pub(crate) required: bool,
    pub(crate) schema_type: SchemaType<'description>,
}

impl<'description> SchemaNode<'description> {
    pub(crate) const fn new(schema_type: SchemaType<'description>) -> Self { Self { description: None, annotation: None, name: None, required: false, schema_type } }

    pub(crate) fn union(members: impl IntoIterator<Item = Self>) -> Self { members.into_iter().unique().exactly_one().unwrap_or_else(|members| Self::new(SchemaType::Union(members.collect()))) }

    pub(crate) fn union_members(&self) -> &[Self] { if let SchemaType::Union(members) = &self.schema_type { members } else { &[] } }

    pub(crate) fn children(&self) -> impl Iterator<Item = &Self> {
        let item = match &self.schema_type {
            SchemaType::List { item, .. } | SchemaType::Map(item) => Some(item.as_ref()),
            _ => None,
        };
        let properties = self.schema_type.record().into_iter().flat_map(BTreeMap::values);
        item.into_iter().chain(properties).chain(self.union_members())
    }

    pub(crate) fn positional(&self) -> Option<&[&'description str]> { if let Some(Annotation::Builder(positional)) = &self.annotation { Some(positional) } else { None } }

    pub(crate) fn tagged_record(&self) -> Option<(&'description str, &Self)> {
        let (&tag, payload) = self.schema_type.record().filter(|_| self.positional().is_some())?.iter().exactly_one().ok()?;
        Some((tag, payload))
    }
}

impl<'description> TryFrom<Keywords<'description>> for SchemaNode<'description> {
    type Error = &'static str;

    fn try_from(keywords: Keywords<'description>) -> Result<Self, Self::Error> {
        let Keywords { description, annotation, r#type, reference, r#const, r#enum, any_of, all_of, items, min_items, properties, pattern_properties, additional_properties, required } = keywords;
        let stated = [
            reference.map(reference_name).map(SchemaType::Reference),
            properties.map(|fields| SchemaType::Record(required_fields(fields, &required).map(|(name, node, required)| (name, Self { required, ..node })).collect())),
            any_of.map(SchemaType::Union),
            items.map(|item| SchemaType::List { item, non_empty: min_items > 0 }),
            r#const.map(SchemaType::Literal),
            r#enum.map(|words| SchemaType::Union(words.into_iter().map(SchemaType::Literal).map(Self::new).collect())),
        ];
        let maps = pattern_properties.into_values().chain(additional_properties).map(|item| SchemaType::Map(Box::new(item)));
        let plain = r#type.and_then(SchemaType::primitive);
        let shape = stated.into_iter().flatten().chain(maps).at_most_one().ok().filter(|_| all_of.is_none()).and_then(|shape| shape.or(plain));
        Ok(Self { description, annotation, ..Self::new(shape.ok_or("states no type or more than one. A flattened enum or map needs a field of its own")?) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum SchemaType<'description> {
    String,
    Integer,
    Number,
    Boolean,
    Literal(&'description str),
    List { item: Box<SchemaNode<'description>>, non_empty: bool },
    Map(Box<SchemaNode<'description>>),
    Record(BTreeMap<&'description str, SchemaNode<'description>>),
    Union(Vec<SchemaNode<'description>>),
    Reference(&'description str),
    Handle(String),
    Identifier(&'description str),
}

impl<'description> SchemaType<'description> {
    pub(crate) fn primitive(name: &str) -> Option<Self> {
        match name {
            "string" => Some(Self::String),
            "integer" => Some(Self::Integer),
            "number" => Some(Self::Number),
            "boolean" => Some(Self::Boolean),
            "object" => Some(Self::Record(BTreeMap::new())),
            _ => None,
        }
    }

    pub(crate) const fn reference(&self) -> Option<&'description str> { if let Self::Reference(name) = self { Some(name) } else { None } }

    pub(crate) const fn record(&self) -> Option<&BTreeMap<&'description str, SchemaNode<'description>>> { if let Self::Record(fields) = self { Some(fields) } else { None } }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", expecting = "a schema that states one type")]
struct Keywords<'description> {
    description: Option<&'description str>,
    #[serde(rename = "x-builder")]
    annotation: Option<Annotation<'description>>,
    r#type: Option<&'description str>,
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
    #[serde(deserialize_with = "deserialize_additional_properties")]
    additional_properties: Option<SchemaNode<'description>>,
    required: BTreeSet<&'description str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reference_name(reference: &str) -> &str { reference.strip_prefix("#/$defs/").unwrap_or(reference) }

pub(crate) fn required_fields<'schema, T>(fields: impl IntoIterator<Item = (&'schema str, T)>, required: &BTreeSet<&str>) -> impl Iterator<Item = (&'schema str, T, bool)> {
    fields.into_iter().map(move |(name, schema)| (name, schema, required.contains(name)))
}

pub(crate) fn reference_key(name: &str) -> Cow<'_, str> {
    let decoded = percent_decode_str(name).decode_utf8_lossy();
    if decoded.contains('~') { Cow::Owned(decoded.replace("~1", "/").replace("~0", "~")) } else { decoded }
}

fn deserialize_additional_properties<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<SchemaNode<'de>>, D::Error> {
    UntaggedEnumVisitor::new()
        .bool(|is_open| if is_open { Err(Error::custom("admits fields of any value, which no type states")) } else { Ok(None) })
        .map(|schema| schema.deserialize().map(Some))
        .deserialize(deserializer)
}
