use core::{fmt, iter, net::IpAddr, num::NonZero};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Host;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Export {
    #[serde(with = "HostText")]
    #[schemars(with = "String")]
    pub host: Host,
    pub path: String,
    pub version: Version,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connections: Option<NonZero<u16>> = None,
    #[serde(flatten)]
    pub locality: Locality = Locality { .. },
    pub transport: Transport,
}

impl Export {
    pub fn nearest(exports: impl IntoIterator<Item = Self>, client: &Locality) -> Option<Self> {
        let reachable = exports.into_iter().filter(|export| !are_apart(export.locality.network.as_deref(), client.network.as_deref()));
        reachable.min_by_key(|export| are_apart(export.locality.zone.as_deref(), client.zone.as_deref()))
    }

    pub fn source(&self) -> impl fmt::Display { fmt::from_fn(move |formatter| write!(formatter, "{}:{}", self.host, self.path)) }

    pub const fn address(&self) -> Option<IpAddr> {
        match self.host {
            Host::Ipv4(address) => Some(IpAddr::V4(address)),
            Host::Ipv6(address) => Some(IpAddr::V6(address)),
            Host::Domain(_) => None,
        }
    }

    pub fn options(&self, connections: NonZero<u16>) -> impl Iterator<Item = String> {
        let connections = self.connections.map_or(connections, |most| most.min(connections));
        let encryption = self.transport.encryption().map(|authentication| format!("xprtsec={authentication}"));
        iter::chain([format!("vers={}", self.version)], (connections > NonZero::<u16>::MIN).then(|| format!("nconnect={connections}"))).chain(encryption)
    }
}

serde_with::serde_conv!(HostText, Host, ToString::to_string, |text: String| Host::parse(&text));

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Locality {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String> = None,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, JsonSchema)]
pub enum Version {
    #[display("4")]
    #[serde(rename = "4")]
    #[schemars(description = "The highest minor version of NFS 4 that the client and the server both speak.")]
    Negotiated,
    #[display("4.1")]
    #[serde(rename = "4.1")]
    V4_1,
    #[display("4.2")]
    #[serde(rename = "4.2")]
    V4_2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Transport {
    #[display("{network}")]
    Plain { network: Network },
    #[display("encrypted with TLS")]
    Rpc {
        authentication: Authentication,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority: Option<String>,
    },
    #[display("encrypted with TLS")]
    Tunnel(Tunnel),
}

impl Transport {
    pub const fn encryption(&self) -> Option<Authentication> {
        match self {
            Self::Rpc { authentication, .. } => Some(*authentication),
            Self::Plain { .. } | Self::Tunnel(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tunnel {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<String> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Network {
    #[display("a mesh encrypts the path to the server")]
    Mesh,
    #[display("files cross the network of the supplier unencrypted")]
    Supplier,
    #[display("files cross an open network unencrypted")]
    Open,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Authentication {
    #[display("mtls")]
    Mutual,
    #[display("tls")]
    Server,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn are_apart(served: Option<&str>, client: Option<&str>) -> bool { served.zip(client).is_some_and(|(served, client)| !served.eq_ignore_ascii_case(client)) }
