use jsonschema::json::JsonText;
use jsonschema::{Draft, ValidationError, Validator, options_for};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema), schemars(with = "Value"))]
#[serde(try_from = "Value")]
pub struct MessageSchema(Validator<JsonText>);

#[derive(Debug, thiserror::Error)]
#[error("the schema of a message is refused at `{place}`: {0}", place = .0.instance_path())]
pub struct MessageSchemaError(#[source] ValidationError<'static>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("payload{path}: {reason}")]
pub struct Mismatch {
    pub path: String,
    pub reason: String,
}

impl MessageSchema {
    pub fn check(&self, payload: &RawValue) -> Result<(), Mismatch> {
        let unreadable = |error: serde_json::Error| Mismatch { path: String::new(), reason: error.to_string() };
        let document = JsonText::parse(payload.get().as_bytes()).map_err(unreadable)?;
        self.0.validate(document.root()).map_err(|error| Mismatch { path: error.instance_path().to_string(), reason: error.masked().to_string() })
    }
}

impl TryFrom<Value> for MessageSchema {
    type Error = MessageSchemaError;

    fn try_from(schema: Value) -> Result<Self, Self::Error> { options_for::<JsonText>().with_draft(Draft::Draft202012).offline().build(&schema).map(Self).map_err(MessageSchemaError) }
}
