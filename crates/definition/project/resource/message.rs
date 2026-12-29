use core::{fmt, iter, mem, str::FromStr};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::errors::InvalidValue;
use crate::project::cycles;
use crate::schema::{record, words};
use crate::values::SettingValue;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "Keywords")]
#[schemars(with = "Keywords", description = "JSON Schema of a message. State one type: `type` with its `properties` or `items`, `enum`, `const`, `anyOf`, `oneOf`, or a `$ref` to one of its `$defs`.")]
pub struct Message {
    #[serde(rename = "$defs", skip_serializing_if = "BTreeMap::is_empty")]
    pub definitions: BTreeMap<String, Subschema>,
    #[serde(flatten)]
    pub schema: Subschema,
}

impl Message {
    pub fn schemas(&self) -> impl Iterator<Item = (Option<&str>, &Subschema)> { iter::chain([(None, &self.schema)], self.definitions.iter().map(|(name, schema)| (Some(name.as_str()), schema))) }

    pub fn references(&self) -> impl Iterator<Item = &Reference> { self.schemas().flat_map(|(_, schema)| schema.references()) }
}

impl TryFrom<Keywords> for Message {
    type Error = String;

    fn try_from(mut keywords: Keywords) -> Result<Self, Self::Error> {
        let definitions = mem::take(&mut keywords.definitions);
        let message = Self { definitions, schema: keywords.try_into()? };
        let undefined = message.references().filter_map(Reference::definition).find(|name| !message.definitions.contains_key(*name));
        undefined.map_or(Ok(()), |name| Err(format!("refers to `{name}`, which its `$defs` lack")))?;
        let aliases = message.schemas().flat_map(|(name, schema)| schema.alternatives().into_iter().filter_map(Subschema::reference).map(move |target| (name, target.definition())));
        cycles(aliases).is_empty().ok_or("refers to itself without an object or array in between, so it describes no value")?;
        Ok(message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "Keywords")]
#[schemars(with = "Keywords", transform = without_definitions, description = "JSON Schema of a part of a message. State one type, as for the message itself.")]
pub struct Subschema {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub form: Form,
}

impl Subschema {
    #[must_use]
    pub fn alternatives(&self) -> Vec<&Self> {
        match &self.form {
            Form::AnyOf { any_of: schemas } | Form::OneOf { one_of: schemas } => schemas.iter().flat_map(Self::alternatives).collect(),
            Form::Object { .. } | Form::Array { .. } | Form::Scalar { .. } | Form::Constant { .. } | Form::Reference { .. } => vec![self],
        }
    }

    fn parts(&self) -> Vec<&Self> {
        match &self.form {
            Form::Object { properties, additional_properties, .. } => properties.values().chain(additional_properties.schema()).collect(),
            Form::Array { items } => vec![items],
            Form::AnyOf { any_of: schemas } | Form::OneOf { one_of: schemas } => schemas.iter().collect(),
            Form::Scalar { .. } | Form::Constant { .. } | Form::Reference { .. } => Vec::new(),
        }
    }

    const fn reference(&self) -> Option<&Reference> { if let Form::Reference { target } = &self.form { Some(target) } else { None } }

    fn references(&self) -> Vec<&Reference> { iter::chain(self.reference(), self.parts().into_iter().flat_map(Self::references)).collect() }
}

impl TryFrom<Keywords> for Subschema {
    type Error = &'static str;

