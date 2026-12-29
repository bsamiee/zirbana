use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Deserialize;
use serde_json::Value;
use zirbana::schema::Annotation;

use crate::schema::{AdditionalProperties, Keywords, TypeName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct Document<'schema> {
    pub(super) title: &'schema str,
    #[serde(default, rename = "$defs")]
    pub(super) definitions: BTreeMap<&'schema str, Node<'schema>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "Keywords<'schema, Node<'schema>>")]
pub(super) struct Node<'schema> {
    pub(super) description: Option<&'schema str>,
    pub(super) annotation: Option<Annotation<'schema>>,
    pub(super) required: bool,
    pub(super) shape: Shape<'schema>,
}

impl<'schema> Node<'schema> {
    pub(super) fn positional(&self) -> Option<&[&'schema str]> { if let Some(Annotation::Builder(positional)) = &self.annotation { Some(positional) } else { None } }

    pub(super) fn members(&self) -> &[Self] { if let Shape::Union(members) = &self.shape { members } else { &[] } }

    pub(super) fn tagged(&self) -> Option<(&'schema str, &Self)> {
        let (&tag, payload) = self.shape.fields().filter(|_| self.positional().is_some())?.iter().exactly_one().ok()?;
        Some((tag, payload))
    }

    pub(super) fn children(&self) -> Vec<&Self> {
        match &self.shape {
            Shape::List { item, .. } | Shape::Map(item) => vec![item],
            Shape::Record(fields) => fields.values().collect(),
            Shape::Union(members) => members.iter().collect(),
            Shape::Boolean | Shape::Integer | Shape::Null | Shape::Number | Shape::String | Shape::Literal(_) | Shape::Reference(_) => Vec::new(),
        }
    }
}

impl<'schema> From<Shape<'schema>> for Node<'schema> {
    fn from(shape: Shape<'schema>) -> Self { Self { description: None, annotation: None, required: false, shape } }
}

impl<'schema> TryFrom<Keywords<'schema, Self>> for Node<'schema> {
    type Error = &'static str;

    fn try_from(keywords: Keywords<'schema, Self>) -> Result<Self, Self::Error> {
        let Keywords { description, reference, types, constant, words, alternatives, parts, items, min_items, properties, pattern_properties, additional_properties, required, annotation, .. } =
            keywords;
        let literal = |value: Value| if let Value::String(text) = value { Ok(Shape::Literal(text)) } else { Err("states a value other than text") };
        let row = match additional_properties {
            Some(AdditionalProperties::Open) => Err("admits fields of any value, which no type states"),
            Some(AdditionalProperties::Each(row)) => Ok(Some(row)),
            Some(AdditionalProperties::Closed) | None => Ok(None),
        }?;
        let words = words.map(|words| words.into_iter().map(|word| literal(word).map(Self::from)).collect::<Result<_, _>>().map(Shape::Union)).transpose()?;
        let declared = [
            reference.map(Shape::Reference),
            constant.map(literal).transpose()?,
            words,
            (!alternatives.is_empty()).then_some(Shape::Union(alternatives)),
            items.map(|item| Shape::List { item, non_empty: min_items > 0 }),
            properties.map(|fields| Shape::Record(fields.into_iter().map(|(name, field)| (name, Self { required: required.contains(name), ..field })).collect())),
        ];
        let maps = pattern_properties.into_values().map(Box::new).chain(row).map(Shape::Map);
        let shape = match (declared.into_iter().flatten().chain(maps).at_most_one(), types.as_slice()) {
            _ if !parts.is_empty() => None,
            (Ok(Some(shape)), [] | [_]) => Some(shape),
            (Ok(None), [TypeName::Boolean]) => Some(Shape::Boolean),
            (Ok(None), [TypeName::Integer]) => Some(Shape::Integer),
            (Ok(None), [TypeName::Null]) => Some(Shape::Null),
            (Ok(None), [TypeName::Number]) => Some(Shape::Number),
            (Ok(None), [TypeName::String]) => Some(Shape::String),
            (Ok(None), [TypeName::Object]) => Some(Shape::Record(BTreeMap::new())),
            _ => None,
        };
        let shape = shape.ok_or("states no type or more than one. A flattened enum or map needs a field of its own")?;
        Ok(Self { description, annotation, ..Self::from(shape) })
    }
}

#[derive(Debug, Clone)]
pub(super) enum Shape<'schema> {
    Boolean,
    Integer,
    Null,
    Number,
    String,
    Literal(String),
    Reference(&'schema str),
    List { item: Box<Node<'schema>>, non_empty: bool },
    Map(Box<Node<'schema>>),
    Record(BTreeMap<&'schema str, Node<'schema>>),
    Union(Vec<Node<'schema>>),
}

impl<'schema> Shape<'schema> {
    pub(super) const fn fields(&self) -> Option<&BTreeMap<&'schema str, Node<'schema>>> { if let Self::Record(fields) = self { Some(fields) } else { None } }

    pub(super) const fn reference(&self) -> Option<&'schema str> { if let Self::Reference(name) = self { Some(name) } else { None } }
}
