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
    Verified { authority: String },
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
        let roots = match self.tls {
            Tls::Disabled | Tls::Require => None,
            Tls::PublicRoots => Some("system"),
            Tls::Verified { .. } => Some(authority_file),
        };
        let address = self.address.map(|address| address.ip().to_string());
        let parameters = [("sslmode", Some(self.ssl_mode())), ("sslrootcert", roots), ("hostaddr", address.as_deref())];
        let parameters = parameters.into_iter().filter_map(|(name, value)| Some(format!("{name}={}", encoded(value?)))).join("&");
        let mut url = Url::parse(&format!("postgresql://{}:{}", self.host, self.reached_port()))?;
        let username = encoded(self.user).to_string();
        url.set_username(&username).and_then(|()| url.path_segments_mut().map(|mut path| _ = path.push(self.database))).map_err(|()| ParseError::EmptyHost)?;
        url.set_query(Some(&parameters));
        Ok(url)
    }

    pub(crate) fn reached_port(&self) -> u16 { self.address.map_or(self.port.get(), |address| address.port()) }

    pub(crate) const fn ssl_mode(&self) -> &'static str {
        match (self.tls, self.host) {
            (Tls::Disabled, _) => "disable",
            (Tls::Require, _) => "require",
            (Tls::Verified { .. }, Host::Ipv4(_) | Host::Ipv6(_)) => "verify-ca",
            (Tls::PublicRoots, _) | (Tls::Verified { .. }, Host::Domain(_)) => "verify-full",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pool {
    PgBouncer { host: Host<String>, port: NonZero<u16> },
    Named(BTreeMap<String, BTreeMap<String, NamedPool>>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedPool {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub database: String,
}

impl Pool {
    #[must_use]
    pub fn connection<'connection>(&'connection self, direct: Connection<'connection>, principal: &str) -> Option<Connection<'connection>> {
        match self {
            Self::PgBouncer { host, port } => Some(Connection { host, address: None, port: *port, ..direct }),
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
