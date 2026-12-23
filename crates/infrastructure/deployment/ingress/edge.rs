use std::collections::BTreeMap;
use std::io;

use bollard::models::ContainerCreateBody;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::Url;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Domain;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::route::Edge;
use zirbana_dns::{Name, RecordSet, Ttl, ZoneIdentity};
use zirbana_docker::Daemon;
use zirbana_edge::cache_rules::cloudflare::CacheRules;
use zirbana_edge::tunnels::cloudflare::Tunnels;
use zirbana_edge::tunnels::{Status, Tunnel};
use zirbana_placement::catalog::Member;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use super::gateway::{Entry, Gateway};
use super::{dns, observe_until};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::record::Deployed;

// --- [CONNECTORS] ----------------------------------------------------------------------

#[derive(Debug)]
struct Connector {
    token: SecretString,
    tunnel: Tunnel,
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
    for connector in prepared(gateway, routes, claim, revision, accounts).await? {
        let body = ContainerCreateBody {
            cmd: Some(["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into()),
            env: Some(vec![format!("TUNNEL_TOKEN={}", connector.token.expose_secret())]),
            ..ContainerCreateBody::default()
        };
        gateway.converge(daemon, &format!("{}-{}", gateway.name, connector.tunnel.id), Member::Cloudflared, body).await?;
        serve(gateway, &connector, claim, revision, accounts, deadline).await?;
    }
    Ok(())
}

async fn prepared(gateway: &Gateway<'_>, declared: &[(&Domain, &DnsZone, &Edge)], claim: &mut Claim<'_, Deployed>, revision: Revision, accounts: &Accounts) -> Result<Vec<Connector>, DeploymentError> {
    let project = gateway.project;
    let origin = Url::parse(&format!("http://{}:{}", gateway.name, Entry::Edge.port())).map_err(io::Error::other)?;
    let prepared = stream::iter(declared)
        .then(async |&(domain, zone, Edge::Tunnel(tunnel))| {
            let (tunnels, cache_rules) = route_clients(zone, tunnel, accounts).await?;
            Ok::<_, DeploymentError>(Route { host: domain.clone(), zone: zone.clone(), tunnels, cache_rules, caches: tunnel.cache })
        })
        .try_collect::<Vec<_>>()
        .await?;
    let groups = grouped::<_, _, Vec<_>>(prepared.into_iter().map(|route| (route.tunnels.account(), [route])));
    let mut connectors = Vec::new();
    for (account, routes) in groups {
        let Some(Route { tunnels, .. }) = routes.first() else { continue };
        let target = OperationTarget::Tunnel { account, name: project.to_string() };
        let previous = claim.state().journal().latest_where(&target, |id, operation| {
            id.action == OperationAction::Create && (!operation.receipts().is_empty() || !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. })))
        });
        let id = previous.map_or(OperationId { revision, target, action: OperationAction::Create }, |(id, _)| id.clone());
        let held = match previous.and_then(|(_, operation)| operation.receipts().last()) {
            Some(NativeReceipt::ProviderAllocation { identity, .. }) => Some(identity.parse::<Uuid>().map_err(io::Error::other)?),
            Some(_) => return Err(super::refused(gateway.owner.name(), "the recorded allocation belongs to a different resource")),
            None => None,
        };
        let resumed = previous.is_some();
        let request = claim.intend(&id, Timestamp::now(), None).await?;
        let native = request.to_string();
        let found = match held {
            Some(allocation) => Some(allocated(tunnels, allocation, &native).await?),
            None if resumed => tunnels.find(&native).await?,
            None => None,
        };
        let tunnel = match found {
            Some(tunnel) => tunnel,
            None => tunnels.create(&native).await?,
        };
        claim.complete(&id, allocation(&tunnel, account, &native), Timestamp::now()).await?;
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
    let target = Name::from_ascii(&connector.tunnel.hostname).map_err(io::Error::other)?;
    for Route { host, zone, cache_rules, caches, .. } in &connector.routes {
        let name = Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
        let record = RecordSet::cname(name, Ttl::Automatic, target.clone())?.proxied()?;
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

pub(crate) async fn repair(named: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, operation: &OperationId) -> Result<bool, DeploymentError> {
    let (OperationAction::Create, OperationTarget::Tunnel { account, .. }, Some(record)) = (operation.action, &operation.target, claim.state().journal().get(operation)) else { return Ok(false) };
    let native = record.request().to_string();
    let routes = named.routes.iter().filter_map(|route| match (&route.edge, route.zone.as_ref().or(named.zone.as_ref())) {
        (Some(Edge::Tunnel(tunnel)), Some(zone)) => Some((zone, tunnel)),
        _ => None,
    });
    let mut client = None;
    let mut failure = None;
    for (zone, tunnel) in routes {
        match route_clients(zone, tunnel, accounts).await {
            Ok((candidate, _)) if candidate.account() == *account => {
                client = Some(candidate);
                break;
            }
            Ok(_) => {}
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    let Some(client) = client else {
        return failure.map_or(Ok(false), Err);
    };
    let tunnel = match record.receipts().last() {
        Some(NativeReceipt::ProviderAllocation { identity, .. }) => {
            let id = identity.parse().map_err(io::Error::other)?;
            Some(allocated(&client, id, &native).await?)
        }
        None => client.find(&native).await?,
        Some(_) => return Ok(false),
    };
    let Some(tunnel) = tunnel else { return Ok(false) };
    claim.complete(operation, allocation(&tunnel, *account, &native), Timestamp::now()).await?;
    Ok(true)
}

async fn route_clients(zone: &DnsZone, tunnel: &cloudflare::Tunnel, accounts: &Accounts) -> Result<(Tunnels, CacheRules), DeploymentError> {
    let refused = |reason: &str| DeploymentError::Destination { name: zone.id().to_string(), reason: reason.to_owned() };
    let tunnels = Tunnels::connect(accounts.scope(tunnel.credential.as_ref()).cloudflare(zone.id())?).await?;
    let bound = accounts.zone_client(zone).await?;
    let ZoneIdentity::Cloudflare { account, zone: remote, .. } = &bound.zone().identity else {
        return Err(refused("Cloudflare proxies a tunnel's hostname from a Cloudflare zone alone"));
    };
    (account.parse() == Ok(tunnels.account())).ok_or_else(|| refused("Cloudflare proxies a tunnel's hostname from a zone of the tunnel's own account alone"))?;
    let rules = CacheRules::new(accounts.scope(zone.credential_scope()).cloudflare(zone.id())?, remote.clone());
    Ok((tunnels, rules))
}

async fn allocated(tunnels: &Tunnels, id: Uuid, name: &str) -> Result<Tunnel, DeploymentError> {
    tunnels
        .read(id)
        .await?
        .filter(|tunnel| tunnel.name == name)
        .ok_or_else(|| DeploymentError::Destination { name: name.to_owned(), reason: format!("the recorded tunnel {id} no longer exists under this name") })
}

fn allocation(tunnel: &Tunnel, account: Uuid, name: &str) -> NativeReceipt {
    NativeReceipt::ProviderAllocation { identity: tunnel.id.to_string(), receipt: serde_json::json!({ "account": account, "name": name }) }
}
