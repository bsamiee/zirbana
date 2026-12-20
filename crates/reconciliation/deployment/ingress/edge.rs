use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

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
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::dns::{Authority, Name, edge, observe};

use super::{await_observation, dns};
use crate::error::DeploymentError;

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
    (state, lock): (&mut EnvironmentState, &mut EnvironmentLock<'_>),
    revision: Revision,
    accounts: &Accounts<'_>,
) -> Result<Vec<Connector>, DeploymentError> {
    let origin = Url::parse(&format!("http://{}:{}", origin.0, origin.1)).map_err(io::Error::other)?;
    let routes = stream::iter(routes)
        .then(async |(domain, zone, tunnel)| {
            let client = route_client(zone, tunnel, accounts).await?;
            let cache = match tunnel.cache {
                true => edge::Cache::RespectOrigin,
                false => edge::Cache::Retire,
            };
            Ok::<_, DeploymentError>((domain.clone(), zone.clone(), client, cache))
        })
        .try_collect::<Vec<_>>()
        .await?;
    let groups = routes.into_iter().into_group_map_by(|(_, _, client, _)| client.account());
    let mut connectors = Vec::new();
    for (account, routes) in groups {
        let Some((_, _, client, _)) = routes.first() else { continue };
        let target = OperationTarget::Tunnel { account, name: project.to_string() };
        let previous = state.journal().iter().filter(|(id, _)| id.target == target && id.action == OperationAction::Create).max_by_key(|(_, operation)| operation.at());
        let id = previous.map_or_else(|| OperationId { revision, target, action: OperationAction::Create }, |(id, _)| id.clone());
        let intent = match previous.and_then(|(_, operation)| operation.receipts().last()) {
            Some(NativeReceipt::ProviderAllocation { identity, .. }) => edge::TunnelIntent::Use(identity.parse::<Uuid>().map_err(io::Error::other)?),
            Some(_) => return Err(super::refused(machine.name(), "the recorded allocation belongs to a different resource")),
            None if previous.is_some() => edge::TunnelIntent::Resume,
            None => edge::TunnelIntent::Create,
        };
        let request = lock.intend(state, &id, Timestamp::now(), None).await?;
        let native = request.to_string();
        let tunnel = client.tunnel(&native, intent).await.map_err(io::Error::other)?;
        lock.complete(state, &id, allocation(&tunnel, account, native), Timestamp::now()).await?;
        let origins = routes.iter().map(|(host, ..)| Name::from_ascii(host.as_ref()).map(|host| (host, origin.clone()))).collect::<Result<BTreeMap<_, _>, _>>().map_err(io::Error::other)?;
        client.configure(&tunnel, &origins).await.map_err(io::Error::other)?;
        let token = client.token(&tunnel).await.map_err(io::Error::other)?;
        connectors.push(Connector { token, tunnel, routes });
    }
    Ok(connectors)
}

pub(super) async fn published(
    connector: &Connector,
    (project, machine): (&Project, &Id<{ Kind::Machine }>),
    (state, lock): (&mut EnvironmentState, &mut EnvironmentLock<'_>),
    revision: Revision,
    accounts: &Accounts<'_>,
    within: Duration,
) -> Result<(), DeploymentError> {
    let Some((_, _, client, _)) = connector.routes.first() else { return Ok(()) };
    await_observation(within, async || {
        let status = client.observe(&connector.tunnel).await.map_err(io::Error::other)?.status;
        Ok((status == edge::TunnelStatus::Healthy).then_some(()))
    })
    .await?;
    let owner = project.to_string();
    for (host, zone, client, cache) in &connector.routes {
        let name = Name::from_ascii(host.as_ref()).map_err(io::Error::other)?;
        let record = connector.tunnel.record(name.clone()).map_err(io::Error::other)?;
        client.cache(&name, &owner, *cache).await.map_err(io::Error::other)?;
        dns::published((project, machine), (host, zone), dns::Destination::Records(vec![record]), (state, lock), revision, accounts, within).await?;
    }
    Ok(())
}

pub(crate) async fn repair(named: &Environment, accounts: &Accounts<'_>, state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>, operation: &OperationId) -> Result<bool, DeploymentError> {
    let (OperationAction::Create, OperationTarget::Tunnel { account, .. }, Some(record)) = (operation.action, &operation.target, state.journal().get(operation)) else { return Ok(false) };
    let native = record.request().to_string();
    let routes = named.routes.iter().filter_map(|route| match (&route.edge, route.zone.as_ref().or(named.zone.as_ref())) {
        (Some(cloudflare::Edge::Tunnel(tunnel)), Some(zone)) => Some((zone, tunnel)),
        _ => None,
    });
    let mut clients =
        std::pin::pin!(stream::iter(routes).then(async |(zone, tunnel)| route_client(zone, tunnel, accounts).await).try_filter(|client| std::future::ready(client.account() == *account)));
    let Some(client) = clients.try_next().await? else { return Ok(false) };
    let tunnel = match record.receipts().last() {
        Some(NativeReceipt::ProviderAllocation { identity, .. }) => {
            let id = identity.parse().map_err(io::Error::other)?;
            Some(client.tunnel(&native, edge::TunnelIntent::Use(id)).await.map_err(io::Error::other)?)
        }
        None => client.find(&native).await.map_err(io::Error::other)?,
        Some(_) => return Ok(false),
    };
    let Some(tunnel) = tunnel else { return Ok(false) };
    lock.complete(state, operation, allocation(&tunnel, *account, native), Timestamp::now()).await?;
    Ok(true)
}

async fn route_client(zone: &Zone, tunnel: &cloudflare::Tunnel, accounts: &Accounts<'_>) -> Result<edge::Client, DeploymentError> {
    let observed = observe(zone, accounts).await.map_err(io::Error::other)?;
    let Authority::Cloudflare { account, zone: native, .. } = observed.authority else {
        return Err(DeploymentError::Destination { name: observed.domain, reason: "tunnel ingress requires a Cloudflare zone".to_owned() });
    };
    let token = accounts
        .scope(tunnel.credential.as_ref().or(zone.credential_scope()))
        .token(cloudflare::CREDENTIAL, &observed.domain)
        .map_err(io::Error::other)?;
    edge::Client::new(account.parse().map_err(io::Error::other)?, native, token.to_owned().into()).map_err(|source| io::Error::other(source).into())
}

fn allocation(tunnel: &edge::Tunnel, account: Uuid, name: String) -> NativeReceipt {
    NativeReceipt::ProviderAllocation { identity: tunnel.id.to_string(), receipt: serde_json::json!({ "account": account, "name": name }) }
}
