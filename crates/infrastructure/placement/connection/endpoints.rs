use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use url::Host;
use validated::Validated;
use zirbana::hosting::{ResourceKind, ServiceKind};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Tls {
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

pub(super) fn endpoint<'target>(
    category: ServiceKind,
    instance: &Name,
    engine: Option<ServiceEngine>,
    target: ServiceEndpoint<'target>,
    access: Access<'_>,
) -> Result<Cow<'target, HostedEndpoint>, PlanError> {
    let refused = |reason: String| PlanError::unconnected(service(instance), reason);
    let published = match target {
        ServiceEndpoint::Hosted(endpoint) => return Ok(Cow::Borrowed(endpoint)),
        ServiceEndpoint::Machine(published) => published,
    };
    let listening = ports(engine.ok_or_else(|| PlanError::unrecorded(instance))?);
    let outward = match (access, interface(category).routing) {
        (Access::Loopback, _) => Some(Host::Ipv4(Ipv4Addr::LOCALHOST)),
        (Access::Private { hosts, .. }, _) if let Some(&IpAddr::V4(address)) = hosts.get(instance) => Some(Host::Ipv4(address)),
        (Access::Private { hosts, .. }, _) if let Some(&IpAddr::V6(address)) = hosts.get(instance) => Some(Host::Ipv6(address)),
        (Access::Bridge { .. } | Access::Private { .. }, Routing::Direct) => None,
        (Access::Bridge { proxy: Some(proxy) } | Access::Private { proxy: Some(proxy), .. }, Routing::Proxied) => Some(Host::Domain(proxy.to_string())),
        (Access::Bridge { proxy: None } | Access::Private { proxy: None, .. }, Routing::Proxied) => return Err(refused("requires a proxy on this network".to_owned())),
    };
    let reached = |port: NonZero<u16>, container: String| match &outward {
        Some(host) => published.get(&port).map(|&port| (host.clone(), port)).ok_or(port),
        None => Ok((Host::Domain(container), port)),
    };
    let (server, pooler) = match listening {
        [] => return Err(refused(format!("gives no connection value for {category}"))),
        [server, poolers @ ..] => (reached(*server, instance.to_string()), poolers.first().map(|&port| reached(port, format!("{instance}-{POOLER}"))).transpose()),
    };
    let endpoint = Validated::from(server).map2(Validated::from(pooler), |(host, port), pooler| HostedEndpoint {
        host,
        port,
        pool: pooler.map(|(pooled, listens)| PostgresPool::Shared { host: pooled, port: listens }),
        reader: None,
        region: (category == ServiceKind::Resource(ResourceKind::Bucket)).then(|| REGION.to_owned()),
        tls: Tls::Disabled,
    });
    endpoint.ok().map(Cow::Owned).map_err(|missing| PlanError::unpublished(instance, missing.as_ref().as_slice()))
}
