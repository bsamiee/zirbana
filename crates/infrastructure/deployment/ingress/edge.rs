use core::time::Duration;
use std::collections::BTreeMap;

use bollard::models::ContainerCreateBody;
use futures::future::join_all;
use itertools::Itertools;
use reqwest::Url;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Domain;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::reference::{Address, Segment};
use zirbana::route::Edge;
use zirbana_accounts::{Observation, Recorded, Refusal};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::Zone;
use zirbana_docker::containers::health::Probe;
use zirbana_docker::{Docker, Project, projects};
use zirbana_edge::Connector;
use zirbana_edge::cloudflare::{CacheRules, Tunnels, check_certificate};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::{Addressed, Placement};
use zirbana_provisioning::execution::{Outputs, Step};

use super::gateway::{Entry, Gateway, proxy_name};
use crate::accounts::Accounts;
use crate::state::{Snapshot, object};
use crate::storage::refused;
use crate::suppliers::obtain;
use crate::{DeploymentError, FailureClass};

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
        Ok(if self.caches { self.cache_rules.respect_origin(host.as_ref(), owner).await } else { self.cache_rules.withdraw(host.as_ref(), owner).await }?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn tunnel_of(zone: &DnsZone) -> Address { Address::from(zone.id()).child(Segment::Tunnel) }

pub(crate) fn tunnels(named: &Environment) -> BTreeMap<Address, (&DnsZone, &cloudflare::Tunnel)> {
    let routes = named.routes.iter().rev().filter_map(|route| match (&route.edge, route.zone.as_ref().or(named.zone.as_ref())) {
        (Some(Edge::Tunnel(tunnel)), Some(zone)) => Some((tunnel_of(zone), (zone, tunnel))),
        _ => None,
    });
    routes.collect()
}

pub(crate) async fn uncertified(accounts: &Accounts, zones: &[Observation<Zone>], placement: &Placement) -> Vec<(Subject, DeploymentError)> {
    let tunnelled = placement.routes.iter().filter(|stated| matches!(stated.route.edge, Some(Edge::Tunnel(_)))).unique_by(|stated| &stated.address.fqdn);
    let checking = tunnelled.filter_map(|Addressed { address, .. }| {
        let (zone, domain) = (&address.zone, address.zone.id().domain().as_ref());
        let serving = zones.iter().find(|found| found.observed.serves(domain))?;
        Some(async move {
            let checked = async {
                let client = accounts.scope(zone.credential_scope()).cloudflare(zone.id())?;
                Ok::<_, DeploymentError>(check_certificate(&client, (&serving.identity.id, domain), address.fqdn.as_ref()).await?)
            };
            Some((Segment::Route(address.fqdn.clone()).into(), checked.await.err()?))
        })
    });
    join_all(checking).await.into_iter().flatten().collect()
}

pub(crate) async fn create(named: &Environment, accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let (zone, tunnel) = declared(named, address)?;
    let (tunnels, _) = accounts.edge(zone, tunnel).await?;
    let origin = &tunnel.origin;
    let (held, _) = obtain(&*tunnels, origin, state.acquired(address, origin)?, step, async |ordering| Ok(ordering.create(&*tunnels, ()).await?)).await?;
    object(step, &held, origin)
}

pub(super) async fn connected(
    gateway: &Gateway<'_>,
    observed: &projects::Observation,
    declared: &[(&Domain, &DnsZone, &Edge)],
    accounts: &Accounts,
    held: &Recorded,
    within: Duration,
) -> Result<Vec<(Domain, Entrance)>, DeploymentError> {
    let origin = Url::parse(&format!("http://{}:{}", gateway.name, Entry::Edge.port()));
    let origin = origin.map_err(|source| DeploymentError::foreign(FailureClass::Defect, source).during(format!("form the address of {}", gateway.name)))?;
    let origins = declared.iter().map(|(host, ..)| (host.to_string(), Some(origin.clone()))).collect();
    let connect = async |connector: Connector| {
        let body = ContainerCreateBody {
            cmd: Some(connector.arguments),
            env: Some(connector.environment.iter().map(|(name, value)| format!("{name}={}", value.expose_secret())).collect()),
            ..ContainerCreateBody::default()
        };
        let spec = gateway.service(&connector_name(&gateway.name, &held.identity.id), ServiceEngine::Cloudflared, Probe::default(), body);
        gateway.docker.converge_from(&spec, observed).await.map(drop).map_err(DeploymentError::from)
    };
    let Some(&(_, zone, Edge::Tunnel(tunnel))) = declared.first() else { return Ok(Vec::new()) };
    let (tunnels, cache_rules) = accounts.edge(zone, tunnel).await?;
    let hostname = Box::pin(tunnels.serve(held, &origins, within, connect)).await?;
    let entrance = |caches| Entrance { hostname: hostname.clone(), cache_rules: cache_rules.clone(), caches };
    Ok(declared.iter().map(|&(host, _, Edge::Tunnel(cloudflare::Tunnel { cache, .. }))| (host.clone(), entrance(*cache))).collect())
}

pub(crate) async fn find(named: &Environment, accounts: &Accounts, address: &Address, held: Option<Recorded>) -> Result<Option<String>, DeploymentError> {
    let Some(held) = held else { return Ok(None) };
    Ok(client(named, accounts, address).await?.recorded(&held).await?.map(|found| found.identity.id))
}

pub(crate) async fn remove<'docker>(
    (named, project): (&Environment, &Project),
    accounts: &Accounts,
    dockers: impl IntoIterator<Item = &'docker Docker>,
    held: &Recorded,
    step: &mut Step<'_, Address, DeploymentError>,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let connector = connector_name(&proxy_name(project), &held.identity.id);
    let stopped = join_all(dockers.into_iter().map(|docker| docker.stop_and_remove(&connector))).await;
    DeploymentError::all(stopped.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
    step.remove(&*client(named, accounts, address).await?, held).await?;
    Ok(Outputs::default())
}

pub(super) async fn withdraw(accounts: &Accounts, state: &Snapshot, zone: &DnsZone, host: &Domain) -> Result<(), DeploymentError> {
    let address = &tunnel_of(zone);
    let Some((held, recorded)) = state.held(address)?.zip(state.declared.as_deref()) else { return Ok(()) };
    let left = BTreeMap::from([(host.to_string(), None)]);
    match client(recorded, accounts, address).await?.change(&held, &left, Uuid::new_v4()).await {
        Err(gone) if gone.refusal() == Some(Refusal::Absent) => Ok(()),
        changed => Ok(changed.map(drop)?),
    }
}

fn declared<'named>(named: &'named Environment, address: &Address) -> Result<(&'named DnsZone, &'named cloudflare::Tunnel), DeploymentError> {
    tunnels(named).remove(address).ok_or_else(|| refused(address, "has no recorded declaration"))
}

fn connector_name(gateway: &str, tunnel: &str) -> String { format!("{gateway}-{tunnel}") }

async fn client(named: &Environment, accounts: &Accounts, address: &Address) -> Result<Tunnels, DeploymentError> {
    let (zone, tunnel) = declared(named, address)?;
    accounts.edge(zone, tunnel).await.map(|(tunnels, _)| tunnels)
}
