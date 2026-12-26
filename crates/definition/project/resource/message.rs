use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::schema::{record, words};
use crate::values::SettingValue;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "Keywords")]
#[schemars(with = "Keywords", description = "JSON Schema of a value. State one type: `type` with its `properties` or `items`, `enum`, `const`, `anyOf` or `oneOf`.")]
pub struct Message {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub form: Form,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Form {
    Object {
        properties: BTreeMap<String, Message>,
        required: BTreeSet<String>,
    },
    Array {
        items: Box<Message>,
    },
    String,
    Number,
    Integer,
    Boolean,
    Null,
    #[serde(untagged)]
    Constant {
        r#enum: NEVec<SettingValue>,
    },
    #[serde(untagged)]
    Union {
        #[serde(rename = "anyOf")]
        any_of: NEVec<Message>,
    },
}

impl TryFrom<Keywords> for Message {
    type Error = &'static str;

    fn try_from(Keywords { description, r#type, properties, required, items, r#enum, r#const, any_of, one_of }: Keywords) -> Result<Self, Self::Error> {
        let is_declared = required.iter().all(|name| properties.as_ref().is_some_and(|fields| fields.contains_key(name)));
        is_declared.ok_or("lists a name under `required` that its `properties` lack")?;
        let composed = iter::chain(properties.map(|properties| Form::Object { properties, required }), items.map(|items| Form::Array { items }));
        let constants = iter::chain(r#enum, r#const.map(NEVec::new)).map(|r#enum| Form::Constant { r#enum });
        let unions = iter::chain(any_of, one_of).map(|any_of| Form::Union { any_of });
        let stated = composed.chain(constants).chain(unions).at_most_one().map_err(|_| "states more than one type. Give each its own schema under `anyOf`")?;
        let form = match (r#type, stated) {
            (word, Some(form)) if word.is_none_or(|word| word.admits(&form)) => Ok(form),
            (_, Some(_)) => Err("states a `type` that its other keywords contradict"),
            (Some(JsonType::String), None) => Ok(Form::String),
            (Some(JsonType::Number), None) => Ok(Form::Number),
            (Some(JsonType::Integer), None) => Ok(Form::Integer),
            (Some(JsonType::Boolean), None) => Ok(Form::Boolean),
            (Some(JsonType::Null), None) => Ok(Form::Null),
            (Some(JsonType::Object), None) => Err("is an object of any fields. State its `properties`"),
            (Some(JsonType::Array), None) => Err("is an array of any items. State its `items`"),
            (None, None) => Err("states no type. State `type`, `enum`, `const`, `anyOf` or `oneOf`"),
        };
        Ok(Self { description, form: form? })
    }
}

#[record(Default)]
struct Keywords {
    #[schemars(description = "Comment that the generated type carries.")]
    description: Option<String> = None,
    r#type: Option<JsonType> = None,
    #[schemars(description = "Fields of an object by name.")]
    properties: Option<BTreeMap<String, Message>> = None,
    #[schemars(description = "Names of the fields that every object has. The others can be absent.")]
    required: BTreeSet<String> = BTreeSet::new(),
    #[schemars(description = "Type of each item of an array.")]
    items: Option<Box<Message>> = None,
    #[schemars(description = "Every value it can have.", with = "Option<Vec<SettingValue>>", length(min = 1))]
    r#enum: Option<NEVec<SettingValue>> = None,
    #[schemars(description = "The one value it can have.")]
    r#const: Option<SettingValue> = None,
    #[schemars(description = "Types it can have.", with = "Option<Vec<Message>>", length(min = 1))]
    any_of: Option<NEVec<Message>> = None,
    #[schemars(description = "Types it can have, exactly one at a time.", with = "Option<Vec<Message>>", length(min = 1))]
    one_of: Option<NEVec<Message>> = None,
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
    fn admits(self, form: &Form) -> bool {
        match (self, form) {
            (Self::Object, Form::Object { .. }) | (Self::Array, Form::Array { .. }) => true,
            (_, Form::Constant { r#enum }) => r#enum
                .iter()
                .all(|value| matches!((self, value), (Self::String, SettingValue::Text(_)) | (Self::Number | Self::Integer, SettingValue::Integer(_)) | (Self::Boolean, SettingValue::Boolean(_)))),
            _ => false,
        }
    }
}
