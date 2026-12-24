use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use bollard::models::ContainerCreateBody;
use reqwest::Url;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Domain;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::reference::{Address, Segment};
use zirbana::route::Edge;
use zirbana_accounts::{Lookup, Recorded};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_docker::{Docker, Project, projects};
use zirbana_edge::Connector;
use zirbana_edge::cloudflare::{CacheRules, Tunnels};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::execution::{Outputs, Step};

use super::gateway::{Entry, Gateway, proxy_name};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::state::{Snapshot, object};
use crate::storage::refused;
use crate::suppliers::obtain;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Entrance {
    hostname: String,
    cache_rules: CacheRules,
    caches: bool,
}

impl Entrance {
    pub(super) fn record(&self, host: &Domain) -> Result<RecordSet, DeploymentError> { Ok(RecordSet::parse(host.as_ref(), "CNAME", Ttl::Automatic, [self.hostname.as_str()])?.proxied()?) }

    pub(super) async fn cache(&self, host: &Domain, owner: Uuid) -> Result<(), DeploymentError> {
        Ok(if self.caches { self.cache_rules.respect_origin(host.as_ref(), owner).await.map(drop) } else { self.cache_rules.withdraw(host.as_ref(), owner).await }?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn tunnel_of(zone: &DnsZone) -> Address { Address::from(zone.id()).child(Segment::Tunnel) }

pub(crate) fn tunnels(named: &Environment) -> BTreeMap<Address, (&DnsZone, &cloudflare::Tunnel)> {
    let routes = named.routes.iter().filter_map(|route| match (&route.edge, route.zone.as_ref().or(named.zone.as_ref())) {
        (Some(Edge::Tunnel(tunnel)), Some(zone)) => Some((tunnel_of(zone), (zone, tunnel))),
        _ => None,
    });
    routes.collect()
}

pub(crate) async fn create(named: &Environment, accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let tunnels = client(named, accounts, address).await?;
    let origin = &declared(named, address)?.1.origin;
    let (held, _) = obtain(&*tunnels, (address, origin, state.acquired(address, origin)?), step, async |ordering| Ok(ordering.create(&*tunnels, ()).await?)).await?;
    Ok(object(&held, origin)?)
}

pub(super) async fn connected(
    (gateway, observed): (&Gateway<'_>, &projects::Observation),
    declared: &[(&Domain, &DnsZone, &Edge)],
    accounts: &Accounts,
    held: &Recorded,
    within: Duration,
) -> Result<Vec<(Domain, Entrance)>, DeploymentError> {
    let origin = Url::parse(&format!("http://{}:{}", gateway.name, Entry::Edge.port())).map_err(io::Error::other)?;
    let origins = declared.iter().map(|(host, ..)| (host.to_string(), Some(origin.clone()))).collect();
    let connect = async |connector: Connector| {
        let body = ContainerCreateBody {
            cmd: Some(connector.arguments),
            env: Some(connector.environment.iter().map(|(name, value)| format!("{name}={}", value.expose_secret())).collect()),
            ..ContainerCreateBody::default()
        };
        gateway.converge(observed, &connector_name(&gateway.name, &held.identity.id), ServiceEngine::Cloudflared, body).await.map(drop)
    };
    let Some(&(_, zone, Edge::Tunnel(tunnel))) = declared.first() else { return Ok(Vec::new()) };
    let (tunnels, cache_rules) = accounts.edge(zone, tunnel).await?;
    let served = Box::pin(tunnels.serve(held, &origins, Uuid::new_v4(), connect, within)).await?;
    let entrance = |caches| Entrance { hostname: served.observed.hostname.clone(), cache_rules: cache_rules.clone(), caches };
    Ok(declared.iter().map(|&(host, _, Edge::Tunnel(cloudflare::Tunnel { cache, .. }))| (host.clone(), entrance(*cache))).collect())
}

pub(crate) async fn find(named: &Environment, accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<Option<String>, DeploymentError> {
    let Some(held) = state.held(address)? else { return Ok(None) };
    Ok(client(named, accounts, address).await?.read(Lookup::Id(&held.identity.id)).await?.map(|found| found.identity.id))
}

pub(crate) async fn remove<'docker>(
    (named, project): (&Environment, &Project),
    accounts: &Accounts,
    dockers: impl IntoIterator<Item = &'docker Docker>,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address.clone();
    let held = state.held(address)?.ok_or_else(|| refused(address, "has no recorded native identity"))?;
    let connector = connector_name(&proxy_name(project), &held.identity.id);
    for docker in dockers {
        if docker.container(&connector).await?.is_some() {
            docker.stop_and_remove(&connector).await?;
        }
    }
    step.remove(&*client(named, accounts, address).await?, &held).await?;
    Ok(Outputs::default())
}

pub(super) async fn withdraw(named: &Environment, accounts: &Accounts, state: &Snapshot, zone: &DnsZone, host: &Domain) -> Result<(), DeploymentError> {
    let address = &tunnel_of(zone);
    let Some(held) = state.held(address)?.filter(|_| tunnels(named).contains_key(address)) else { return Ok(()) };
    let tunnels = client(named, accounts, address).await?;
    if tunnels.read(Lookup::Id(&held.identity.id)).await?.is_some() {
        tunnels.change(&held, &BTreeMap::from([(host.to_string(), None)]), Uuid::new_v4()).await?;
    }
    Ok(())
}

fn declared<'named>(named: &'named Environment, address: &Address) -> Result<(&'named DnsZone, &'named cloudflare::Tunnel), DeploymentError> {
    tunnels(named).remove(address).ok_or_else(|| refused(address, "has no recorded declaration"))
}

fn connector_name(gateway: &str, tunnel: &str) -> String { format!("{gateway}-{tunnel}") }

async fn client(named: &Environment, accounts: &Accounts, address: &Address) -> Result<Tunnels, DeploymentError> {
    let (zone, tunnel) = declared(named, address)?;
    accounts.edge(zone, tunnel).await.map(|(tunnels, _)| tunnels)
}
