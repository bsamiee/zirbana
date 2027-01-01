use core::{net::Ipv4Addr, num::NonZero};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use schemars::JsonSchema;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use url::{Host, ParseError, Url};
use zirbana_reachability::paths::{Login, Transport};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "client")]
mod stream;

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "default";
pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
pub const TLS_PORT: NonZero<u16> = NonZero::new(6380).unwrap();

const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, Serialize, Deserialize, JsonSchema)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Valkey,
    Redis,
}

impl Engine {
    pub const PASSWORD_VARIABLE: &str = "REDISCLI_AUTH";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub transport: Transport,
}

impl Endpoint {
    pub const fn loopback(port: NonZero<u16>) -> Self { Self { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port, transport: Transport::Plain } }

    pub fn url(&self, Login { user, password }: Login<'_>) -> Result<Url, ParseError> {
        let Self { host, port, transport } = self;
        let scheme = match transport {
            Transport::Plain => "redis",
            Transport::Tls(_) => "rediss",
        };
        let [user, password] = [user, password.expose_secret()].map(|text| utf8_percent_encode(text, RESERVED));
        Url::parse(&format!("{scheme}://{user}:{password}@{host}:{port}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn key_prefix(namespace: &str) -> String { format!("{}:", utf8_percent_encode(namespace, RESERVED)) }

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "client")]
pub(crate) use stream::ByteStream;
