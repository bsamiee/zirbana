use core::{net::Ipv4Addr, num::NonZero};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
#[cfg(feature = "client")]
use redis::{Client, ErrorKind, RedisError, RedisResult, TlsCertificates};
use secrecy::{ExposeSecret, SecretString};
#[cfg(feature = "client")]
use tokio_rustls::rustls::crypto::aws_lc_rs;
use url::{Host, ParseError, Url};

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();

const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tls {
    Disabled,
    Platform,
    Authority(String),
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

    pub fn url(&self, (user, password): (&str, &SecretString)) -> Result<Url, ParseError> {
        let Self { host, port, tls } = self;
        let scheme = match tls {
            Tls::Disabled => "redis",
            Tls::Platform | Tls::Authority(_) => "rediss",
        };
        let [user, password] = [user, password.expose_secret()].map(|text| utf8_percent_encode(text, RESERVED));
        Url::parse(&format!("{scheme}://{user}:{password}@{host}:{port}"))
    }

    #[cfg(feature = "client")]
    pub(crate) fn client(&self, login: (&str, &SecretString)) -> RedisResult<Client> {
        let url = self.url(login).map_err(|source| RedisError::from((ErrorKind::InvalidClientConfig, "the host cannot stand in a URL", source.to_string())))?;
        let certificates = match &self.tls {
            Tls::Disabled => return Client::open(url),
            Tls::Platform => TlsCertificates::new(),
            Tls::Authority(authority) => TlsCertificates::new().root_cert(authority.clone().into_bytes()),
        };
        drop(aws_lc_rs::default_provider().install_default());
        Client::build_with_tls(url, certificates)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn key_prefix(namespace: &str) -> String { format!("{}:", utf8_percent_encode(namespace, RESERVED)) }
