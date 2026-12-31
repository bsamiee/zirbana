use core::{iter, ops::RangeInclusive, slice};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jsonschema::json::SerdeJson;
use jsonschema::{Draft, ReferencingError, Registry, ValidationError, uri};
use jsonschema_graph::{Node, Position, SchemaGraph};
use percent_encoding::percent_decode_str;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use serde_json::{Map, Number, Value, json};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{DeserializeAs, OneOrMany, Same};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = "json-schema:///message";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DOCUMENTS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "Value")]
#[schemars(
    with = "Map<String, Value>",
    extend("type" = ["object", "boolean"]),
    description = "JSON Schema of a message, as `schemars`, Pydantic, Zod or `JsonSchemaExporter` writes it. Draft 2020-12, with every `$ref` inside the schema itself."
)]
pub struct Message {
    document: Value,
    schemas: BTreeMap<Reference, Subschema>,
}

crate::Rewrite! { Message }

impl Message {
    pub const fn document(&self) -> &Value { &self.document }

    pub const fn schemas(&self) -> &BTreeMap<Reference, Subschema> { &self.schemas }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { self.document.serialize(serializer) }
}

impl TryFrom<Value> for Message {
    type Error = MessageError;

    fn try_from(document: Value) -> Result<Self, Self::Error> {
        let document = if document == Value::Bool(true) { json!({}) } else { document };
        let named = references(&document)?;
        let schemas = named.iter().filter_map(|reference| Some((reference.clone(), reference.schema(&document, &named)?))).collect::<BTreeMap<_, _>>();
        let is_satisfiable = schemas.get(&Reference::default()).is_some_and(|whole| whole.form != Form::Never);
        is_satisfiable.then_some(Self { document, schemas }).ok_or(MessageError::Unsatisfiable)
    }
}

#[expect(clippy::module_name_repetitions, reason = "`Error` alone names no source where readers import it")]
#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    #[error("admits no message. Write the schema as an object, or `true` for any value")]
    Unsatisfiable,
    #[error("states another dialect at `{at}`. Write Draft 2020-12, or leave `$schema` out")]
    Dialect { at: String },
    #[error("is no schema of Draft 2020-12 at `#{at}`: {0}", at = .0.instance_path())]
    Invalid(#[from] Box<ValidationError<'static>>),
    #[error("refers to itself at `{at}` without an object or array in between, so it describes no value")]
    Circular { at: String },
    #[error(transparent)]
    Reference(#[from] ReferencingError),
}

// --- [REFERENCES]

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
#[display("#{}", _0.replace('%', "%25"))]
pub struct Reference(String);

impl Reference {
    pub fn new<'token>(tokens: impl IntoIterator<Item = &'token str>) -> Self { tokens.into_iter().fold(Self::default(), |place, token| place.below(token)) }

    pub fn definition(name: &str) -> Self { Self::new(["$defs", name]) }

    pub fn local(reference: &str) -> Option<Self> {
        let pointer = percent_decode_str(reference.strip_prefix('#')?).decode_utf8().ok()?;
        (pointer.is_empty() || pointer.starts_with('/')).then(|| Self(pointer.into_owned()))
    }

    pub const fn is_whole(&self) -> bool { self.0.is_empty() }

    pub fn is_definition(&self) -> bool { self.0.strip_prefix("/$defs/").is_some_and(|name| !name.contains('/')) }

    pub fn names(&self) -> impl Iterator<Item = String> {
        let mut tokens = self.0.split('/').skip(1).map(|token| token.replace("~1", "/").replace("~0", "~"));
        let names = iter::from_fn(move || {
            let token = tokens.next()?;
            Some(match token.as_str() {
                "$defs" | "definitions" | "properties" => tokens.next(),
                "allOf" | "anyOf" | "oneOf" => tokens.next().and(None),
                "prefixItems" => tokens.next().and_then(|index| Some(format!("item{}", index.parse::<usize>().ok()? + 1))),
                "items" => Some("item".to_owned()),
                "additionalProperties" => Some("value".to_owned()),
                _ => Some(token),
            })
        });
        names.flatten()
    }

    fn below(&self, token: &str) -> Self { Self(format!("{}/{}", self.0, token.replace('~', "~0").replace('/', "~1"))) }

    fn schema(&self, document: &Value, named: &BTreeSet<Self>) -> Option<Subschema> { Some(Subschema::deserialize(self.apart(document.pointer(&self.0)?, named)).unwrap_or_default()) }

    fn apart(&self, value: &Value, named: &BTreeSet<Self>) -> Value {
        let part = |token: &str, inner: &Value| {
            let place = self.below(token);
            if named.contains(&place) { place.referring(inner) } else { place.apart(inner, named) }
        };
        match value {
            Value::Object(fields) => fields.iter().filter(|(key, _)| !self.is_whole() || *key != "$id").map(|(key, field)| (key.clone(), part(key, field))).collect(),
            Value::Array(items) => iter::zip(0_usize.., items).map(|(index, item)| part(&index.to_string(), item)).collect(),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => value.clone(),
        }
    }

    fn referring(&self, schema: &Value) -> Value {
        let annotations = ["default", "deprecated", "description"].into_iter().filter_map(|keyword| Some((keyword, schema.get(keyword)?.clone())));
        annotations.chain([("$ref", self.to_string().into())]).collect()
    }
}

