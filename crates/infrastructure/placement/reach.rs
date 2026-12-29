use core::net::IpAddr;
use core::{fmt, num::NonZero};
use std::collections::BTreeSet;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana::reference::EnvironmentAddress;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkIdentity {
    Mesh(String),
    #[display("{provider} {id}")]
    Cloud {
        provider: String,
        id: String,
        immutable: String,
    },
}

impl NetworkIdentity {
    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Mesh(one), Self::Mesh(two)) => one == two,
            (Self::Cloud { provider, immutable, .. }, Self::Cloud { provider: other, immutable: held, .. }) => provider == other && immutable.eq_ignore_ascii_case(held),
            (Self::Mesh(_), Self::Cloud { .. }) | (Self::Cloud { .. }, Self::Mesh(_)) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Interface {
    pub address: IpAddr,
    pub range: IpNet,
    pub network: Option<NetworkIdentity>,
    pub peers: BTreeSet<NetworkIdentity>,
}

impl Interface {
    fn reaches(&self, other: &Self) -> bool {
        let is_joined = match (&self.network, &other.network) {
            (Some(near), Some(far)) => near.is_same(far) || self.peers.iter().any(|peer| peer.is_same(far)) || other.peers.iter().any(|peer| peer.is_same(near)),
            (None, _) | (_, None) => self.range.contains(&other.address) && other.range.contains(&self.address),
        };
        is_joined && self.address != other.address && self.address.is_ipv4() == other.address.is_ipv4()
    }
}

impl fmt::Display for Interface {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.address)?;
        Some(self.range).filter(|range| range.prefix_len() < range.max_prefix_len()).iter().try_for_each(|range| write!(out, " in {range}"))?;
        self.network.iter().try_for_each(|network| write!(out, " of {network}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub key: String,
    pub interfaces: BTreeSet<Interface>,
}

impl Host {
    #[must_use]
    pub fn is_same(&self, other: &Self) -> bool { self.key == other.key }

    pub fn links<'host>(&'host self, other: &'host Self) -> impl Iterator<Item = (&'host Interface, &'host Interface)> {
        self.interfaces.iter().cartesian_product(&other.interfaces).filter(|(near, far)| near.reaches(far))
    }

    pub fn reached<'endpoint>(&self, endpoints: &'endpoint [Endpoint], (consumer, from): (&EnvironmentAddress, &Self), reader: Reader) -> Result<NEVec<&'endpoint Endpoint>, Gap> {
        let (is_local, links) = (self.is_same(from), self.links(from).collect::<Vec<_>>());
        let is_open = |endpoint: &&Endpoint| match (&endpoint.path, reader) {
            (Path::Loopback, Reader::Daemon) => is_local,
            (Path::Bridge { consumers }, Reader::Container) => is_local && consumers.contains(consumer),
            (Path::Private { address, admits }, _) => {
                let mut sources = links.iter().filter(|(near, _)| !is_local && near.address == *address).map(|(_, far)| far.address);
                sources.any(|source| admits.as_ref().is_none_or(|admits| admits.iter().any(|range| range.contains(&source))))
            }
            (Path::Loopback, Reader::Container) | (Path::Bridge { .. }, Reader::Daemon) => false,
        };
        let gap = if is_local || !links.is_empty() { Gap::Closed } else { Gap::Apart };
        NEVec::try_from_vec(endpoints.iter().filter(is_open).collect()).ok_or(gap)
    }
}

// --- [ENDPOINTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    Container,
    Daemon,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Path {
    Loopback,
    Bridge { consumers: BTreeSet<EnvironmentAddress> },
    Private { address: IpAddr, admits: Option<BTreeSet<IpNet>> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub path: Path,
    pub sockets: Vec<(url::Host<String>, NonZero<u16>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    Closed,
    Apart,
}
