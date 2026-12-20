use std::collections::BTreeMap;
use std::io;
use core::time::Duration;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Url;
use secrecy::SecretString;
use uuid::Uuid;
use zirbana_docker::project::Project;
use zirbana_document::dns::Zone;
use zirbana_document::environment::Environment;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Domain;
use zirbana_document::provider::cloudflare;
use zirbana_state::unit::Revision;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::dns::{Name, observe};
use zirbana_vendors::edge;

use super::{await_observation, dns};
use crate::DeploymentError;

// --- [CONNECTORS] ---------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Connector {
    pub token: SecretString,
    pub tunnel: edge::Tunnel,
    routes: Vec<(Domain, Zone, edge::Client, edge::Cache)>,
}

pub(super) async fn prepare<'route>(
    (project, machine): (&Project, &Id<{ Kind::Machine }>),
    routes: impl IntoIterator<Item = (&'route Domain, &'route Zone, &'route cloudflare::Tunnel)>,
    origin: (&str, u16),
    claim: &mut Claim<'_>,
    revision: Revision,
    accounts: &Accounts,
) -> Result<Vec<Connector>, DeploymentError> {
    let origin = Url::parse(&format!("http://{}:{}", origin.0, origin.1)).map_err(io::Error::other)?;
    let routes = stream::iter(routes)
        .then(async |(domain, zone, tunnel)| {
            let client = route_client(zone, tunnel, accounts).await?;
            let cache = if tunnel.cache { edge::Cache::RespectOrigin } else { edge::Cache::Retire };
            Ok::<_, DeploymentError>((domain.clone(), zone.clone(), client, cache))
        })
        .try_collect::<Vec<_>>()
        .await?;
    let groups = routes.into_iter().into_group_map_by(|(_, _, client, _)| client.account());
    let mut connectors = Vec::new();
    for (account, routes) in groups {
        let Some((_, _, client, _)) = routes.first() else { continue };
        let target = OperationTarget::Tunnel { account, name: project.to_string() };
        let previous = claim.state().journal().iter().filter(|(id, _)| id.target == target && id.action == OperationAction::Create).max_by_key(|(_, operation)| operation.at());
        let id = previous.map_or_else(|| OperationId { revision, target, action: OperationAction::Create }, |(id, _)| id.clone());
        let intent = match previous.and_then(|(_, operation)| operation.receipts().last()) {
            Some(NativeReceipt::ProviderAllocation { identity, .. }) => edge::TunnelIntent::Use(identity.parse::<Uuid>().map_err(io::Error::other)?),
            Some(_) => return Err(super::refused(machine.name(), "the recorded allocation belongs to a different resource")),
            None if previous.is_some() => edge::TunnelIntent::Resume,
            None => edge::TunnelIntent::Create,
        };
        let request = claim.intend(&id, Timestamp::now(), None).await?;
        let native = request.to_string();
        let tunnel = client.tunnel(&native, intent).await?;
        claim.complete(&id, allocation(&tunnel, account, native), Timestamp::now()).await?;
        let origins = routes.iter().map(|(host, ..)| Name::from_ascii(host.as_ref()).map(|host| (host, origin.clone()))).collect::<Result<BTreeMap<_, _>, _>>().map_err(io::Error::other)?;
        client.configure(&tunnel, &origins).await?;
        let token = client.token(&tunnel).await?;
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
    let Some((_, _, client, _)) = connector.routes.first() else { return Ok(()) };
    await_observation(within, async || {
        let status = client.observe(&connector.tunnel).await?.status;
        Ok((status == edge::TunnelStatus::Healthy).then_some(()))
    })
    .await?;
    let owner = project.to_string();
    for (host, zone, client, cache) in &connector.routes {
        let name = Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
        let record = connector.tunnel.record(name.clone())?;
        client.cache(&name, &owner, *cache).await?;
        dns::published((project, machine), (host, zone), dns::Destination::Records(vec![record]), claim, revision, accounts, within).await?;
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
    let mut clients =
        std::pin::pin!(stream::iter(routes).then(async |(zone, tunnel)| route_client(zone, tunnel, accounts).await).try_filter(|client| core::future::ready(client.account() == *account)));
    let Some(client) = clients.try_next().await? else { return Ok(false) };
    let tunnel = match record.receipts().last() {
        Some(NativeReceipt::ProviderAllocation { identity, .. }) => {
            let id = identity.parse().map_err(io::Error::other)?;
            Some(client.tunnel(&native, edge::TunnelIntent::Use(id)).await?)
        }
        None => client.find(&native).await?,
        Some(_) => return Ok(false),
    };
    let Some(tunnel) = tunnel else { return Ok(false) };
    claim.complete(operation, allocation(&tunnel, *account, native), Timestamp::now()).await?;
    Ok(true)
}

async fn route_client(zone: &Zone, tunnel: &cloudflare::Tunnel, accounts: &Accounts) -> Result<edge::Client, DeploymentError> {
    let observed = observe(zone, accounts).await?;
    let selected = accounts.scope(tunnel.credential.as_ref().or(zone.credential_scope()));
    Ok(edge::Client::connect(&observed, &selected)?)
}

fn allocation(tunnel: &edge::Tunnel, account: Uuid, name: String) -> NativeReceipt {
    NativeReceipt::ProviderAllocation { identity: tunnel.id.to_string(), receipt: serde_json::json!({ "account": account, "name": name }) }
}
