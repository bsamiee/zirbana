use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::BTreeMap;

use url::{Host, Url};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::values::View;
use zirbana_postgres::connection::{Pool, Tls};
use zirbana_postgres::installation::POOLER;

use super::Credential;
use crate::PlanError;
use crate::catalog::{Routing, ServiceEngine, interface, ports};
use crate::errors::{IssuedValue, service};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Access<'network> {
    Loopback,
    Bridge { proxy: Option<&'network Name> },
    Private { proxy: Option<&'network Name>, hosts: &'network BTreeMap<Name, IpAddr> },
    Host { hosts: &'network BTreeMap<Name, IpAddr>, trust: &'network str },
}

impl Access<'_> {
    pub const TRUST: &str = "/etc/ssl/";

    #[must_use]
    pub fn authorities(self, kept: &BTreeMap<Name, Serving<'_>>) -> BTreeMap<String, String> {
        let trusted = kept.iter().filter_map(|(name, served)| match served.endpoint {
            ServiceEndpoint::Database(DatabaseEndpoint { tls: Tls::Verified { authority }, .. })
            | ServiceEndpoint::KeyValue(zirbana_valkey::Endpoint { tls: zirbana_valkey::Tls::Authority(authority), .. }) => Some((self.authority(name), authority.clone())),
            ServiceEndpoint::Database(_) | ServiceEndpoint::KeyValue(_) | ServiceEndpoint::Bucket(_) | ServiceEndpoint::Machine(_) | ServiceEndpoint::Unselected => None,
        });
        trusted.collect()
    }

    #[must_use]
    pub fn authority(self, instance: &Name) -> String {
        let trust = match self {
            Self::Host { trust, .. } => trust,
            Self::Loopback | Self::Bridge { .. } | Self::Private { .. } => Self::TRUST,
        };
        format!("{trust}{instance}.pem")
    }

    pub(super) fn peer(self, view: View<'_>, workload: &Address, peers: &BTreeMap<Address, (Host<String>, NonZero<u16>)>) -> Result<(Host<String>, NonZero<u16>), PlanError> {
        if let Some(peer) = peers.get(workload) {
            return Ok(peer.clone());
        }
        let refused = |reason: &str| PlanError::unconnected(workload.clone().into(), reason);
        let listening = match workload.segments() {
            [Segment::App(app), Segment::Process(name)] => view.document.app(app).and_then(|app| {
                let process = app.process(name)?;
                Some((format!("{}.{name}", app.id.name()), app.serving_port(process)?, process.port))
            }),
            _ => {
                let mut containers = view.environment.map_or(&view.document.local.containers, |environment| &environment.containers).iter();
                containers.find(|container| Address::from(&container.id) == *workload).and_then(|container| Some((container.id.name().to_string(), container.port?, None)))
            }
        };
        let (alias, serving, published) = listening.ok_or_else(|| refused("is not declared with a port to listen on"))?;
        match self {
            Self::Bridge { .. } | Self::Private { .. } => Ok((Host::Domain(alias), serving)),
            Self::Host { .. } => published.map(|port| (Host::Ipv4(Ipv4Addr::LOCALHOST), port)).ok_or_else(|| refused("has no fixed port on this host. State its `port`")),
            Self::Loopback => Err(PlanError::unissued(workload.clone(), IssuedValue::Address)),
        }
    }

    pub fn sockets(
        self,
        category: ServiceKind,
        instance: &Name,
        engine: ServiceEngine,
        published: &BTreeMap<NonZero<u16>, NonZero<u16>>,
    ) -> Result<Option<Vec<(Host<String>, NonZero<u16>)>>, PlanError> {
        let (address, proxy) = match self {
            Self::Loopback => (Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), None),
            Self::Bridge { proxy } => (None, proxy),
            Self::Private { proxy, hosts } => (hosts.get(instance).copied(), proxy),
            Self::Host { hosts, .. } => (Some(hosts.get(instance).copied().unwrap_or_else(|| Ipv4Addr::LOCALHOST.into())), None),
        };
        let outward = match (address, interface(category).routing) {
            (Some(IpAddr::V4(address)), _) => Some(Host::Ipv4(address)),
            (Some(IpAddr::V6(address)), _) => Some(Host::Ipv6(address)),
            (None, Routing::Direct) => None,
            (None, Routing::Proxied) => {
                let proxy = proxy.ok_or_else(|| PlanError::unconnected(service(instance), "requires a proxy on this network"))?;
                Some(Host::Domain(proxy.to_string()))
            }
        };
        let containers = [instance.to_string(), format!("{instance}-{POOLER}")];
        let reached = ports(engine).iter().zip(containers).map(|(&listens, container)| match &outward {
            Some(host) => published.get(&listens).map(|&port| (host.clone(), port)),
            None => Some((Host::Domain(container), listens)),
        });
        Ok(reached.collect())
    }
}

#[derive(Debug, Clone)]
pub enum Endpoint {
    Database(DatabaseEndpoint),
    KeyValue(zirbana_valkey::Endpoint),
    Bucket(BucketEndpoint),
}

#[derive(Debug, Clone)]
pub struct DatabaseEndpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub tls: Tls,
    pub pool: Option<Pool>,
}

#[derive(Debug, Clone)]
pub struct BucketEndpoint {
    pub url: Url,
    pub region: String,
    pub is_virtual_hosted: bool = false,
    pub checksums: Checksums = Checksums::Required,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Checksums {
    #[display("WHEN_REQUIRED")]
    Required,
    #[display("WHEN_SUPPORTED")]
    Supported,
}

#[derive(Debug, Clone, Copy)]
pub enum ServiceEndpoint<'kept> {
    Machine(&'kept BTreeMap<NonZero<u16>, NonZero<u16>>),
    Database(&'kept DatabaseEndpoint),
    KeyValue(&'kept zirbana_valkey::Endpoint),
    Bucket(&'kept BucketEndpoint),
    Unselected,
}

impl<'kept> From<&'kept Endpoint> for ServiceEndpoint<'kept> {
    fn from(endpoint: &'kept Endpoint) -> Self {
        match endpoint {
            Endpoint::Database(endpoint) => Self::Database(endpoint),
            Endpoint::KeyValue(endpoint) => Self::KeyValue(endpoint),
            Endpoint::Bucket(endpoint) => Self::Bucket(endpoint),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Serving<'kept> {
    pub endpoint: ServiceEndpoint<'kept>,
    pub credentials: BTreeMap<&'kept str, Credential<'kept>>,
}
