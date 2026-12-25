use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use url::Host;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;

use super::Credential;
use crate::PlanError;
use crate::catalog::{REGION, Routing, ServiceEngine, interface, ports};
use crate::errors::service;
use crate::postgres::POOLER;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Access<'network> {
    Loopback,
    Bridge { proxy: Option<&'network Name> },
    Private { proxy: Option<&'network Name>, hosts: &'network BTreeMap<Name, IpAddr> },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, derive_more::Display)]
pub enum Tls {
    #[default]
    #[display("disable")]
    Disabled,
    #[display("require")]
    Require,
    #[display("verify-full")]
    VerifyFull,
}

#[derive(Debug, Clone)]
pub struct HostedEndpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub pool: Option<PostgresPool>,
    pub reader: Option<(Host<String>, NonZero<u16>)>,
    pub region: Option<String>,
    pub tls: Tls,
}

#[derive(Debug, Clone)]
pub enum PostgresPool {
    Shared { host: Host<String>, port: NonZero<u16> },
    Named(BTreeMap<String, BTreeMap<String, NamedPool>>),
}

#[derive(Debug, Clone)]
pub struct NamedPool {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub database: String,
}

impl PostgresPool {
    pub(super) fn endpoint<'pool>(&'pool self, database: &'pool str, user: &str) -> Option<(&'pool Host<String>, NonZero<u16>, &'pool str)> {
        match self {
            Self::Shared { host, port } => Some((host, *port, database)),
            Self::Named(databases) => databases.get(database)?.get(user).map(|pool| (&pool.host, pool.port, pool.database.as_str())),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ServiceEndpoint<'kept> {
    Machine(&'kept BTreeMap<NonZero<u16>, NonZero<u16>>),
    Hosted(&'kept HostedEndpoint),
}

#[derive(Debug, Clone)]
pub struct Serving<'kept> {
    pub endpoint: ServiceEndpoint<'kept>,
    pub credentials: BTreeMap<&'kept str, Credential<'kept>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn ip_host(address: IpAddr) -> Host<String> {
    match address {
        IpAddr::V4(address) => Host::Ipv4(address),
        IpAddr::V6(address) => Host::Ipv6(address),
    }
}

pub(super) fn endpoint<'target>(
    category: ServiceKind,
    instance: &Name,
    engine: Option<ServiceEngine>,
    target: ServiceEndpoint<'target>,
    access: Access<'_>,
) -> Result<Cow<'target, HostedEndpoint>, PlanError> {
    let refused = |reason: String| PlanError::unconnected(service(instance), reason);
    let (published, engine) = match (target, engine) {
        (ServiceEndpoint::Hosted(endpoint), _) => return Ok(Cow::Borrowed(endpoint)),
        (ServiceEndpoint::Machine(published), Some(engine)) => (published, engine),
        (ServiceEndpoint::Machine(_), None) => return Err(refused(format!("gives no connection value for {category}"))),
    };
    let (proxy, remote) = match access {
        Access::Private { proxy, hosts } => (proxy, hosts.get(instance).copied().map(ip_host)),
        Access::Bridge { proxy } => (proxy, None),
        Access::Loopback => (None, Some(Host::Ipv4(Ipv4Addr::LOCALHOST))),
    };
    let bridge = remote.is_none() && interface(category).routing == Routing::Direct;
    let host = match (remote, proxy) {
        (Some(host), _) => host,
        (None, _) if bridge => Host::Domain(instance.to_string()),
        (None, Some(proxy)) => Host::Domain(proxy.to_string()),
        (None, None) => return Err(refused("requires a proxy on this network".to_owned())),
    };
    let reached = ports(engine).iter().map(|port| if bridge { Ok(*port) } else { published.get(port).copied().ok_or(*port) });
    let (reached, missing): (Vec<_>, Vec<_>) = reached.partition_result();
    match (reached.as_slice(), missing.as_slice()) {
        ([port, poolers @ ..], []) => {
            let pooler = if bridge { Host::Domain(format!("{instance}-{POOLER}")) } else { host.clone() };
            let pool = poolers.first().map(|&listening| PostgresPool::Shared { host: pooler, port: listening });
            let region = (engine == ServiceEngine::Seaweedfs).then(|| REGION.to_owned());
            Ok(Cow::Owned(HostedEndpoint { host, port: *port, pool, reader: None, region, tls: Tls::Disabled }))
        }
        ([], []) => Err(refused(format!("gives no connection value for {category}"))),
        (_, missing) => Err(PlanError::unpublished(instance, missing)),
    }
}
