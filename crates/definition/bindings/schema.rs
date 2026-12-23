use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde::de::value::{MapAccessDeserializer, MapDeserializer};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_with::{OneOrMany, serde_as};
use validated::Validated;
use zirbana::schema::Annotation;

use crate::errors::{DeclarationError, SchemaFault};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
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

#[derive(Debug, Deserialize)]
#[serde(try_from = "Keywords<'description>")]
pub(crate) struct Root<'description> {
    pub(crate) title: &'description str,
    pub(crate) shapes: BTreeMap<&'description str, SchemaNode<'description>>,
    pub(crate) node: SchemaNode<'description>,
}

impl<'description> Root<'description> {
    pub(super) fn read(schema: &'description schemars::Schema) -> Result<Self, nonempty_collections::NEVec<DeclarationError>> {
        let failed = |source| DeclarationError::Shape { definition: None, source };
        let Some((entries, definitions)) = schema.as_object().and_then(|entries| entries.get("$defs").and_then(serde_json::Value::as_object).map(|definitions| (entries, definitions))) else {
            return serde_path_to_error::deserialize(schema.as_value()).map_err(failed).map_err(Into::into);
        };
        let definitions = definitions
            .iter()
            .map(|(name, value)| serde_path_to_error::deserialize(value).map(|value| (name.as_str(), value)).map_err(|source| DeclarationError::Shape { definition: Some(name.clone()), source }))
            .collect::<Validated<BTreeMap<_, _>, _>>();
        let entries = entries.iter().filter(|(key, _)| key.as_str() != "$defs").map(|(key, value)| (key.as_str(), value));
        let root = serde_path_to_error::deserialize(MapDeserializer::new(entries)).map_err(failed);
        Validated::from(root).map2(definitions, |root: Self, shapes| Self { shapes, ..root }).ok()
    }
}

impl<'description> TryFrom<Keywords<'description>> for Root<'description> {
    type Error = SchemaFault;

    fn try_from(value: Keywords<'description>) -> Result<Self, SchemaFault> {
        let (title, shapes) = (value.title.ok_or(SchemaFault::Title)?, value.shapes.unwrap_or_default());
        Ok(Self { title, shapes, node: SchemaNode::try_from(Keywords { title: None, shapes: None, ..value })? })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "Keywords<'description>")]
pub(crate) struct SchemaNode<'description> {
    pub(crate) doc: Option<&'description str>,
    pub(crate) role: Option<Annotation<'description>>,
    pub(crate) shape: SchemaType<'description>,
    pub(crate) exclusive: Vec<BTreeSet<&'description str>>,
    pub(crate) dependencies: BTreeMap<&'description str, Vec<&'description str>>,
    pub(crate) key: Option<usize>,
}

impl PartialEq for SchemaNode<'_> {
    fn eq(&self, other: &Self) -> bool { self.doc == other.doc && self.role == other.role && self.shape == other.shape && self.exclusive == other.exclusive && self.dependencies == other.dependencies }
}

impl Eq for SchemaNode<'_> {}

