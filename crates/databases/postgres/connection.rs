use core::{net::Ipv4Addr, net::SocketAddr, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, PercentEncode, utf8_percent_encode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::{Host, ParseError, Url};

use crate::installation::ADMINISTRATOR;

// --- [VALUES] --------------------------------------------------------------------------

const LOOPBACK: &Host<String> = &Host::Ipv4(Ipv4Addr::LOCALHOST);

const UNENCRYPTED: &Tls = &Tls::Disabled;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tls {
    Disabled,
    Require,
    PublicRoots,
    Authority(String),
    Server(String),
}

impl Tls {
    pub fn authority(&self) -> Option<&str> {
        match self {
            Self::Authority(certificates) | Self::Server(certificates) => Some(certificates),
            Self::Disabled | Self::Require | Self::PublicRoots => None,
        }
    }

    pub(crate) const fn roots<'file>(&self, authority_file: &'file str) -> Option<&'file str> {
        match self {
            Self::PublicRoots => Some("system"),
            Self::Authority(_) | Self::Server(_) => Some(authority_file),
            Self::Disabled | Self::Require => None,
        }
    }

    pub(crate) const fn ssl_mode(&self) -> &'static str {
        match self {
            Self::Disabled => "disable",
            Self::Require => "require",
            Self::Server(_) => "verify-ca",
            Self::PublicRoots | Self::Authority(_) => "verify-full",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Connection<'connection> {
    pub host: &'connection Host<String> = LOOPBACK,
    pub address: Option<SocketAddr> = None,
    pub port: NonZero<u16>,
    pub tls: &'connection Tls = UNENCRYPTED,
    pub user: &'connection str = ADMINISTRATOR,
    pub password: &'connection SecretString,
    pub database: &'connection str = ADMINISTRATOR,
}

impl<'connection> Connection<'connection> {
    pub fn url(&self, authority_file: &str) -> Result<Url, ParseError> {
        let mut url = self.without_password(authority_file)?;
        url.set_password(Some(&encoded(self.password.expose_secret()).to_string())).map_err(|()| ParseError::EmptyHost)?;
        Ok(url)
    }

    pub fn psql(&self, authority_file: &str) -> Result<(Vec<String>, (&'static str, &'connection SecretString)), ParseError> {
        let command = ["psql", "-X", self.without_password(authority_file)?.as_str()].map(str::to_owned).into();
        Ok((command, ("PGPASSWORD", self.password)))
    }

    pub(crate) fn without_password(&self, authority_file: &str) -> Result<Url, ParseError> {
        let address = self.address.map(|address| address.ip().to_string());
        let parameters = [("sslmode", Some(self.tls.ssl_mode())), ("sslrootcert", self.tls.roots(authority_file)), ("hostaddr", address.as_deref())];
        let parameters = parameters.into_iter().filter_map(|(name, value)| Some(format!("{name}={}", encoded(value?)))).join("&");
        let mut url = Url::parse(&format!("postgresql://{}:{}", self.host, self.reached_port()))?;
        let username = encoded(self.user).to_string();
        url.set_username(&username).and_then(|()| url.path_segments_mut().map(|mut path| _ = path.push(self.database))).map_err(|()| ParseError::EmptyHost)?;
        url.set_query(Some(&parameters));
        Ok(url)
    }

    pub(crate) fn reached_port(&self) -> u16 { self.address.map_or(self.port.get(), |address| address.port()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Session,
    Transaction,
    Reading,
}

impl Access {
    pub const ALL: [Self; 3] = [Self::Session, Self::Transaction, Self::Reading];

    const fn suffix(self) -> &'static str {
        match self {
            Self::Session => "",
            Self::Transaction => "~tx",
            Self::Reading => "~ro",
        }
    }

    pub fn name(self, database: &str) -> String { format!("{database}{}", self.suffix()) }

    pub fn parse(name: &str) -> (&str, Self) {
        let suffixed = [Self::Transaction, Self::Reading].into_iter().find_map(|access| Some((name.strip_suffix(access.suffix())?, access)));
        suffixed.unwrap_or((name, Self::Session))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pool {
    PgBouncer { host: Host<String>, port: NonZero<u16> },
    Shared { host: Host<String>, port: NonZero<u16> },
    Routed,
    Named(BTreeMap<String, BTreeMap<String, NamedPool>>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedPool {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub database: String,
}

impl Pool {
    pub fn connection<'connection>(&'connection self, direct: Connection<'connection>, principal: &str) -> Option<Connection<'connection>> {
        match self {
            Self::PgBouncer { host, port } | Self::Shared { host, port } => Some(Connection { host, address: None, port: *port, ..direct }),
            Self::Routed => Some(direct),
            Self::Named(databases) => {
                let NamedPool { host, port, database } = databases.get(direct.database)?.get(principal)?;
                Some(Connection { host, address: None, port: *port, database, ..direct })
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn encoded(text: &str) -> PercentEncode<'_> {
    const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~').remove(b'/');
    utf8_percent_encode(text, RESERVED)
}