// --- [SCHEMAS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Subschema {
    pub title: Option<String>,
    pub description: Option<String>,
    pub default: Option<Value>,
    pub format: Option<String>,
    pub is_deprecated: bool,
    pub extensions: BTreeMap<String, Value>,
    pub form: Form,
}

impl Subschema {
    pub fn all_of(parts: impl IntoIterator<Item = Self>) -> Self {
        let parts = parts.into_iter().collect_vec();
        let annotated = parts.iter().cloned().reduce(Self::annotated_by).unwrap_or_default();
        Self { form: Form::all_of(parts), ..annotated }
    }

    pub fn annotated_by(self, other: Self) -> Self {
        Self {
            title: self.title.or(other.title),
            description: self.description.or(other.description),
            default: self.default.or(other.default),
            format: self.format.or(other.format),
            is_deprecated: self.is_deprecated || other.is_deprecated,
            extensions: other.extensions.into_iter().chain(self.extensions).collect(),
            form: self.form,
        }
    }

    pub const fn reference(&self) -> Option<&Reference> { if let Form::Reference(reference) = &self.form { Some(reference) } else { None } }

    pub fn references(&self) -> Vec<&Reference> { iter::chain(self.reference(), self.form.parts().into_iter().flat_map(Self::references)).collect() }
}

impl From<Form> for Subschema {
    fn from(form: Form) -> Self { Self { form, ..Self::default() } }
}

impl<'de> Deserialize<'de> for Subschema {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("a schema: an object of keywords, `true` or `false`")
            .bool(|admits| Ok(Self::from(if admits { Form::Any } else { Form::Never })))
            .map(|keywords| keywords.deserialize::<Keywords>().map(Self::from))
            .deserialize(deserializer)
    }
}