impl SchemaNode<'_> {
    fn annotated(self, member: Self) -> Result<Self, SchemaFault> {
        let Self { doc, role, shape: _, mut exclusive, mut dependencies, key: _ } = self;
        let Self { doc: other_doc, role: other_role, shape, exclusive: more, dependencies: also, key: _ } = member;
        (!matches!((&role, &other_role), (Some(left), Some(right)) if left != right)).then_some(()).ok_or(SchemaFault::Intersection)?;
        for fields in more {
            if !exclusive.contains(&fields) {
                exclusive.push(fields);
            }
        }
        for (field, needed) in also {
            let held = dependencies.entry(field).or_default();
            held.extend(needed);
            held.sort_unstable();
            held.dedup();
        }
        Ok(Self { doc: doc.or(other_doc), role: role.or(other_role), shape, exclusive, dependencies, key: None })
    }

    fn intersection(self, other: Self) -> Result<Self, SchemaFault> {
        let shape = match (&self.shape, other.shape) {
            (SchemaType::Named { name, required }, SchemaType::Named { name: other, required: also }) if *name == other =>
                SchemaType::Named { name, required: required.union(&also).copied().collect() },
            (shape, other) if *shape == other => other,
            _ => return Err(SchemaFault::Intersection),
        };
        self.annotated(Self { shape, ..other })
    }

    pub(super) fn number_keys(&mut self, next: &mut usize) {
        if matches!(self.role, Some(Annotation::Key { .. })) {
            self.key = Some(*next);
            *next += 1;
        }
        match &mut self.shape {
            SchemaType::List { item, .. } | SchemaType::Map(item) => item.number_keys(next),
            SchemaType::Record(fields) => fields.values_mut().for_each(|field| field.node.number_keys(next)),
            SchemaType::Union(members) => members.iter_mut().for_each(|member| member.number_keys(next)),
            _ => {}
        }
    }

    pub(crate) fn members(&self) -> &[Self] {
        match &self.shape {
            SchemaType::Union(members) => members,
            SchemaType::Null
            | SchemaType::String
            | SchemaType::Integer
            | SchemaType::Number
            | SchemaType::Boolean
            | SchemaType::Word(_)
            | SchemaType::List { item: _, non_empty: _ }
            | SchemaType::Map(_)
            | SchemaType::Record(_)
            | SchemaType::Named { name: _, required: _ } => &[],
        }
    }
}

