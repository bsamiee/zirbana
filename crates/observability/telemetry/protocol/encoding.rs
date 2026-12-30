use core::error::Error;
#[cfg(any(feature = "export", feature = "receive", feature = "storage"))]
use std::io;

use prost::Message;
use serde::{Serialize, de::DeserializeOwned, ser};

use crate::Protocol;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MESSAGES]

impl Protocol {
    pub(crate) fn encode(self, message: &(impl Message + Serialize)) -> serde_json::Result<Vec<u8>> {
        match self {
            Self::Grpc | Self::HttpProtobuf => Ok(message.encode_to_vec()),
            Self::HttpJson => serde_json::to_vec(&proto_json(ciborium::Value::serialized(message).map_err(ser::Error::custom)?)),
        }
    }

    pub(crate) fn decode<Decoded: Message + Default + DeserializeOwned>(self, bytes: &[u8]) -> Result<Decoded, Box<dyn Error + Send + Sync>> {
        match self {
            Self::Grpc | Self::HttpProtobuf => Ok(Decoded::decode(bytes)?),
            Self::HttpJson => {
                let normalized = || from_proto_json(read_json(bytes).ok()?, "").deserialized().ok();
                let has_spelled_numbers = str::from_utf8(bytes).is_ok_and(|text| text.contains("\"NaN\"") || text.contains("Infinity\""));
                let decoded = has_spelled_numbers.then(normalized).flatten();
                Ok(decoded.map_or_else(|| read_json(bytes).or_else(|refusal| normalized().ok_or(refusal)), Ok)?)
            }
        }
    }
}

// --- [JSON]

pub(crate) fn read_json<T: DeserializeOwned>(text: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(text);
    serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)))
}

fn proto_json(message: ciborium::Value) -> serde_json::Value {
    match message {
        ciborium::Value::Map(members) => members.into_iter().filter(|(_, member)| !member.is_null()).filter_map(|(name, member)| Some((name.into_text().ok()?, proto_json(member)))).collect(),
        ciborium::Value::Array(items) => items.into_iter().map(proto_json).collect(),
        ciborium::Value::Text(text) => text.into(),
        ciborium::Value::Bool(flag) => flag.into(),
        ciborium::Value::Integer(number) => serde_json::Number::from_i128(number.into()).into(),
        ciborium::Value::Float(number) => serde_json::Number::from_f64(number).map_or_else(|| spelled(number).into(), Into::into),
        _ => serde_json::Value::Null,
    }
}

fn from_proto_json(message: ciborium::Value, name: &str) -> ciborium::Value {
    match message {
        ciborium::Value::Map(members) => {
            let omitted = (members.is_empty() && matches!(name, "arrayValue" | "kvlistValue")).then(|| ("values".into(), ciborium::Value::Array(Vec::new())));
            let members = members.into_iter().map(|(key, member)| (key.clone(), from_proto_json(member, key.as_text().unwrap_or_default())));
            members.chain(omitted).collect::<Vec<_>>().into()
        }
        ciborium::Value::Array(items) => items.into_iter().map(|item| from_proto_json(item, name)).collect::<Vec<_>>().into(),
        scalar if matches!(name, "asDouble" | "doubleValue" | "explicitBounds" | "max" | "min" | "quantile" | "sum" | "value" | "zeroThreshold") => {
            let number = match &scalar {
                ciborium::Value::Text(text) => [f64::NAN, f64::INFINITY, f64::NEG_INFINITY].into_iter().find(|number| spelled(*number) == text),
                ciborium::Value::Integer(whole) => i128::from(*whole).to_string().parse().ok(),
                _ => None,
            };
            number.map_or(scalar, Into::into)
        }
        other => other,
    }
}

const fn spelled(number: f64) -> &'static str {
    match number {
        f64::INFINITY => "Infinity",
        f64::NEG_INFINITY => "-Infinity",
        _ => "NaN",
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
