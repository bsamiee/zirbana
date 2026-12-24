use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::models::ContainerCreateBody;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Url;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Domain;
use zirbana::provider::DnsZone;
use zirbana::route::Edge;
use zirbana_accounts::Progress;
use zirbana_compute::Lookup;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::Zone;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_edge::cloudflare::{CacheRules, Tunnels};
use zirbana_edge::{Status, Tunnel};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget, Revision};

use super::gateway::{Entry, Gateway};
use super::{dns, observe_until};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::provisioning::{Provisioning, Steps, allocation, refused, submission};
use crate::record::Deployed;

// --- [CONNECTORS] ----------------------------------------------------------------------

#[derive(Debug)]
struct Connector {
    token: SecretString,
    tunnel: Tunnel<Uuid>,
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
    for connector in prepared(gateway, routes, &mut Provisioning { claim, revision, deadline: Some(deadline) }, accounts).await? {
        let body = ContainerCreateBody {
            cmd: Some(["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into()),
            env: Some(vec![format!("TUNNEL_TOKEN={}", connector.token.expose_secret())]),
            ..ContainerCreateBody::default()
        };
        gateway.converge(daemon, &connector_name(&gateway.name, connector.tunnel.id), ServiceEngine::Cloudflared, body).await?;
        serve(gateway, &connector, claim, revision, accounts, deadline).await?;
    }
    Ok(())
}

async fn prepared(gateway: &Gateway<'_>, declared: &[(&Domain, &DnsZone, &Edge)], run: &mut Provisioning<'_, '_>, accounts: &Accounts) -> Result<Vec<Connector>, DeploymentError> {
    let project = gateway.project;
    let origin = Url::parse(&format!("http://{}:{}", gateway.name, Entry::Edge.port())).map_err(io::Error::other)?;
    let prepared = stream::iter(declared)
        .then(async |&(domain, zone, Edge::Tunnel(tunnel))| {
            let (tunnels, cache_rules) = accounts.edge(zone, tunnel).await?;
            Ok::<_, DeploymentError>(Route { host: domain.clone(), zone: zone.clone(), tunnels, cache_rules, caches: tunnel.cache })
        })
        .try_collect::<Vec<_>>()
        .await?;
    let groups = grouped::<_, _, Vec<_>>(prepared.into_iter().map(|route| (route.tunnels.account(), [route])));
    let mut connectors = Vec::new();
    for (account, routes) in groups {
        let Some(Route { tunnels, .. }) = routes.first() else { continue };
        let target = OperationTarget::Tunnel { account, name: project.to_string() };
        let Some(tunnel) = allocate(tunnels, &target, run).await? else { continue };
        let origins = routes.iter().map(|route| (route.host.to_string(), origin.clone())).collect::<BTreeMap<_, _>>();
        tunnels.update(tunnel.id, &origins).await?;
        let token = tunnels.token(tunnel.id).await?;
        connectors.push(Connector { token, tunnel, routes });
    }
    Ok(connectors)
}

async fn serve(gateway: &Gateway<'_>, connector: &Connector, claim: &mut Claim<'_, Deployed>, revision: Revision, accounts: &Accounts, deadline: Instant) -> Result<(), DeploymentError> {
    let Some(Route { tunnels, .. }) = connector.routes.first() else { return Ok(()) };
    observe_until(deadline, async || Ok(tunnels.read(connector.tunnel.id).await?.is_some_and(|tunnel| tunnel.status == Status::Healthy).then_some(()))).await?;
    let owner = gateway.project.to_string();
    for Route { host, zone, cache_rules, caches, .. } in &connector.routes {
        let record = RecordSet::parse(host.as_ref(), "CNAME", Ttl::Automatic, [connector.tunnel.hostname.as_str()])?.proxied()?;
        if *caches {
            cache_rules.respect_origin(host.as_ref(), &owner).await?;
        } else {
            cache_rules.delete(host.as_ref(), &owner).await?;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        dns::published((gateway.project, gateway.owner), (host, zone), dns::Destination::Records(vec![record]), claim, revision, accounts, remaining).await?;
    }
    Ok(())
}

async fn allocate(tunnels: &Tunnels, target: &OperationTarget, run: &mut Provisioning<'_, '_>) -> Result<Option<Tunnel<Uuid>>, DeploymentError> {
    let steps = Steps::of(
        async |lookup| read(tunnels, lookup).await,
        |found, _| found.is_some(),
        async |_, request| Ok(submission(tunnels.create(&request.to_string()).await?.id.to_string(), None)),
        async |_| Ok(Progress::Finished),
    );
    run.ensure((target, OperationAction::Create, false), steps).await
}

async fn read(tunnels: &Tunnels, lookup: Option<Lookup<'_>>) -> Result<Option<Tunnel<Uuid>>, DeploymentError> {
    Ok(match lookup {
        None => None,
        Some(Lookup::Id(id)) => tunnels.read(id.parse().map_err(io::Error::other)?).await?,
        Some(Lookup::Owner(owner)) => tunnels.find(&owner.to_string()).await?,
    })
}

pub(crate) async fn find(named: &Environment, accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<(Tunnels, Tunnel<Uuid>)>, DeploymentError> {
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
    let connector = connector_name(&super::gateway::proxy_name(project), tunnel.id);
    for docker in dockers {
        if docker.container(&connector).await?.is_some() {
            docker.stop_and_remove(&connector).await?;
        }
    }
    let steps = Steps::of(
        async |_| Ok(tunnels.read(tunnel.id).await?),
        |found, _| found.is_none(),
        async |_, _| {
            tunnels.delete(tunnel.id).await?;
            Ok(submission(None, None))
        },
        async |_| Ok(Progress::Finished),
    );
    run.retire(target, steps).await
}

pub(super) async fn withdraw((named, project): (&Environment, &Project), accounts: &Accounts, state: &Snapshot<Deployed>, authority: &Zone, host: &Domain) -> Result<(), DeploymentError> {
    let Some(account) = authority.account.as_deref().and_then(|account| account.parse().ok()) else { return Ok(()) };
    let Some(held) = allocation(state, &OperationTarget::Tunnel { account, name: project.to_string() })? else { return Ok(()) };
    let Some(tunnels) = account_client(named, accounts, account).await? else { return Ok(()) };
    match read(&tunnels, Some(held.lookup())).await? {
        Some(tunnel) => Ok(tunnels.withdraw(tunnel.id, &BTreeSet::from([host.to_string()])).await.map(drop)?),
        None => Ok(()),
    }
}

fn connector_name(gateway: &str, tunnel: Uuid) -> String { format!("{gateway}-{tunnel}") }

pub(crate) async fn account_client(named: &Environment, accounts: &Accounts, account: Uuid) -> Result<Option<Tunnels>, DeploymentError> {
    let routes = named.routes.iter().filter_map(|route| match (&route.edge, route.zone.as_ref().or(named.zone.as_ref())) {
        (Some(Edge::Tunnel(tunnel)), Some(zone)) => Some((zone, tunnel)),
        _ => None,
    });
    let mut failure = None;
    for (zone, tunnel) in routes {
        match accounts.edge(zone, tunnel).await {
            Ok((candidate, _)) if candidate.account() == account => return Ok(Some(candidate)),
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
