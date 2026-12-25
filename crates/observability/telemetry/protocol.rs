use serde::{Deserialize, Serialize};
#[cfg(any(feature = "export", feature = "receive"))]
use strum::VariantArray;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, strum::Display, strum::EnumString, strum::VariantArray)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "OtlpProtocol"))]
#[strum(ascii_case_insensitive)]
pub enum Protocol {
    #[serde(rename = "grpc")]
    #[strum(serialize = "grpc")]
    Grpc,
    #[default]
    #[serde(rename = "http/protobuf")]
    #[strum(serialize = "http/protobuf")]
    HttpProtobuf,
    #[serde(rename = "http/json")]
    #[strum(serialize = "http/json")]
    HttpJson,
}

#[cfg(any(feature = "export", feature = "receive"))]
impl Protocol {
    pub(crate) const fn content_type(self) -> &'static str {
        match self {
            Self::Grpc => "application/grpc",
            Self::HttpProtobuf => "application/x-protobuf",
            Self::HttpJson => "application/json",
        }
    }

    pub(crate) fn from_content_type(value: &str) -> Option<Self> {
        let media = value.split([';', '+']).next()?.trim();
        Self::VARIANTS.iter().copied().find(|protocol| media.eq_ignore_ascii_case(protocol.content_type()))
    }
}