    fn try_from(keywords: Keywords) -> Result<Self, Self::Error> {
        let Keywords { definitions, reference, description, r#type, properties, required, additional_properties, items, r#enum, r#const, any_of, one_of } = keywords;
        definitions.is_empty().ok_or("states `$defs` inside a schema. State them at the top of the message")?;
        let is_declared = required.iter().all(|name| properties.as_ref().is_some_and(|fields| fields.contains_key(name)));
        is_declared.ok_or("lists a name under `required` that its `properties` lack")?;
        let additional_properties = additional_properties.unwrap_or_default();
        let is_object = properties.is_some() || !additional_properties.is_any();
        let object = is_object.then(|| Form::Object { properties: properties.unwrap_or_default(), required, additional_properties });
        let constants = iter::chain(r#enum, r#const.map(NEVec::new)).map(|r#enum| Form::Constant { r#enum });
        let unions = iter::chain(any_of.map(|any_of| Form::AnyOf { any_of }), one_of.map(|one_of| Form::OneOf { one_of }));
        let forms = iter::chain(object, items.map(|items| Form::Array { items })).chain(reference.map(|target| Form::Reference { target })).chain(constants).chain(unions);
        let form = match (r#type, forms.at_most_one().map_err(|_| "states more than one type. Give each its own schema under `anyOf`")?) {
            (word, Some(form)) => word.is_none_or(|word| word.admits(&form)).ok_or("states a `type` that its other keywords contradict").map(|()| form),
            (Some(word), None) => word.scalar().map(|r#type| Form::Scalar { r#type }),
            (None, None) => Err("states no type. State `type`, `enum`, `const`, `anyOf`, `oneOf` or `$ref`"),
        };
        Ok(Self { description, form: form? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum Form {
    Object {
        properties: BTreeMap<String, Subschema>,
        required: BTreeSet<String>,
        #[serde(skip_serializing_if = "AdditionalProperties::is_any")]
        additional_properties: AdditionalProperties,
    },
    Array {
        items: Box<Subschema>,
    },
    #[serde(untagged)]
    Scalar {
        r#type: Scalar,
    },
    #[serde(untagged)]
    Constant {
        r#enum: NEVec<SettingValue>,
    },
    #[serde(untagged)]
    AnyOf {
        any_of: NEVec<Subschema>,
    },
    #[serde(untagged)]
    OneOf {
        one_of: NEVec<Subschema>,
    },
    #[serde(untagged)]
    Reference {
        #[serde(rename = "$ref")]
        target: Reference,
    },
}

#[words]
pub enum Scalar {
    String,
    Number,
    Integer,
    Boolean,
    Null,
}

impl From<&SettingValue> for Scalar {
    fn from(value: &SettingValue) -> Self {
        match value {
            SettingValue::Text(_) => Self::String,
            SettingValue::Integer(_) => Self::Integer,
            SettingValue::Boolean(_) => Self::Boolean,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(untagged)]
#[schemars(inline)]
pub enum AdditionalProperties {
    Allowed(bool),
    Typed(Box<Subschema>),
}

impl AdditionalProperties {
    const fn is_any(&self) -> bool { matches!(self, Self::Allowed(true)) }

    fn schema(&self) -> Option<&Subschema> { if let Self::Typed(schema) = self { Some(schema) } else { None } }
}

impl Default for AdditionalProperties {
    fn default() -> Self { Self::Allowed(true) }
}

impl<'de> Deserialize<'de> for AdditionalProperties {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("`true`, `false`, or the schema of each field that `properties` does not name")
            .bool(|allowed| Ok(Self::Allowed(allowed)))
            .map(|schema| schema.deserialize().map(Self::Typed))
            .deserialize(deserializer)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay)]
pub struct Reference(Option<String>);

impl Reference {
    #[must_use]
    pub fn definition(&self) -> Option<&str> { self.0.as_deref() }
}

impl FromStr for Reference {
    type Err = InvalidValue;

    fn from_str(pointer: &str) -> Result<Self, Self::Err> {
        let name = pointer.strip_prefix("#/$defs/").filter(|name| !name.is_empty() && !name.contains('/'));
        let definition = name.map(|name| name.replace("~1", "/").replace("~0", "~"));
        (definition.is_some() || pointer == "#").ok_or_else(|| InvalidValue::new("`#` for the whole message, or one of its definitions such as `#/$defs/Line`", pointer))?;
        Ok(Self(definition))
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.definition() {
            Some(name) => write!(out, "#/$defs/{}", name.replace('~', "~0").replace('/', "~1")),
            None => out.write_str("#"),
        }
    }
}

#[record(Default)]
struct Keywords {
    #[serde(rename = "$defs")]
    #[schemars(description = "Schemas by name, which a `$ref` such as `#/$defs/Line` stands for. Each becomes a type of its own.")]
    definitions: BTreeMap<String, Subschema> = BTreeMap::new(),
    #[serde(rename = "$ref")]
    #[schemars(description = "Schema it stands for: `#/$defs/<name>` for a definition, or `#` for the whole message. A schema can refer to itself.", with = "Option<String>")]
    reference: Option<Reference> = None,
    #[schemars(description = "Comment that the generated type carries.")]
    description: Option<String> = None,
    r#type: Option<JsonType> = None,
    #[schemars(description = "Fields of an object by name.")]
    properties: Option<BTreeMap<String, Subschema>> = None,
    #[schemars(description = "Names of the fields that every object has. The others can be absent.")]
    required: BTreeSet<String> = BTreeSet::new(),
    #[schemars(description = "Fields that `properties` does not name: `false` to refuse them, or a schema for their values. Without it they pass and have no type.")]
    additional_properties: Option<AdditionalProperties> = None,
    #[schemars(description = "Type of each item of an array.")]
    items: Option<Box<Subschema>> = None,
    #[schemars(description = "Every value it can have.", with = "Option<Vec<SettingValue>>", length(min = 1))]
    r#enum: Option<NEVec<SettingValue>> = None,
    #[schemars(description = "The one value it can have.")]
    r#const: Option<SettingValue> = None,
    #[schemars(description = "Types it can have.", with = "Option<Vec<Subschema>>", length(min = 1))]
    any_of: Option<NEVec<Subschema>> = None,
    #[schemars(description = "Types it can have, exactly one at a time.", with = "Option<Vec<Subschema>>", length(min = 1))]
    one_of: Option<NEVec<Subschema>> = None,
}

#[words]
#[schemars(description = "Type of a JSON value.")]
enum JsonType {
    Object,
    Array,
    String,
    Number,
    Integer,
    Boolean,
    Null,
}

impl JsonType {
    const fn scalar(self) -> Result<Scalar, &'static str> {
        match self {
            Self::Object => Err("is an object of any fields. State its `properties`, or one type for all of them as `additionalProperties`"),
            Self::Array => Err("is an array of any items. State its `items`"),
            Self::String => Ok(Scalar::String),
            Self::Number => Ok(Scalar::Number),
            Self::Integer => Ok(Scalar::Integer),
            Self::Boolean => Ok(Scalar::Boolean),
            Self::Null => Ok(Scalar::Null),
        }
    }

    fn admits(self, form: &Form) -> bool {
        match form {
            Form::Object { .. } => self == Self::Object,
            Form::Array { .. } => self == Self::Array,
            Form::Constant { r#enum } => self.scalar().is_ok_and(|scalar| r#enum.iter().map(Scalar::from).all(|kind| kind == scalar || (scalar, kind) == (Scalar::Number, Scalar::Integer))),
            Form::Scalar { .. } | Form::AnyOf { .. } | Form::OneOf { .. } | Form::Reference { .. } => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn without_definitions(schema: &mut Schema) { drop(schema.get_mut("properties").and_then(Value::as_object_mut).and_then(|properties| properties.remove("$defs"))); }
