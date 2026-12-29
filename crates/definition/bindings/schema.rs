use std::collections::{BTreeMap, BTreeSet};

use heck::ToUpperCamelCase;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TypeName {
    Array,
    Boolean,
    Integer,
    Null,
    Number,
    Object,
    String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AdditionalProperties<Node> {
    Open,
    Closed,
    Each(Box<Node>),
}

impl<'de, Node: Deserialize<'de>> Deserialize<'de> for AdditionalProperties<Node> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new().bool(|is_open| Ok(if is_open { Self::Open } else { Self::Closed })).map(|schema| schema.deserialize().map(Self::Each)).deserialize(deserializer)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", expecting = "a JSON Schema object", bound(deserialize = "Node: Deserialize<'de>"))]
pub(crate) struct Keywords<'schema, Node> {
    pub(crate) title: Option<&'schema str>,
    pub(crate) description: Option<&'schema str>,
    #[serde(default, rename = "$ref", deserialize_with = "definition_name")]
    pub(crate) reference: Option<&'schema str>,

    // --- [VALUES]
    #[serde(default, rename = "type", deserialize_with = "type_names")]
    pub(crate) types: Vec<TypeName>,
    pub(crate) format: Option<&'schema str>,
    #[serde(rename = "const")]
    pub(crate) constant: Option<Value>,
    #[serde(rename = "enum")]
    pub(crate) words: Option<Vec<Value>>,
    pub(crate) default: Option<Value>,

    // --- [COMPOSITION]
    #[serde(default, rename = "anyOf", alias = "oneOf")]
    pub(crate) alternatives: Vec<Node>,
    #[serde(default, rename = "allOf")]
    pub(crate) parts: Vec<Node>,

    // --- [ARRAYS]
    pub(crate) items: Option<Box<Node>>,
    pub(crate) prefix_items: Option<Vec<Node>>,
    #[serde(default)]
    pub(crate) min_items: u64,

    // --- [OBJECTS]
    pub(crate) properties: Option<BTreeMap<&'schema str, Node>>,
    #[serde(default)]
    pub(crate) pattern_properties: BTreeMap<&'schema str, Node>,
    pub(crate) additional_properties: Option<AdditionalProperties<Node>>,
    #[serde(default)]
    pub(crate) required: BTreeSet<&'schema str>,

    // --- [EXTENSIONS]
    #[serde(rename = "x-builder")]
    pub(crate) annotation: Option<Annotation<'schema>>,
    #[serde(rename = "x-result")]
    pub(crate) family: Option<&'schema str>,
    #[serde(default, rename = "x-operation-output")]
    pub(crate) is_operation_output: bool,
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
