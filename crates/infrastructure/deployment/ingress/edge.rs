use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use reqwest::Url;
use secrecy::SecretString;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Domain;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::reference::{Id, Kind};
use zirbana_dns::{Name, RecordSet, Ttl, ZoneIdentity};
use zirbana_docker::Project;
use zirbana_edge::cache_rules::cloudflare::CacheRules;
use zirbana_edge::tunnels::cloudflare::Tunnels;
use zirbana_edge::tunnels::{Status, Tunnel};
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;

use super::{await_observation, dns};
use crate::DeploymentError;
use crate::accounts::Accounts;

// --- [CONNECTORS] ---------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Connector {
    pub token: SecretString,
    pub tunnel: Tunnel,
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

pub(super) async fn prepare<'route>(
    (project, machine): (&Project, &Id<{ Kind::Machine }>),
    declarations: impl IntoIterator<Item = (&'route Domain, &'route DnsZone, &'route cloudflare::Tunnel)>,
    origin: (&str, u16),
    claim: &mut Claim<'_>,
    revision: Revision,
    accounts: &Accounts,
) -> Result<Vec<Connector>, DeploymentError> {
    let origin = Url::parse(&format!("http://{}:{}", origin.0, origin.1)).map_err(io::Error::other)?;
    let prepared = stream::iter(declarations)
        .then(async |(domain, zone, tunnel)| {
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
            Some(_) => return Err(super::refused(machine.name(), "the recorded allocation belongs to a different resource")),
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

pub(super) async fn published(
    connector: &Connector,
    (project, machine): (&Project, &Id<{ Kind::Machine }>),
    claim: &mut Claim<'_>,
    revision: Revision,
    accounts: &Accounts,
    within: Duration,
) -> Result<(), DeploymentError> {
    let Some(Route { tunnels, .. }) = connector.routes.first() else { return Ok(()) };
    let start = Instant::now();
    await_observation(within, async || Ok(tunnels.read(connector.tunnel.id).await?.is_some_and(|tunnel| tunnel.status == Status::Healthy).then_some(()))).await?;
    let owner = project.to_string();
    let target = Name::from_ascii(&connector.tunnel.hostname).map_err(io::Error::other)?;
    for Route { host, zone, cache_rules, caches, .. } in &connector.routes {
        let name = Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
        let record = RecordSet::cname(name, Ttl::Automatic, target.clone())?.proxied()?;
        if *caches {
            cache_rules.respect_origin(host.as_ref(), &owner).await?;
        } else {
            cache_rules.delete(host.as_ref(), &owner).await?;
        }
        let remaining = within.saturating_sub(start.elapsed());
        dns::published((project, machine), (host, zone), dns::Destination::Records(vec![record]), claim, revision, accounts, remaining).await?;
    }
    Ok(())
}

pub(crate) async fn repair(named: &Environment, accounts: &Accounts, claim: &mut Claim<'_>, operation: &OperationId) -> Result<bool, DeploymentError> {
    let (OperationAction::Create, OperationTarget::Tunnel { account, .. }, Some(record)) = (operation.action, &operation.target, claim.state().journal().get(operation)) else { return Ok(false) };
    let native = record.request().to_string();
    let routes = named.routes.iter().filter_map(|route| match (&route.edge, route.zone.as_ref().or(named.zone.as_ref())) {
        (Some(cloudflare::Edge::Tunnel(tunnel)), Some(zone)) => Some((zone, tunnel)),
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
