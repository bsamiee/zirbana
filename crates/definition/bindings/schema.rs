use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_with::{OneOrMany, serde_as};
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Keywords<'description>")]
pub(crate) struct SchemaNode<'description> {
    pub(crate) doc: Option<&'description str>,
    pub(crate) role: Option<Annotation<'description>>,
    pub(crate) shape: SchemaType<'description>,
    pub(crate) exclusive: Option<BTreeSet<&'description str>>,
    pub(crate) dependencies: BTreeMap<&'description str, BTreeSet<&'description str>>,
    pub(crate) key: Option<usize>,
}

impl<'description> SchemaNode<'description> {
    const fn bare(shape: SchemaType<'description>) -> Self { Self { doc: None, role: None, shape, exclusive: None, dependencies: BTreeMap::new(), key: None } }

    pub(crate) fn members(&self) -> &[Self] {
        match &self.shape {
            SchemaType::Union(members) => members,
            _ => &[],
        }
    }

    fn children(&mut self) -> Vec<&mut Self> {
        match &mut self.shape {
            SchemaType::List { item, .. } | SchemaType::Map(item) => vec![item],
            SchemaType::Record(fields) => fields.values_mut().map(|field| &mut field.node).collect(),
            SchemaType::Union(members) => members.iter_mut().collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn number_keys(&mut self, next: &mut impl Iterator<Item = usize>) {
        self.key = matches!(self.role, Some(Annotation::Key { .. })).then(|| next.next()).flatten();
        self.children().into_iter().for_each(|child| child.number_keys(next));
    }

    pub(crate) fn nested(&self) -> impl Iterator<Item = &Self> {
        let mut pending = vec![self];
        iter::from_fn(move || {
            let node = pending.pop()?;
            match &node.shape {
                SchemaType::Union(members) => pending.extend(members.iter().rev()),
                SchemaType::Record(fields) => pending.extend(fields.values().rev().map(|field| &field.node)),
                SchemaType::List { item, .. } | SchemaType::Map(item) => pending.push(item),
                _ => {}
            }
            Some(node)
        })
    }
}

impl<'description> TryFrom<Keywords<'description>> for SchemaNode<'description> {
    type Error = &'static str;

    fn try_from(
        Keywords { doc, role, mut types, word, words, reference, variants, items, min_items, properties, patterns, required, additional, dependencies, not }: Keywords<'description>,
    ) -> Result<Self, Self::Error> {
        let nullable = types.extract_if(.., |json| matches!(json, Json::Null)).count() > 0;
        let shape = match (reference, properties, variants, items) {
            (Some(reference), ..) => SchemaType::Named { name: reference.strip_prefix("#/$defs/").ok_or("refers to no local definition")?, required },
            (_, Some(properties), ..) => SchemaType::Record(properties.into_iter().map(|(name, node)| (name, Field::new(required.contains(name), node))).collect()),
            (_, _, Some(variants), _) => SchemaType::union(variants),
            (_, _, _, Some(item)) => SchemaType::List { item, non_empty: min_items > 0 },
            _ if matches!(types.as_slice(), [Json::Object]) && patterns.is_none() && matches!(additional, Some(Additional::Allowed(false))) => SchemaType::Record(BTreeMap::new()),
            _ => match (word, words, patterns.into_iter().flat_map(BTreeMap::into_values).next().map(Box::new).or(additional.and_then(Additional::each)), types.as_slice()) {
                (Some(word), ..) => SchemaType::Word(word),
                (_, Some(words), ..) => SchemaType::Union(words.into_iter().map(SchemaType::Word).map(Self::bare).collect()),
                (_, _, Some(item), _) => SchemaType::Map(item),
                (.., [Json::String]) => SchemaType::String,
                (.., [Json::Integer]) => SchemaType::Integer,
                (.., [Json::Number]) => SchemaType::Number,
                (.., [Json::Boolean]) => SchemaType::Boolean,
                (.., []) if nullable => SchemaType::Null,
                _ => return Err("holds a shape no generator reads"),
            },
        };
        let shape = if nullable && shape != SchemaType::Null { SchemaType::Union(vec![Self::bare(shape), Self::bare(SchemaType::Null)]) } else { shape };
        Ok(Self { doc, role, shape, exclusive: not.map(|not| not.required), dependencies, key: None })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchemaType<'description> {
    Null,
    String,
    Integer,
    Number,
    Boolean,
    Word(&'description str),
    List { item: Box<SchemaNode<'description>>, non_empty: bool },
    Map(Box<SchemaNode<'description>>),
    Record(BTreeMap<&'description str, Field<'description>>),
    Union(Vec<SchemaNode<'description>>),
    Named { name: &'description str, required: BTreeSet<&'description str> },
}

impl<'description> SchemaType<'description> {
    fn union(members: Vec<SchemaNode<'description>>) -> Self {
        match <[_; 1]>::try_from(members) {
            Ok([SchemaNode { role: None, doc: None, shape, .. }]) => shape,
            Ok(members) => Self::Union(members.into()),
            Err(members) => Self::Union(members),
        }
    }

    pub(crate) fn map_value(&self) -> Option<&SchemaNode<'description>> {
        match self {
            Self::Map(item) => Some(item),
            _ => None,
        }
    }

    pub(crate) const fn named(&self) -> Option<&'description str> {
        match self {
            Self::Named { name, .. } => Some(name),
            _ => None,
        }
    }

    pub(crate) const fn record(&self) -> Option<&BTreeMap<&'description str, Field<'description>>> {
        match self {
            Self::Record(fields) => Some(fields),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) nullable: bool,
    pub(crate) node: SchemaNode<'description>,
}

impl<'description> Field<'description> {
    fn new(required: bool, node: SchemaNode<'description>) -> Self {
        let absent = |member: &SchemaNode<'_>| matches!(member.shape, SchemaType::Null);
        match node.shape {
            SchemaType::Union(members) if members.iter().any(absent) => {
                let node = match <[_; 1]>::try_from(members.into_iter().filter(|member| !absent(member)).collect::<Vec<_>>()) {
                    Ok([member]) => SchemaNode { doc: node.doc.or(member.doc), role: node.role.or(member.role), ..member },
                    Err(members) => SchemaNode { shape: SchemaType::Union(members), ..node },
                };
                Self { required, nullable: true, node }
            }
            _ => Self { required, nullable: false, node },
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Json {
    Null,
    String,
    Integer,
    Number,
    Boolean,
    Array,
    Object,
}

#[serde_as]
#[derive(Debug, Deserialize)]
struct Keywords<'description> {
    #[serde(borrow, rename = "description")]
    doc: Option<&'description str>,
    #[serde(borrow, rename = "x-builder")]
    role: Option<Annotation<'description>>,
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
    #[serde(borrow, default, rename = "dependentRequired")]
    dependencies: BTreeMap<&'description str, BTreeSet<&'description str>>,
    #[serde(borrow)]
    not: Option<Forbidden<'description>>,
}

#[derive(Debug, Deserialize)]
struct Forbidden<'description> {
    #[serde(borrow, default)]
    required: BTreeSet<&'description str>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Additional<'description> {
    Allowed(bool),
    Each(#[serde(borrow)] Box<SchemaNode<'description>>),
}

impl<'description> Additional<'description> {
    fn each(self) -> Option<Box<SchemaNode<'description>>> {
        match self {
            Self::Allowed(_) => None,
            Self::Each(item) => Some(item),
        }
    }
}
