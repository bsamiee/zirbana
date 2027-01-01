use core::{net::Ipv4Addr, net::SocketAddr, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, PercentEncode, utf8_percent_encode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::{Host, ParseError, Url};

#[cfg(feature = "docker")]
use crate::docker::Container;
use crate::installation::ADMINISTRATOR;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Connection<'connection> {
    pub host: &'connection Host<String> = LOOPBACK,
    pub address: Option<SocketAddr> = None,
    pub port: NonZero<u16>,
    pub tls: &'connection Transport = UNENCRYPTED,
    pub user: &'connection str = ADMINISTRATOR,
    pub password: &'connection SecretString,
    pub database: &'connection str = ADMINISTRATOR,
    #[cfg(feature = "docker")]
    pub container: Option<Container<'connection>> = None,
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

    pub(crate) fn reached_port(&self) -> u16 { self.address.map_or(self.port.get(), |address| address.port()) }

    pub(crate) fn without_password(&self, authority_file: &str) -> Result<Url, ParseError> {
        let address = self.address.map(|address| address.ip().to_string());
        let parameters = [("sslmode", Some(ssl_mode(self.tls))), ("sslrootcert", roots(self.tls, ["system", authority_file])), ("hostaddr", address.as_deref())];
        let parameters = parameters.into_iter().filter_map(|(name, value)| Some(format!("{name}={}", encoded(value?)))).join("&");
        let mut url = Url::parse(&format!("postgresql://{}:{}", self.host, self.reached_port()))?;
        let username = encoded(self.user).to_string();
        url.set_username(&username).and_then(|()| url.path_segments_mut().map(|mut path| _ = path.push(self.database))).map_err(|()| ParseError::EmptyHost)?;
        url.set_query(Some(&parameters));
        Ok(url)
    }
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

    pub fn parse(name: &str) -> (&str, Self) {
        let suffixed = [Self::Transaction, Self::Reading].into_iter().find_map(|access| Some((name.strip_suffix(access.suffix())?, access)));
        suffixed.unwrap_or((name, Self::Session))
    }

    pub fn name(self, database: &str) -> String { format!("{database}{}", self.suffix()) }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Session => "",
            Self::Transaction => "~tx",
            Self::Reading => "~ro",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedPool {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub database: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pool {
    PgBouncer { host: Host<String>, port: NonZero<u16> },
    Shared { host: Host<String>, port: NonZero<u16> },
    Routed,
    Named(BTreeMap<String, BTreeMap<String, NamedPool>>),
}

impl Pool {
    pub fn connection<'connection>(&'connection self, direct: Connection<'connection>, access: Access, named: &'connection str, principal: &str) -> Option<Connection<'connection>> {
        let pooled = |host, port: &NonZero<u16>, database| Connection { host, address: None, port: *port, database, ..direct };
        match (self, access) {
            (Self::Routed, _) => Some(Connection { database: named, ..direct }),
            (Self::Shared { host, port }, Access::Transaction | Access::Reading) => Some(pooled(host, port, named)),
            (Self::PgBouncer { host, port }, Access::Transaction) => Some(pooled(host, port, direct.database)),
            (Self::Named(databases), Access::Transaction) => databases.get(direct.database)?.get(principal).map(|NamedPool { host, port, database }| pooled(host, port, database)),
            (Self::Shared { .. }, Access::Session) | (Self::PgBouncer { .. } | Self::Named(_), Access::Session | Access::Reading) => Some(direct),
        }
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const LOOPBACK: &Host<String> = &Host::Ipv4(Ipv4Addr::LOCALHOST);
const UNENCRYPTED: &Transport = &Transport::Plain;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn ssl_mode(transport: &Transport) -> &'static str {
    match transport {
        Transport::Plain => "disable",
        Transport::Tls(Trust::Unverified) => "require",
        Transport::Tls(Trust::Server(_)) => "verify-ca",
        Transport::Tls(Trust::Public | Trust::Authority(_)) => "verify-full",
    }
}

pub(crate) const fn roots<'file>(transport: &Transport, [public, authority]: [&'file str; 2]) -> Option<&'file str> {
    match transport {
        Transport::Tls(Trust::Public) => Some(public),
        Transport::Tls(Trust::Authority(_) | Trust::Server(_)) => Some(authority),
        Transport::Tls(Trust::Unverified) | Transport::Plain => None,
    }
}

fn encoded(text: &str) -> PercentEncode<'_> {
    const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~').remove(b'/');
    utf8_percent_encode(text, RESERVED)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_reachability::paths::{Transport, Trust};
