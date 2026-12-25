use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::resource::postgres::Setting;
use crate::schema::{record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(try_from = "Keywords", into = "Keywords")]
#[schemars(description = "JSON Schema of a value. State one type: `type` with its `properties` or `items`, `enum`, `const`, `anyOf` or `oneOf`.")]
pub struct Message {
    pub description: Option<String>,
    pub form: Form,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Form {
    Object(BTreeMap<String, Property>),
    Array(Box<Message>),
    String,
    Number,
    Integer,
    Boolean,
    Null,
    Constant(NEVec<Setting>),
    Union(NEVec<Message>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub is_required: bool,
    pub message: Message,
}

impl TryFrom<Keywords> for Message {
    type Error = &'static str;

    fn try_from(Keywords { description, r#type, properties, required, items, r#enum, r#const, any_of, one_of }: Keywords) -> Result<Self, Self::Error> {
        let is_declared = required.iter().all(|name| properties.as_ref().is_some_and(|fields| fields.contains_key(name)));
        is_declared.ok_or("lists a name under `required` that its `properties` lack")?;
        let property = |(name, message): (String, Self)| {
            let is_required = required.contains(&name);
            (name, Property { is_required, message })
        };
        let stated = [
            properties.map(|fields| Form::Object(fields.into_iter().map(property).collect())),
            items.map(Form::Array),
            r#enum.map(Form::Constant),
            r#const.map(NEVec::new).map(Form::Constant),
            any_of.map(Form::Union),
            one_of.map(Form::Union),
        ];
        let stated = stated.into_iter().flatten().at_most_one().map_err(|_| "states more than one type. Give each its own schema under `anyOf`")?;
        let form = match (r#type, stated) {
            (None | Some(JsonType::Object), Some(form @ Form::Object(_))) | (None | Some(JsonType::Array), Some(form @ Form::Array(_))) | (None, Some(form @ (Form::Constant(_) | Form::Union(_)))) =>
                Ok(form),
            (Some(word), Some(Form::Constant(values))) if values.iter().all(|value| word.admits(value)) => Ok(Form::Constant(values)),
            (Some(JsonType::String), None) => Ok(Form::String),
            (Some(JsonType::Number), None) => Ok(Form::Number),
            (Some(JsonType::Integer), None) => Ok(Form::Integer),
            (Some(JsonType::Boolean), None) => Ok(Form::Boolean),
            (Some(JsonType::Null), None) => Ok(Form::Null),
            (Some(JsonType::Object), None) => Err("is an object of any fields. State its `properties`"),
            (Some(JsonType::Array), None) => Err("is an array of any items. State its `items`"),
            (Some(_), Some(_)) => Err("states a `type` that its other keywords contradict"),
            (None, _) => Err("states no type. State `type`, `enum`, `const`, `anyOf` or `oneOf`"),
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
    #[schemars(description = "Every value it can have.", with = "Option<Vec<Setting>>", length(min = 1))]
    r#enum: Option<NEVec<Setting>> = None,
    #[schemars(description = "The one value it can have.")]
    r#const: Option<Setting> = None,
    #[schemars(description = "Types it can have.", with = "Option<Vec<Message>>", length(min = 1))]
    any_of: Option<NEVec<Message>> = None,
    #[schemars(description = "Types it can have, exactly one at a time.", with = "Option<Vec<Message>>", length(min = 1))]
    one_of: Option<NEVec<Message>> = None,
}

impl From<Message> for Keywords {
    fn from(Message { description, form }: Message) -> Self {
        let typed = |word| Self { r#type: Some(word), .. };
        let stated = match form {
            Form::Object(fields) => {
                let required = fields.iter().filter(|(_, property)| property.is_required).map(|(name, _)| name.clone()).collect();
                Self { properties: Some(fields.into_iter().map(|(name, property)| (name, property.message)).collect()), required, ..typed(JsonType::Object) }
            }
            Form::Array(items) => Self { items: Some(items), ..typed(JsonType::Array) },
            Form::String => typed(JsonType::String),
            Form::Number => typed(JsonType::Number),
            Form::Integer => typed(JsonType::Integer),
            Form::Boolean => typed(JsonType::Boolean),
            Form::Null => typed(JsonType::Null),
            Form::Constant(values) => Self { r#enum: Some(values), .. },
            Form::Union(members) => Self { any_of: Some(members), .. },
        };
        Self { description, ..stated }
    }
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
    const fn admits(self, value: &Setting) -> bool {
        matches!((self, value), (Self::String, Setting::Text(_)) | (Self::Number | Self::Integer, Setting::Integer(_)) | (Self::Boolean, Setting::Boolean(_)))
    }
}