impl From<Keywords> for Subschema {
    fn from(keywords: Keywords) -> Self {
        let own = keywords.form();
        let Keywords { id, reference, title, description, default, format, deprecated, not, all_of, any_of, one_of, discriminator, others, .. } = keywords;
        let is_refused = not.is_some_and(|refused| refused == Value::Bool(true) || refused.as_object().is_some_and(Map::is_empty));
        let reference = reference.and_then(|reference| Reference::local(&reference)).map(Form::Reference);
        let tag = discriminator.as_ref().and_then(|discriminator| discriminator.get("propertyName")?.as_str()).map(str::to_owned);
        let unions = [any_of, one_of].into_iter().filter(|members| !members.is_empty()).map(|members| Form::any_of(members, tag.clone()));
        let own = iter::once(own).chain(is_refused.then_some(Form::Never)).chain(reference).chain(unions).map(Self::from);
        let composed = Self::all_of(own.chain(all_of));
        let extensions = others.into_iter().filter(|(keyword, _)| keyword.starts_with("x-")).collect();
        let form = id.map_or_else(|| composed.form.clone(), |_| Form::Any);
        Self { title, description, default, format, is_deprecated: deprecated, extensions, form }.annotated_by(composed)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum Form {
    #[default]
    Any,
    Never,
    Scalar(Scalar),
    Constants(Vec<Value>),
    Object(Object),
    Array {
        items: Box<Subschema>,
        minimum: u64,
    },
    Tuple(Vec<Subschema>),
    AnyOf {
        members: Vec<Subschema>,
        tag: Option<String>,
    },
    AllOf(Vec<Subschema>),
    Reference(Reference),
}

impl Form {
    pub fn constants(values: Vec<Value>) -> Self { if values.is_empty() { Self::Never } else { Self::Constants(values) } }

    pub fn any_of(members: Vec<Subschema>, tag: Option<String>) -> Self {
        let members = members.into_iter().filter(|member| member.form != Self::Never).unique_by(|member| member.form.clone()).collect_vec();
        match <[Subschema; 1]>::try_from(members) {
            Ok([only]) if only.extensions.is_empty() => only.form,
            Ok(only) => Self::AnyOf { members: only.into(), tag },
            Err(members) if members.is_empty() => Self::Never,
            Err(members) if members.iter().any(|member| member.form == Self::Any || matches!(&member.form, Self::Object(object) if object.has_only_demands())) => Self::Any,
            Err(members) => Self::AnyOf { members, tag },
        }
    }

    pub fn all_of(parts: impl IntoIterator<Item = Subschema>) -> Self {
        match <[Subschema; 1]>::try_from(parts.into_iter().filter(|part| part.form != Self::Any).unique_by(|part| part.form.clone()).collect_vec()) {
            Ok([only]) => only.form,
            Err(parts) if parts.is_empty() => Self::Any,
            Err(parts) if parts.iter().any(|part| part.form == Self::Never) => Self::Never,
            Err(parts) => Self::AllOf(parts),
        }
    }

    pub fn types(&self) -> JsonTypeSet {
        match self {
            Self::Any | Self::AnyOf { .. } | Self::AllOf(_) | Self::Reference(_) => JsonTypeSet::all(),
            Self::Never => JsonTypeSet::empty(),
            Self::Scalar(scalar) => JsonType::from(*scalar).into(),
            Self::Constants(values) => values.iter().map(json_type).fold(JsonTypeSet::empty(), JsonTypeSet::insert),
            Self::Object(_) => JsonType::Object.into(),
            Self::Array { .. } | Self::Tuple(_) => JsonType::Array.into(),
        }
    }

    pub fn admits(&self, value: &Value) -> bool {
        match self {
            Self::Constants(values) => values.contains(value),
            form => form.types().contains_value_type::<SerdeJson>(&value),
        }
    }

    pub fn parts(&self) -> Vec<&Subschema> {
        match self {
            Self::Object(Object { properties, names, others, .. }) => properties.values().chain(names.as_deref()).chain([&**others]).collect(),
            Self::Array { items, .. } => vec![items],
            Self::Tuple(parts) | Self::AnyOf { members: parts, .. } | Self::AllOf(parts) => parts.iter().collect(),
            Self::Any | Self::Never | Self::Scalar(_) | Self::Constants(_) | Self::Reference(_) => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Object {
    pub properties: BTreeMap<String, Subschema>,
    pub required: Vec<String>,
    pub names: Option<Box<Subschema>>,
    pub others: Box<Subschema>,
    pub is_typed: bool,
}

impl Object {
    fn has_only_demands(&self) -> bool { !self.is_typed && self.properties.is_empty() && self.names.is_none() && self.others.form == Form::Any }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scalar {
    String,
    Number,
    Integer(Integer),
    Boolean,
    Null,
}

impl From<Scalar> for JsonType {
    fn from(scalar: Scalar) -> Self {
        match scalar {
            Scalar::String => Self::String,
            Scalar::Number => Self::Number,
            Scalar::Integer(_) => Self::Integer,
            Scalar::Boolean => Self::Boolean,
            Scalar::Null => Self::Null,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Integer {
    pub minimum: Option<i128>,
    pub maximum: Option<i128>,
}

impl Integer {
    pub fn is_within(self, range: &RangeInclusive<i128>) -> bool { [self.minimum, self.maximum].iter().all(|bound| bound.is_some_and(|bound| range.contains(&bound))) }

    pub fn is_unsigned(self) -> bool { self.minimum.is_some_and(|minimum| minimum >= 0) }
}

// --- [KEYWORDS]

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Keywords {
    #[serde(rename = "$id")]
    id: Option<Value>,
    #[serde(rename = "$ref")]
    reference: Option<String>,
    title: Option<String>,
    description: Option<String>,
    #[serde(deserialize_with = "stated")]
    default: Option<Value>,
    format: Option<String>,
    deprecated: bool,

    #[serde(rename = "type", deserialize_with = "types")]
    types: JsonTypeSet,
    r#enum: Option<Vec<Value>>,
    #[serde(deserialize_with = "stated")]
    r#const: Option<Value>,
    not: Option<Value>,
    minimum: Option<Number>,
    exclusive_minimum: Option<Number>,
    maximum: Option<Number>,
    exclusive_maximum: Option<Number>,

    properties: Option<BTreeMap<String, Subschema>>,
    required: Vec<String>,
    additional_properties: Option<Box<Subschema>>,
    unevaluated_properties: Option<Box<Subschema>>,
    pattern_properties: BTreeMap<String, Subschema>,
    property_names: Option<Box<Subschema>>,

    items: Option<Box<Subschema>>,
    prefix_items: Option<Vec<Subschema>>,
    min_items: Option<Number>,
    max_items: Option<Number>,

    all_of: Vec<Subschema>,
    any_of: Vec<Subschema>,
    one_of: Vec<Subschema>,
    discriminator: Option<Value>,

    #[serde(flatten)]
    others: BTreeMap<String, Value>,
}

impl Keywords {
    fn form(&self) -> Form {
        let constants = self.r#const.as_ref().map(slice::from_ref).or(self.r#enum.as_deref());
        match (constants, self.types.is_empty()) {
            (Some(constants), true) => Form::constants(constants.to_vec()),
            (Some(constants), false) => Form::constants(constants.iter().filter(|constant| self.types.contains_value_type::<SerdeJson>(constant)).cloned().collect()),
            (None, true) => {
                let has_fields = self.properties.is_some() || !self.required.is_empty() || !self.pattern_properties.is_empty() || self.property_names.is_some() || self.undeclared().is_some();
                let has_items = self.items.is_some() || self.prefix_items.is_some();
                let forms = iter::chain(has_fields.then(|| self.object(false)), has_items.then(|| self.array())).map(Subschema::from).collect_vec();
                if forms.is_empty() { Form::Any } else { Form::any_of(forms, None) }
            }
            (None, false) => Form::any_of(self.types.iter().map(|word| Subschema { format: self.format.clone(), ..self.typed(word).into() }).collect(), None),
        }
    }

    fn typed(&self, word: JsonType) -> Form {
        match word {
            JsonType::Object => self.object(true),
            JsonType::Array => self.array(),
            JsonType::String => Form::Scalar(Scalar::String),
            JsonType::Number => Form::Scalar(Scalar::Number),
            JsonType::Integer => Form::Scalar(Scalar::Integer(self.integer())),
            JsonType::Boolean => Form::Scalar(Scalar::Boolean),
            JsonType::Null => Form::Scalar(Scalar::Null),
        }
    }

    fn integer(&self) -> Integer {
        let bound = |bound: &Option<Number>| bound.as_ref().and_then(Number::as_i128);
        let width = self.format.as_deref().and_then(integers);
        Integer {
            minimum: iter::chain(bound(&self.minimum), bound(&self.exclusive_minimum).map(|bound| bound + 1)).chain(width.as_ref().map(|width| *width.start())).max(),
            maximum: iter::chain(bound(&self.maximum), bound(&self.exclusive_maximum).map(|bound| bound - 1)).chain(width.as_ref().map(|width| *width.end())).min(),
        }
    }

    fn object(&self, is_typed: bool) -> Form {
        let others = self.pattern_properties.values().cloned().chain([self.undeclared().cloned().unwrap_or_default()]);
        Form::Object(Object {
            properties: self.properties.clone().unwrap_or_default(),
            required: self.required.iter().cloned().unique().collect(),
            names: self.property_names.clone(),
            others: Box::new(Form::any_of(others.collect(), None).into()),
            is_typed,
        })
    }

    fn undeclared(&self) -> Option<&Subschema> { self.additional_properties.as_deref().or(self.unevaluated_properties.as_deref()) }

    fn array(&self) -> Form {
        let count = |limit: u64| usize::try_from(limit).unwrap_or(usize::MAX);
        let (minimum, maximum) = (self.min_items.as_ref().and_then(Number::as_u64).unwrap_or_default(), self.max_items.as_ref().and_then(Number::as_u64));
        let leading = self.prefix_items.clone().unwrap_or_default();
        let rest = match maximum.map(count) {
            Some(most) if most <= leading.len() => Form::Never.into(),
            Some(_) | None => self.items.as_deref().cloned().unwrap_or_default(),
        };
        match rest.form {
            Form::Never if !leading.is_empty() && count(minimum) >= leading.len() => Form::Tuple(leading),
            _ => Form::Array { items: Box::new(Form::any_of(leading.into_iter().chain([rest]).collect(), None).into()), minimum },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn json_type(value: &Value) -> JsonType { if value.is_i64() || value.is_u64() { JsonType::Integer } else { value.into() } }

fn references(document: &Value) -> Result<BTreeSet<Reference>, MessageError> {
    let is_current = |schema: &Value| Draft::default().detect(schema) == Draft::Draft202012;
    is_current(document).ok_or_else(|| MessageError::Dialect { at: "#/$schema".to_owned() })?;
    drop(jsonschema::options().with_draft(Draft::Draft202012).offline().build(document).map_err(Box::new)?);

    let registry = Registry::new().draft(Draft::Draft202012).add(ROOT, document)?.prepare()?;
    let graph = SchemaGraph::build(registry.resolver(uri::from_str(ROOT)?).lookup("")?)?;
    let own = graph.node(graph.root()).resource();
    let schemas = graph.nodes().map(|node| graph.node(node)).collect_vec();
    let at = |schema: &Node<'_>| if schema.resource() == own { format!("#{}", schema.pointer()) } else { format!("{}#{}", schema.resource(), schema.pointer()) };
    let foreign = schemas.iter().find(|schema| !is_current(schema.contents()));
    foreign.map_or(Ok(()), |schema| Err(MessageError::Dialect { at: at(schema) }))?;
    let in_place = graph.components_by(|edge| edge.position == Position::Instance);
    let circular = graph.nodes().find(|&node| in_place.is_cyclic(in_place.of(node)));
    circular.map_or(Ok(()), |node| Err(MessageError::Circular { at: at(graph.node(node)) }))?;

    let referenced = schemas.iter().filter(|schema| schema.resource() == own).filter_map(|schema| Reference::local(schema.contents().get("$ref")?.as_str()?));
    Ok(iter::once(Reference::default()).chain(referenced).collect())
}

fn integers(format: &str) -> Option<RangeInclusive<i128>> {
    let (is_unsigned, bits) = format.strip_prefix("uint").map(|bits| (true, bits)).or_else(|| Some((false, format.strip_prefix("int")?)))?;
    let bits = bits.parse::<u32>().ok().filter(|bits| (1..=64).contains(bits))?;
    Some(if is_unsigned { 0..=(1 << bits) - 1 } else { -(1 << (bits - 1))..=(1 << (bits - 1)) - 1 })
}

fn stated<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> { Value::deserialize(deserializer).map(Some) }

fn types<'de, D: Deserializer<'de>>(deserializer: D) -> Result<JsonTypeSet, D::Error> {
    let words = <OneOrMany<Same> as DeserializeAs<'de, Vec<String>>>::deserialize_as(deserializer)?;
    words
        .iter()
        .try_fold(JsonTypeSet::empty(), |types, word| word.parse::<JsonType>().map(|word| types.insert(word)).map_err(|()| D::Error::custom(format_args!("`{word}` is no type of JSON Schema"))))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use jsonschema::{JsonType, JsonTypeSet};
