use std::collections::BTreeMap;
use std::io;

use bollard::models::ContainerCreateBody;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Url;
use secrecy::ExposeSecret;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Domain;
use zirbana::provider::DnsZone;
use zirbana::route::Edge;
use zirbana_accounts::{Lookup, Observation, Progress, Recorded, Supplier};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::Zone;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_edge::cloudflare::{CacheRules, Tunnels};
use zirbana_edge::{Connector, Tunnel};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget, Revision};

use super::dns;
use super::gateway::{Entry, Gateway};
use crate::accounts::Accounts;
use crate::provisioning::{Provisioning, Steps, allocation, refused};
use crate::record::Deployed;
use crate::{DeploymentError, ownership};

// --- [CONNECTORS] ----------------------------------------------------------------------

#[derive(Debug)]
struct Connection {
    tunnel: Recorded,
    origins: BTreeMap<String, Option<Url>>,
    routes: Vec<Route>,
}

#[derive(Debug)]
struct Route {
    host: Domain,
    zone: DnsZone,
    tunnels: Tunnels,
    cache_rules: CacheRules,
    caches: bool,
}

pub(super) async fn published(
    gateway: &Gateway<'_>,
    daemon: &Daemon,
    routes: &[(&Domain, &DnsZone, &Edge)],
    (claim, revision): (&mut Claim<'_, Deployed>, Revision),
    accounts: &Accounts,
    deadline: Instant,
) -> Result<(), DeploymentError> {
    for connection in prepared(gateway, routes, &mut Provisioning { claim, revision, deadline: Some(deadline) }, accounts).await? {
        serve(gateway, daemon, &connection, (claim, revision), accounts, deadline).await?;
    }
    Ok(())
}

async fn prepared(gateway: &Gateway<'_>, declared: &[(&Domain, &DnsZone, &Edge)], run: &mut Provisioning<'_, '_>, accounts: &Accounts) -> Result<Vec<Connection>, DeploymentError> {
    let project = gateway.project;
    let origin = Url::parse(&format!("http://{}:{}", gateway.name, Entry::Edge.port())).map_err(io::Error::other)?;
    let prepared = stream::iter(declared)
        .then(async |&(domain, zone, Edge::Tunnel(tunnel))| {
            let (tunnels, cache_rules) = accounts.edge(zone, tunnel).await?;
            Ok::<_, DeploymentError>(Route { host: domain.clone(), zone: zone.clone(), tunnels, cache_rules, caches: tunnel.cache })
        })
        .try_collect::<Vec<_>>()
        .await?;
    let groups = grouped::<_, _, Vec<_>>(prepared.into_iter().map(|route| (route.tunnels.id(), [route])));
    let mut connections = Vec::new();
    for (account, routes) in groups {
        let Some(Route { tunnels, .. }) = routes.first() else { continue };
        let target = OperationTarget::Tunnel { account, name: project.to_string() };
        let Some(tunnel) = allocate(tunnels, &target, run).await? else { continue };
        let owner = allocation(run.state(), &target)?.map(|held| held.owner);
        let origins = routes.iter().map(|route| (route.host.to_string(), Some(origin.clone()))).collect();
        connections.push(Connection { tunnel: Recorded { identity: tunnel.identity, owner }, origins, routes });
    }
    Ok(connections)
}

async fn serve(
    gateway: &Gateway<'_>,
    daemon: &Daemon,
    connection: &Connection,
    (claim, revision): (&mut Claim<'_, Deployed>, Revision),
    accounts: &Accounts,
    deadline: Instant,
) -> Result<(), DeploymentError> {
    let Some(Route { tunnels, .. }) = connection.routes.first() else { return Ok(()) };
    let run = async |connector: Connector| {
        let body = ContainerCreateBody {
            cmd: Some(connector.arguments),
            env: Some(connector.environment.iter().map(|(name, value)| format!("{name}={}", value.expose_secret())).collect()),
            ..ContainerCreateBody::default()
        };
        gateway.converge(daemon, &connector_name(&gateway.name, &connection.tunnel.identity.id), ServiceEngine::Cloudflared, body).await
    };
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let served = Box::pin(tunnels.serve(&connection.tunnel, &connection.origins, Uuid::new_v4(), run, remaining())).await?;
    let owner = ownership::owner(gateway.project);
    for Route { host, zone, cache_rules, caches, .. } in &connection.routes {
        let record = RecordSet::parse(host.as_ref(), "CNAME", Ttl::Automatic, [served.observed.hostname.as_str()])?.proxied()?;
        if *caches {
            cache_rules.respect_origin(host.as_ref(), owner).await?;
        } else {
            cache_rules.delete(host.as_ref(), owner).await?;
        }
        dns::published((gateway.project, gateway.owner), (host, zone), dns::Destination::Records(vec![record]), claim, revision, accounts, remaining()).await?;
    }
    Ok(())
}

async fn allocate(tunnels: &Tunnels, target: &OperationTarget, run: &mut Provisioning<'_, '_>) -> Result<Option<Observation<Tunnel>>, DeploymentError> {
    let steps = Steps::of(async |lookup| read(tunnels, lookup).await, |found, _| found.is_some(), async |_, request| Ok(tunnels.create((), request).await?), async |_| Ok(Progress::Finished));
    run.ensure((target, OperationAction::Create, false), steps).await
}

async fn read(tunnels: &Tunnels, lookup: Option<Lookup<'_>>) -> Result<Option<Observation<Tunnel>>, DeploymentError> {
    match lookup {
        Some(lookup) => Ok(tunnels.read(lookup).await?),
        None => Ok(None),
    }
}

pub(crate) async fn find(named: &Environment, accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<(Tunnels, Observation<Tunnel>)>, DeploymentError> {
    let (OperationTarget::Tunnel { account, .. }, Some(held)) = (target, allocation(state, target)?) else { return Ok(None) };
    let client = account_client(named, accounts, *account).await?.ok_or_else(|| refused(target, "has no recorded declaration"))?;
    Ok(read(&client, Some(held.lookup())).await?.map(|tunnel| (client, tunnel)))
}

pub(crate) async fn remove<'docker>(
    (named, project): (&Environment, &Project),
    accounts: &Accounts,
    dockers: impl IntoIterator<Item = &'docker Docker>,
    target: &OperationTarget,
    run: &mut Provisioning<'_, '_>,
) -> Result<OperationId, DeploymentError> {
    let Some((tunnels, tunnel)) = find(named, accounts, run.state(), target).await? else {
        let id = run.operation(target, OperationAction::Retire);
        return run.forget(target).await.map(|()| id);
    };
    let connector = connector_name(&super::gateway::proxy_name(project), &tunnel.identity.id);
    for docker in dockers {
        if docker.container(&connector).await?.is_some() {
            docker.stop_and_remove(&connector).await?;
        }
    }
    let held = Recorded { owner: allocation(run.state(), target)?.map(|held| held.owner), identity: tunnel.identity.clone() };
    let steps = Steps::of(
        async |_| Ok(tunnels.read(Lookup::Id(&tunnel.identity.id)).await?),
        |found, _| found.is_none(),
        async |_, request| Ok(tunnels.remove(&held, request).await?),
        async |_| Ok(Progress::Finished),
    );
    run.retire(target, steps).await
}

pub(super) async fn withdraw((named, project): (&Environment, &Project), accounts: &Accounts, state: &Snapshot<Deployed>, authority: &Observation<Zone>, host: &Domain) -> Result<(), DeploymentError> {
    let Some(account) = authority.observed.account.as_deref().and_then(|account| account.parse().ok()) else { return Ok(()) };
    let Some(held) = allocation(state, &OperationTarget::Tunnel { account, name: project.to_string() })? else { return Ok(()) };
    let Some(tunnels) = account_client(named, accounts, account).await? else { return Ok(()) };
    match read(&tunnels, Some(held.lookup())).await? {
        Some(tunnel) => {
            let recorded = Recorded { identity: tunnel.identity, owner: Some(held.owner) };
            Ok(tunnels.change(&recorded, &BTreeMap::from([(host.to_string(), None)]), Uuid::new_v4()).await.map(drop)?)
        }
        None => Ok(()),
    }
}

fn connector_name(gateway: &str, tunnel: &str) -> String { format!("{gateway}-{tunnel}") }

pub(crate) async fn account_client(named: &Environment, accounts: &Accounts, account: Uuid) -> Result<Option<Tunnels>, DeploymentError> {
    let routes = named.routes.iter().filter_map(|route| match (&route.edge, route.zone.as_ref().or(named.zone.as_ref())) {
        (Some(Edge::Tunnel(tunnel)), Some(zone)) => Some((zone, tunnel)),
        _ => None,
    });
    let mut failure = None;
    for (zone, tunnel) in routes {
        match accounts.edge(zone, tunnel).await {
            Ok((candidate, _)) if candidate.id() == account => return Ok(Some(candidate)),
            Ok(_) => {}
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(None), Err)
}

pub(crate) async fn repair(named: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let (OperationAction::Create, OperationTarget::Tunnel { account, .. }) = (id.action, &id.target) else { return Ok(false) };
    let Some(client) = account_client(named, accounts, *account).await? else { return Ok(false) };
    Ok(allocate(&client, &id.target, &mut Provisioning { claim, revision: id.revision, deadline: None }).await?.is_some())
}
