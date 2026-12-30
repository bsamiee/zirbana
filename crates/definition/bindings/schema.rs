use core::mem::take;
use std::borrow::Cow;
use std::collections::BTreeMap;

use heck::ToUpperCamelCase;
use itertools::Itertools;
use percent_encoding::percent_decode_str;
use serde::de::IntoDeserializer;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use serde_untagged::UntaggedEnumVisitor;
use zirbana::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{at}` {reason}")]
pub struct DeclarationError {
    pub at: String,
    pub reason: String,
}

impl DeclarationError {
    pub(crate) fn new(at: &str, reason: String) -> Self { Self { at: at.to_owned(), reason } }
}

// --- [KEYWORDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TypeName {
    Array,
    Boolean,
    Integer,
    Null,
    Number,
    Object,
    String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", expecting = "a JSON Schema object")]
struct Keywords<'schema> {
    title: Option<&'schema str>,
    description: Option<&'schema str>,
    #[serde(default, rename = "$ref", deserialize_with = "definition_name")]
    reference: Option<&'schema str>,

    // --- [VALUES]
    #[serde(default, rename = "type", deserialize_with = "type_names")]
    types: Vec<TypeName>,
    format: Option<&'schema str>,
    #[serde(rename = "const")]
    constant: Option<Value>,
    #[serde(default, rename = "enum")]
    words: Vec<Value>,
    default: Option<Value>,

    // --- [COMPOSITION]
    #[serde(default, rename = "anyOf", alias = "oneOf")]
    alternatives: Vec<Node<'schema>>,
    #[serde(default, rename = "allOf")]
    parts: Vec<Node<'schema>>,

    // --- [ARRAYS]
    items: Option<Box<Node<'schema>>>,
    prefix_items: Option<Vec<Node<'schema>>>,
    #[serde(default)]
    min_items: u64,

    // --- [OBJECTS]
    properties: Option<BTreeMap<&'schema str, Node<'schema>>>,
    #[serde(default)]
    pattern_properties: BTreeMap<&'schema str, Node<'schema>>,
    additional_properties: Option<Box<Node<'schema>>>,
    #[serde(default)]
    required: Vec<&'schema str>,

    // --- [EXTENSIONS]
    #[serde(rename = "x-builder")]
    annotation: Option<Annotation<'schema>>,
    #[serde(rename = "x-result")]
    family: Option<&'schema str>,
    #[serde(default, rename = "x-operation-output")]
    is_operation_output: bool,
}

// --- [NODES]

#[derive(Debug, Clone)]
pub(crate) struct Node<'schema> {
    pub(crate) title: Option<&'schema str>,
    pub(crate) description: Option<&'schema str>,
    pub(crate) annotation: Option<Annotation<'schema>>,
    pub(crate) family: Option<&'schema str>,
    pub(crate) required: bool,
    pub(crate) nullable: bool,
    pub(crate) has_default: bool,
    pub(crate) shape: Shape<'schema>,
}

#[derive(Debug, Clone)]
pub(crate) enum Shape<'schema> {
    Any,
    Never,
    Parameter,
    Null,
    Boolean,
    Integer(Width),
    Number,
    Text,
    Uuid,
    Microseconds,
    Literal(Value),
    Words(Vec<Word<'schema>>),
    Reference(&'schema str),
    List { item: Box<Node<'schema>>, non_empty: bool },
    Tuple(Vec<Node<'schema>>),
    Map(Box<Node<'schema>>),
    Record(Members<'schema>),
    Union { base: Option<Members<'schema>>, cases: Vec<Node<'schema>> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Width {
    pub(crate) unsigned: bool,
    pub(crate) wide: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Word<'schema> {
    pub(crate) text: String,
    pub(crate) description: Option<&'schema str>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Members<'schema> {
    pub(crate) fields: BTreeMap<&'schema str, Node<'schema>>,
    pub(crate) rest: Option<Box<Node<'schema>>>,
    required: Vec<&'schema str>,
    parts: Vec<Node<'schema>>,
}

impl<'schema> Members<'schema> {
    pub(crate) const fn is_flattened(&self) -> bool { self.rest.is_some() || !self.parts.is_empty() }

    pub(crate) fn ordered(&self) -> impl Iterator<Item = (&'schema str, &Node<'schema>)> {
        let required = self.required.iter().filter_map(|key| self.fields.get_key_value(key));
        required.chain(self.fields.iter().filter(|(_, field)| !field.required)).map(|(&key, field)| (key, field))
    }
}

impl<'schema> Shape<'schema> {
    pub(crate) const fn members(&self) -> Option<&Members<'schema>> {
        match self {
            Self::Record(members) | Self::Union { base: Some(members), .. } => Some(members),
            _ => None,
        }
    }

    pub(crate) const fn fields(&self) -> Option<&BTreeMap<&'schema str, Node<'schema>>> { if let Self::Record(members) = self { Some(&members.fields) } else { None } }

    pub(crate) const fn reference(&self) -> Option<&'schema str> { if let Self::Reference(name) = self { Some(name) } else { None } }

    pub(crate) fn cases(&self) -> &[Node<'schema>] { if let Self::Union { cases, .. } = self { cases } else { &[] } }

    fn of_text(format: Option<&str>) -> Self {
        match format {
            Some("uuid") => Self::Uuid,
            Some("microseconds") => Self::Microseconds,
            _ => Self::Text,
        }
    }

    fn of_integer(format: Option<&str>) -> Self {
        let format = format.unwrap_or_default();
        Self::Integer(Width { unsigned: format.starts_with("uint"), wide: !matches!(format.trim_start_matches('u'), "int8" | "int16" | "int32") })
    }
}

impl<'schema> Node<'schema> {
    pub(crate) fn label(&self) -> String {
        let fields = self.shape.members().map(|members| &members.fields).into_iter().flatten();
        let tag = fields.clone().find_map(|(_, field)| if let Shape::Literal(Value::String(word)) = &field.shape { Some(word.as_str()) } else { None });
        let required = || fields.clone().filter(|(_, field)| field.required).map(|(&key, _)| key).collect::<Vec<_>>();
        match (self.title.or(tag), &self.shape) {
            (Some(word), _) => suffixed("", [word]),
            (None, Shape::Record(_) | Shape::Union { base: Some(_), .. }) => match fields.clone().exactly_one() {
                Ok((only, _)) => suffixed("", [only]),
                Err(_) => suffixed("", required()),
            },
            (None, Shape::Words(words)) => words.iter().exactly_one().map_or_else(|_| "Name".to_owned(), |word| suffixed("", [&word.text])),
            (None, _) => String::new(),
        }
    }

    pub(crate) fn case_name(&self, choice: &str) -> String { if matches!(self.shape, Shape::List { .. }) { format!("{choice}Item") } else { format!("{choice}{}", self.label()) } }

    pub(crate) fn children(&self) -> Vec<(&'schema str, &Self)> {
        match &self.shape {
            Shape::List { item, .. } | Shape::Map(item) => vec![("", item)],
            Shape::Tuple(items) => items.iter().map(|item| ("", item)).collect(),
            Shape::Record(members) => members.fields.iter().map(|(&key, field)| (key, field)).collect(),
            Shape::Union { cases, .. } => cases.iter().map(|case| ("", case)).collect(),
            _ => Vec::new(),
        }
    }

    fn cases(self) -> Vec<Self> {
        match self {
            Self { title: None, description: None, annotation: None, family: None, nullable, shape: Shape::Union { base: None, cases }, .. } =>
                cases.into_iter().chain(nullable.then(|| Self::from(Shape::Null))).collect(),
            case => vec![case],
        }
    }

    fn words(&self) -> Option<Vec<Word<'schema>>> {
        match &self.shape {
            Shape::Words(words) => Some(words.clone()),
            Shape::Literal(Value::String(text)) => Some(vec![Word { text: text.clone(), description: self.description }]),
            _ => None,
        }
    }
}

impl<'schema> From<Shape<'schema>> for Node<'schema> {
    fn from(shape: Shape<'schema>) -> Self { Self { title: None, description: None, annotation: None, family: None, required: false, nullable: false, has_default: false, shape } }
}

impl<'schema> From<Keywords<'schema>> for Node<'schema> {
    fn from(keywords: Keywords<'schema>) -> Self {
        let Keywords {
            title,
            description,
            reference,
            types,
            format,
            constant,
            words,
            default,
            alternatives,
            parts,
            items,
            prefix_items,
            min_items,
            properties,
            pattern_properties,
            additional_properties,
            required,
            annotation,
            family,
            is_operation_output,
        } = keywords;
        let (nulls, cases): (Vec<_>, Vec<_>) = alternatives.into_iter().flat_map(Self::cases).partition(|case| matches!(case.shape, Shape::Null));
        let admits_null = types.len() > 1 && types.contains(&TypeName::Null) || words.iter().any(Value::is_null);
        let nullable = admits_null || !nulls.is_empty() || cases.iter().any(|case| case.nullable);
        let mut cases = cases.into_iter().map(|case| Self { nullable: false, ..case }).collect::<Vec<_>>();

        let listed = words.iter().filter(|word| !word.is_null()).map(|word| Some(Word { text: word.as_str()?.to_owned(), description: None }));
        let listed = listed.collect::<Option<Vec<_>>>().filter(|words| !words.is_empty());
        let rest = pattern_properties.into_values().next().map(Box::new).or(additional_properties).filter(|rest| !matches!(rest.shape, Shape::Never));
        let is_composed = properties.is_some() || !parts.is_empty() || reference.is_some() && cases.len() > 1;
        let (base, rest) = if is_composed {
            let fields = properties.into_iter().flatten().map(|(name, field)| (name, Self { required: required.contains(&name), ..field })).collect();
            let parts = parts.into_iter().chain(reference.map(|target| Self::from(Shape::Reference(target)))).collect();
            (Some(Members { fields, rest, required, parts }), None)
        } else {
            (None, rest)
        };
        let referred = reference.filter(|_| base.is_none()).map(Shape::Reference);
        let composed = match (cases.len(), base) {
            (0, base) => base.map(Shape::Record),
            (1, None) if !matches!(cases.as_slice(), [Self { annotation: Some(Annotation::Builder(_)), .. }]) => None,
            (_, None) if let Some(words) = cases.iter().map(Self::words).collect::<Option<Vec<_>>>() => Some(Shape::Words(words.concat())),
            (_, base) => Some(Shape::Union { base, cases: take(&mut cases) }),
        };
        let stated = types.iter().filter(|name| **name != TypeName::Null).collect::<Vec<_>>();
        let is_list = items.is_some() || prefix_items.is_some();
        let list = || prefix_items.map_or_else(|| Shape::List { item: items.unwrap_or_else(|| Box::new(Self::from(Shape::Any))), non_empty: min_items > 0 }, Shape::Tuple);
        let primitive = match stated.as_slice() {
            [] if is_list => Some(list()),
            [] | [TypeName::Null, ..] => types.first().map(|_| Shape::Null),
            [TypeName::Boolean] => Some(Shape::Boolean),
            [TypeName::Integer] => Some(Shape::of_integer(format)),
            [TypeName::Number] => Some(Shape::Number),
            [TypeName::String] => Some(Shape::of_text(format)),
            [TypeName::Array] => Some(list()),
            [TypeName::Object] => Some(rest.map_or_else(|| Shape::Record(Members::default()), Shape::Map)),
            [_, _, ..] => Some(Shape::Any),
        };
        let literal = constant.map(|value| if value.is_null() { Shape::Null } else { Shape::Literal(value) });
        let shape = is_operation_output.then_some(Shape::Parameter).or(literal).or(listed.map(Shape::Words)).or(composed).or(referred).or(primitive);
        let own = Self { title, description, annotation, family, nullable, has_default: default.is_some(), ..Self::from(Shape::Any) };
        match (shape, cases.pop()) {
            (Some(shape), _) => Self { shape, ..own },
            (None, Some(only)) => Self { description: description.or(only.description), annotation: own.annotation.or(only.annotation), family: family.or(only.family), shape: only.shape, ..own },
            (None, None) => own,
        }
    }
}

impl<'de: 'schema, 'schema> Deserialize<'de> for Node<'schema> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .bool(|admits_any| Ok(Self::from(if admits_any { Shape::Any } else { Shape::Never })))
            .map(|keywords| keywords.deserialize::<Keywords<'schema>>().map(Self::from))
            .deserialize(deserializer)
    }
}

// --- [DEFINITIONS]

#[derive(Debug, Default, Deserialize)]
#[serde(transparent)]
pub(crate) struct Definitions<'schema>(#[serde(borrow)] pub(crate) BTreeMap<&'schema str, Node<'schema>>);

impl<'schema> Definitions<'schema> {
    pub(crate) fn get(&self, reference: &str) -> Option<(&'schema str, &Node<'schema>)> {
        let decoded = percent_decode_str(reference).decode_utf8_lossy();
        let name = if decoded.contains('~') { Cow::Owned(decoded.replace("~1", "/").replace("~0", "~")) } else { decoded };
        self.0.get_key_value(name.as_ref()).map(|(&name, node)| (name, node))
    }

    pub(crate) fn resolve<'node>(&'node self, node: &'node Node<'schema>) -> &'node Node<'schema> { node.shape.reference().and_then(|name| self.get(name)).map_or(node, |(_, target)| target) }

    pub(crate) fn fields<'node>(&'node self, parts: impl IntoIterator<Item = &'node Members<'schema>>) -> Vec<(&'schema str, &'node Node<'schema>, bool)> {
        let members = parts.into_iter().flat_map(|part| self.inherited(part)).collect::<Vec<_>>();
        let mut fields = members.iter().flat_map(|part| &part.fields).map(|(&key, field)| (key, field)).collect::<BTreeMap<_, _>>();
        let required = members.iter().flat_map(|part| part.required.iter().copied()).unique().filter_map(|key| fields.remove(key).map(|field| (key, field, true))).collect::<Vec<_>>();
        required.into_iter().chain(fields.into_iter().map(|(key, field)| (key, field, false))).collect()
    }

    fn inherited<'node>(&'node self, members: &'node Members<'schema>) -> Vec<&'node Members<'schema>> {
        let parts = members.parts.iter().filter_map(|part| self.resolve(part).shape.members());
        parts.flat_map(|part| self.inherited(part)).chain([members]).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn decode<'schema, T: Deserialize<'schema>>(schema: impl Deserializer<'schema>) -> Result<T, DeclarationError> {
    serde_path_to_error::deserialize(schema).map_err(|source| DeclarationError::new(&source.path().to_string(), source.inner().to_string()))
}

pub(crate) fn suffixed(name: &str, words: impl IntoIterator<Item: AsRef<str>>) -> String {
    core::iter::once(name.to_owned()).chain(words.into_iter().map(|word| word.as_ref().to_upper_camel_case())).collect()
}

fn definition_name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<&'de str>, D::Error> {
    <&str>::deserialize(deserializer).map(|reference| Some(reference.strip_prefix("#/$defs/").unwrap_or(reference)))
}

#[expect(clippy::redundant_closure_for_method_calls, reason = "The method is bound to one lifetime of the access, and the visitor passes any")]
fn type_names<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<TypeName>, D::Error> {
    UntaggedEnumVisitor::new().string(|name| TypeName::deserialize(name.into_deserializer()).map(|name| vec![name])).seq(|names| names.deserialize()).deserialize(deserializer)
}