impl<'description> TryFrom<Keywords<'description>> for SchemaNode<'description> {
    type Error = SchemaFault;

    fn try_from(
        Keywords { doc, role, mut types, word, words, reference, variants, all, items, min_items, properties, patterns, required, additional, title: _, shapes, mut dependent_required, not, .. }: Keywords<
            'description,
        >,
    ) -> Result<Self, SchemaFault> {
        let joined = |members: Vec<Self>| match <[_; 1]>::try_from(members) {
            Ok([Self { role: None, shape, exclusive, dependencies, doc: None, key: _ }]) if exclusive.is_empty() && dependencies.is_empty() => Ok(shape),
            Ok(members) => Ok(SchemaType::Union(members.into())),
            Err(members) if members.is_empty() => Err(SchemaFault::Empty),
            Err(members) => Ok(SchemaType::Union(members)),
        };
        let null = |member: &Self| matches!(member.shape, SchemaType::Null) && member.role.is_none() && member.exclusive.is_empty() && member.dependencies.is_empty();
        let unkind = matches!(&role, Some(Annotation::Kind { word: kind, part: _ })
            if kind.is_empty() || kind.contains(|letter: char| !matches!(letter, 'a'..='z' | '0'..='9' | '.' | '_' | '-')));
        let record_like = properties.is_some() || reference.is_some() || all.is_some() || variants.is_some();
        let stray = (!required.is_empty() && properties.as_ref().map_or(reference.is_none(), |held| !required.iter().all(|&name| held.contains_key(name))))
            || ((!dependent_required.is_empty() || not.is_some()) && !record_like)
            || shapes.is_some();
        let mut texts = iter::chain(word, words.iter().flatten().copied()).chain(properties.iter().flat_map(BTreeMap::keys).copied());
        (!unkind && !texts.any(|text| text.contains(char::is_control))).ok_or(SchemaFault::Spelling)?;
        (!stray).ok_or(SchemaFault::Placement)?;
        dependent_required.values_mut().for_each(|needed| {
            needed.sort_unstable();
            needed.dedup();
        });
        let exclusive = not
            .map(|not| {
                let fields = not.required.into_iter().collect::<BTreeSet<_>>();
                (fields.len() >= 2).then_some(fields).ok_or(SchemaFault::Exclusive)
            })
            .transpose()?
            .into_iter()
            .collect();
        let outer = Self { doc, role, shape: SchemaType::Null, exclusive, dependencies: dependent_required, key: None };
        if let Some(all) = all {
            let incompatible = reference.is_some()
                || word.is_some()
                || words.is_some()
                || variants.is_some()
                || !types.is_empty()
                || items.is_some()
                || min_items != 0
                || properties.is_some()
                || patterns.is_some()
                || additional.is_some()
                || !required.is_empty();
            (!incompatible).then_some(()).ok_or(SchemaFault::Intersection)?;
            let mut members = all.into_iter();
            let first = members.next().ok_or(SchemaFault::Intersection)?;
            return outer.annotated(members.try_fold(first, Self::intersection)?);
        }
        let nullable = types.iter().any(|json| matches!(json, Json::Null));
        types.retain(|json| !matches!(json, Json::Null));
        let only_null = nullable && types.is_empty();
        let wrapped = nullable && !types.is_empty();
        let patterned = patterns.map(|patterns| <[_; 1]>::try_from(patterns.into_values().collect::<Vec<_>>()));
        let bare = |shape| Self { doc: None, role: None, shape, exclusive: Vec::new(), dependencies: BTreeMap::new(), key: None };
        let field = |(name, node): (&'description str, Self)| {
            let required = required.contains(name);
            let (node, optional) = match node.shape {
                SchemaType::Union(members) if members.iter().any(null) => {
                    let present = members.into_iter().filter(|member| !null(member)).collect::<Vec<_>>();
                    let node = match <[_; 1]>::try_from(present) {
                        Ok([member]) => Self { shape: SchemaType::Null, ..node }.annotated(member)?,
                        Err(remaining) if remaining.is_empty() => return Ok((name, Field { required, nullable: false, node: Self { shape: SchemaType::Null, ..node } })),
                        Err(remaining) => Self { shape: joined(remaining)?, ..node },
                    };
                    (node, true)
                }
                _ => (node, false),
            };
            Ok((name, Field { required, nullable: optional, node }))
        };
        let object = properties.is_some() || patterned.is_some() || additional.is_some();
        let shape = match (reference, word, words, variants, &types, items) {
            (Some(reference), None, None, None, [], None) if !object && !nullable && min_items == 0 =>
                reference.strip_prefix("#/$defs/").filter(|name| !name.is_empty() && !name.contains('/')).map(|name| SchemaType::Named { name, required }).ok_or(SchemaFault::Reference),
            (None, Some(word), None, None, [] | [Json::String], None) if !object && !only_null && min_items == 0 => Ok(SchemaType::Word(word)),
            (None, None, Some(words), None, [] | [Json::String], None) if !words.is_empty() && !object && !only_null && min_items == 0 =>
                Ok(SchemaType::Union(words.into_iter().map(SchemaType::Word).map(bare).collect())),
            (None, None, None, Some(variants), [], None) if !object && !nullable && min_items == 0 => joined(variants),
            (None, None, None, None, [], None) if nullable && !object && min_items == 0 => Ok(SchemaType::Null),
            (None, None, None, None, [Json::String], None) if !object && min_items == 0 => Ok(SchemaType::String),
            (None, None, None, None, [Json::Integer], None) if !object && min_items == 0 => Ok(SchemaType::Integer),
            (None, None, None, None, [Json::Number], None) if !object && min_items == 0 => Ok(SchemaType::Number),
            (None, None, None, None, [Json::Boolean], None) if !object && min_items == 0 => Ok(SchemaType::Boolean),
            (None, None, None, None, [Json::Array], Some(item)) if !object => Ok(SchemaType::List { item, non_empty: min_items > 0 }),
            (None, None, None, None, [Json::Object], None) if min_items == 0 => match (properties, patterned, additional) {
                (Some(properties), None, None | Some(Additional::Closed(false))) => properties.into_iter().map(field).collect::<Result<_, _>>().map(SchemaType::Record),
                (None, Some(Ok([item])), Some(Additional::Closed(false))) => Ok(SchemaType::Map(Box::new(item))),
                (None, None, Some(Additional::Each(item))) => Ok(SchemaType::Map(item)),
                _ => Err(SchemaFault::Object),
            },
            _ => Err(SchemaFault::Shape),
        }?;
        Ok(Self { shape: if wrapped { SchemaType::Union(vec![bare(shape), bare(SchemaType::Null)]) } else { shape }, ..outer })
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
    pub(crate) fn item(&self) -> Option<&SchemaNode<'description>> {
        match self {
            Self::List { item, non_empty: _ } => Some(item),
            Self::Null | Self::String | Self::Integer | Self::Number | Self::Boolean | Self::Word(_) | Self::Map(_) | Self::Record(_) | Self::Union(_) | Self::Named { name: _, required: _ } => None,
        }
    }

    pub(crate) fn map_value(&self) -> Option<&SchemaNode<'description>> {
        match self {
            Self::Map(item) => Some(item),
            _ => None,
        }
    }

    pub(crate) const fn named(&self) -> Option<(&'description str, &BTreeSet<&'description str>)> {
        match self {
            Self::Named { name, required } => Some((name, required)),
            Self::Null | Self::String | Self::Integer | Self::Number | Self::Boolean | Self::Word(_) | Self::List { item: _, non_empty: _ } | Self::Map(_) | Self::Record(_) | Self::Union(_) => None,
        }
    }

    pub(crate) const fn record(&self) -> Option<&BTreeMap<&'description str, Field<'description>>> {
        match self {
            Self::Record(fields) => Some(fields),
            Self::Null
            | Self::String
            | Self::Integer
            | Self::Number
            | Self::Boolean
            | Self::Word(_)
            | Self::List { item: _, non_empty: _ }
            | Self::Map(_)
            | Self::Union(_)
            | Self::Named { name: _, required: _ } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field<'description> {
    pub(crate) required: bool,
    pub(crate) nullable: bool,
    pub(crate) node: SchemaNode<'description>,
}

#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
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
    #[serde(borrow, rename = "allOf")]
    all: Option<Vec<SchemaNode<'description>>>,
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
    #[serde(borrow)]
    title: Option<&'description str>,
    #[serde(borrow, rename = "$defs")]
    shapes: Option<BTreeMap<&'description str, SchemaNode<'description>>>,
    #[serde(rename = "$schema")]
    _schema: Option<IgnoredAny>,
    #[serde(rename = "default")]
    _default: Option<IgnoredAny>,
    #[serde(rename = "examples")]
    _examples: Option<IgnoredAny>,
    #[serde(rename = "format")]
    _format: Option<IgnoredAny>,
    #[serde(rename = "pattern")]
    _pattern: Option<IgnoredAny>,
    #[serde(rename = "minimum")]
    _minimum: Option<IgnoredAny>,
    #[serde(rename = "maximum")]
    _maximum: Option<IgnoredAny>,
    #[serde(rename = "minLength")]
    _min_length: Option<IgnoredAny>,
    #[serde(rename = "maxLength")]
    _max_length: Option<IgnoredAny>,
    #[serde(rename = "minProperties")]
    _min_properties: Option<IgnoredAny>,
    #[serde(rename = "maxProperties")]
    _max_properties: Option<IgnoredAny>,
    #[serde(rename = "uniqueItems")]
    _unique_items: Option<IgnoredAny>,
    #[serde(rename = "maxItems")]
    _max_items: Option<IgnoredAny>,
    #[serde(rename = "exclusiveMinimum")]
    _exclusive_minimum: Option<IgnoredAny>,
    #[serde(rename = "exclusiveMaximum")]
    _exclusive_maximum: Option<IgnoredAny>,
    #[serde(rename = "multipleOf")]
    _multiple_of: Option<IgnoredAny>,
    #[serde(rename = "deprecated")]
    _deprecated: Option<IgnoredAny>,
    #[serde(rename = "readOnly")]
    _read_only: Option<IgnoredAny>,
    #[serde(rename = "writeOnly")]
    _write_only: Option<IgnoredAny>,
    #[serde(borrow, default, rename = "dependentRequired")]
    dependent_required: BTreeMap<&'description str, Vec<&'description str>>,
    #[serde(borrow)]
    not: Option<Forbidden<'description>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Forbidden<'description> {
    #[serde(borrow, default)]
    required: Vec<&'description str>,
}

#[derive(Debug)]
enum Additional<'description> {
    Closed(bool),
    Each(Box<SchemaNode<'description>>),
}

impl<'de: 'description, 'description> Deserialize<'de> for Additional<'description> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Properties<'description>(core::marker::PhantomData<&'description str>);

        impl<'de: 'description, 'description> Visitor<'de> for Properties<'description> {
            type Value = Additional<'description>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("a boolean or a schema for additional properties") }

            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> { Ok(Additional::Closed(value)) }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> { SchemaNode::deserialize(MapAccessDeserializer::new(map)).map(Box::new).map(Additional::Each) }
        }

        deserializer.deserialize_any(Properties(core::marker::PhantomData))
    }
}
