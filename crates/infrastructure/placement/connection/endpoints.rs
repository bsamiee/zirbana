use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::BTreeMap;

use url::Host;
use validated::Validated;
use zirbana::errors::Subject;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana_postgres::installation::POOLER;

use super::Credential;
use crate::PlanError;
use crate::catalog::{REGION, Routing, ServiceEngine, interface, ports};
use crate::errors::service;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Access<'network> {
    Loopback,
    Bridge { proxy: Option<&'network Name> },
    Private { proxy: Option<&'network Name>, hosts: &'network BTreeMap<Name, IpAddr> },
    Host { hosts: &'network BTreeMap<Name, IpAddr>, project: &'network str },
}

impl Access<'_> {
    pub(super) fn authority(self, instance: &Name) -> String {
        match self {
            Self::Host { project, .. } => format!("/etc/ssl/{project}.{instance}.pem"),
            _ => format!("/etc/ssl/{instance}.pem"),
        }
    }

    pub(super) fn process(self, document: &Document, reference: &ProcessReference, hosts: &BTreeMap<ProcessReference, Host<String>>) -> Result<(Host<String>, NonZero<u16>), PlanError> {
        let refused = |reason: &str| PlanError::unconnected(Subject::from(reference), reason);
        let app = document.apps.iter().find(|app| app.id == reference.app);
        let listening = app.and_then(|app| app.process(&reference.process).and_then(|process| Some((app.serving_port(process)?, process.port))));
        let (serving, published) = listening.ok_or_else(|| refused("is no declared process that listens on a port"))?;
        match (hosts.get(reference), self) {
            (Some(host), _) => Ok((host.clone(), serving)),
            (None, Self::Loopback | Self::Host { .. }) => published.map(|port| (Host::Ipv4(Ipv4Addr::LOCALHOST), port)).ok_or_else(|| refused("has no fixed port on this computer. State its `port`")),
            (None, Self::Bridge { .. } | Self::Private { .. }) => Ok((Host::Domain(reference.hostname().to_string()), serving)),
        }
    }

    pub(super) fn service(self, category: ServiceKind, instance: &Name, engine: ServiceEngine, published: &BTreeMap<NonZero<u16>, NonZero<u16>>) -> Result<HostedEndpoint, PlanError> {
        let refused = |reason: String| PlanError::unconnected(service(instance), reason);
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
            (None, Routing::Proxied) => Some(Host::Domain(proxy.ok_or_else(|| refused("requires a proxy on this network".to_owned()))?.to_string())),
        };
        let containers = [instance.to_string(), format!("{instance}-{POOLER}")];
        let reached = ports(engine).iter().zip(containers).map(|(&listens, container)| match &outward {
            Some(host) => published.get(&listens).map(|&port| (host.clone(), port)).ok_or(listens),
            None => Ok((Host::Domain(container), listens)),
        });
        let reached = reached.collect::<Validated<Vec<_>, _>>().ok().map_err(|missing| PlanError::unpublished(instance, missing.as_ref().as_slice()))?;
        let mut reached = reached.into_iter();
        let (host, port) = reached.next().ok_or_else(|| refused(format!("gives no connection value for {category}")))?;
        let pool = reached.next().map(|(pooler, listens)| PostgresPool::Shared { host: pooler, port: listens });
        Ok(HostedEndpoint { host, port, pool, reader: None, region: Some(REGION.to_owned()), tls: Tls::Disabled })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tls {
    Disabled,
    Require,
    Verified { authority: String },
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
