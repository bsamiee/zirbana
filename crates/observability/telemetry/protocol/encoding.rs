use core::error::Error;
#[cfg(any(feature = "export", feature = "receive", feature = "storage"))]
use std::io;

use ciborium::Value;
use prost::Message;
use serde::{Serialize, de::DeserializeOwned, ser};

use crate::Protocol;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MESSAGES]

impl Protocol {
    pub(crate) fn encode(self, message: &(impl Message + Serialize)) -> serde_json::Result<Vec<u8>> {
        match self {
            Self::Grpc | Self::HttpProtobuf => Ok(message.encode_to_vec()),
            Self::HttpJson => serde_json::to_vec(&serde_json::to_value(converted(Value::serialized(message).map_err(ser::Error::custom)?, ""))?),
        }
    }

    pub(crate) fn decode<Decoded: Message + Default + DeserializeOwned>(self, bytes: &[u8]) -> Result<Decoded, Box<dyn Error + Send + Sync>> {
        match self {
            Self::Grpc | Self::HttpProtobuf => Ok(Decoded::decode(bytes)?),
            Self::HttpJson => Ok(converted(read_json(bytes)?, "").deserialized().or_else(|_| read_json(bytes))?),
        }
    }
}

// --- [JSON]

pub(crate) fn read_json<T: DeserializeOwned>(text: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(text);
    serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)))
}

fn converted(message: Value, name: &str) -> Value {
    let is_double = matches!(name, "asDouble" | "doubleValue" | "explicitBounds" | "max" | "min" | "sum" | "zeroThreshold");
    match message {
        Value::Map(members) if members.is_empty() && matches!(name, "arrayValue" | "kvlistValue") => Value::Map(vec![("values".into(), Value::Array(Vec::new()))]),
        Value::Map(members) => {
            let stated = members.into_iter().filter(|(_, member)| !member.is_null()).map(|(key, member)| {
                let member = converted(member, key.as_text().unwrap_or_default());
                (key, member)
            });
            Value::Map(stated.collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(|item| converted(item, name)).collect()),
        Value::Float(f64::INFINITY) => "Infinity".into(),
        Value::Float(f64::NEG_INFINITY) => "-Infinity".into(),
        Value::Float(number) if number.is_nan() => "NaN".into(),
        Value::Text(text) if is_double => text.parse::<f64>().map_or(Value::Text(text), Value::Float),
        Value::Integer(whole) if is_double => i128::from(whole).to_string().parse().map_or(Value::Integer(whole), Value::Float),
        plain => plain,
    }
}

// --- [CONTENT]

#[cfg(any(feature = "export", feature = "receive", feature = "storage"))]
pub(crate) fn read(mut source: impl io::Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(any(feature = "export", feature = "prometheus", feature = "receive"))]
pub(crate) fn excerpt(text: &str) -> Option<String> {
    let text = text.trim();
    let (start, _) = text.split_at(text.floor_char_boundary(4096));
    (!start.is_empty()).then(|| start.to_owned())
}
