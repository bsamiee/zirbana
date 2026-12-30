use core::{net::Ipv4Addr, num::NonZero};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::{Host, ParseError, Url};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "client")]
mod stream;

// --- [VALUES] --------------------------------------------------------------------------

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

#[derive(Debug, Clone, Copy)]
pub struct Login<'login> {
    pub user: &'login str,
    pub password: &'login SecretString,
}

impl<'login> From<(&'login str, &'login SecretString)> for Login<'login> {
    fn from((user, password): (&'login str, &'login SecretString)) -> Self { Self { user, password } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tls {
    Disabled,
    Platform,
    Authority(String),
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub tls: Tls,
}

impl Endpoint {
    #[must_use]
    pub const fn loopback(port: NonZero<u16>) -> Self { Self { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port, tls: Tls::Disabled } }

    pub fn url(&self, Login { user, password }: Login<'_>) -> Result<Url, ParseError> {
        let Self { host, port, tls } = self;
        let scheme = match tls {
            Tls::Disabled => "redis",
            Tls::Platform | Tls::Authority(_) | Tls::Unverified => "rediss",
        };
        let [user, password] = [user, password.expose_secret()].map(|text| utf8_percent_encode(text, RESERVED));
        Url::parse(&format!("{scheme}://{user}:{password}@{host}:{port}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn key_prefix(namespace: &str) -> String { format!("{}:", utf8_percent_encode(namespace, RESERVED)) }

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(feature = "client")]
pub(crate) use stream::ByteStream;
