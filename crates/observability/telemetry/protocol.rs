#[cfg(any(feature = "export", feature = "prometheus"))]
use core::net::IpAddr;
use core::num::NonZero;

#[cfg(any(feature = "export", feature = "prometheus"))]
use reqwest::Url;
use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "signals")]
pub(crate) mod encoding;
#[cfg(any(feature = "export", feature = "receive"))]
pub(crate) mod exchange;
#[cfg(any(feature = "export", feature = "receive"))]
pub(crate) mod messages;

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

impl Protocol {
    #[must_use]
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Grpc => "application/grpc",
            Self::HttpProtobuf => "application/x-protobuf",
            Self::HttpJson => "application/json",
        }
    }

    #[must_use]
    pub const fn port(self) -> NonZero<u16> {
        match self {
            Self::Grpc => const { NonZero::new(4317).unwrap() },
            Self::HttpProtobuf | Self::HttpJson => const { NonZero::new(4318).unwrap() },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "export", feature = "prometheus"))]
pub(crate) fn is_loopback(endpoint: &Url) -> bool {
    endpoint.host_str().is_some_and(|host| host == "localhost" || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|address| address.is_loopback()))
}
