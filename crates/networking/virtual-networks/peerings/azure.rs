use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use futures::future::join;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, Reference, Resource, Revision, identified_url, is_pending};
use zirbana_accounts::{Progress, Provider, ProviderError, azure};

use super::{Pair, Peering, PeeringState, Side, combined, settled};
use crate::networks::azure::{Networks, missing, refused, submit};
use crate::operations::{Operation, Outcome, foreign};

// --- [TYPES] ---------------------------------------------------------------------------

impl Pair<Networks> {
    pub(super) async fn read(&self) -> Result<Option<Peering>, ProviderError> { self.both().await.map(combined) }

    pub(super) async fn create(&self, request: Uuid) -> Result<Outcome<Peering>, ProviderError> {
        let sides = self.both().await?;
        if let Some(peering) = settled(&sides) {
            return Ok(Outcome::Ready(peering));
        }
        for ((side, remote), found) in self.directions().into_iter().zip(sides) {
            if found.is_none() {
                let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote.network.id }, "allowVirtualNetworkAccess": true } });
                let url = self.url(side)?;
                if let Some(operation) = submit(&side.networks.client, &url, Some(&body), Revision::New, scoped(request, &url)).await? {
                    return Ok(Outcome::pending(&self.name, operation));
                }
            }
        }
        self.read().await?.map(Outcome::Ready).ok_or_else(|| missing(&self.name))
    }

    pub(super) async fn delete(&self, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        for (side, remote) in self.directions() {
            let Some(found) = self.find(side, remote).await? else { continue };
            if state(&found) == PeeringState::Deleting {
                continue;
            }
            let url = self.url(side)?;
            let etag = found.etag.as_deref().ok_or_else(|| missing(&self.name))?;
            if let Some(operation) = submit(&side.networks.client, &url, None, Revision::Match(etag), scoped(request, &url)).await? {
                return Ok(Some(operation));
            }
        }
        Ok(None)
    }

    pub(super) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let held: &azure::Operation = operation.try_into()?;
        let side = self.sides.iter().find(|side| held.is_within(&side.networks.subscription, Some(&side.networks.resource_group)));
        side.ok_or_else(|| foreign(Provider::Azure, operation))?.networks.status(operation).await
    }

    const fn directions(&self) -> [(&Side<Networks>, &Side<Networks>); 2] {
        let [left, right] = &self.sides;
        [(left, right), (right, left)]
    }

    async fn both(&self) -> Result<[Option<Peering>; 2], ProviderError> {
        let [(left, right), _] = self.directions();
        let (first, second) = join(self.find(left, right), self.find(right, left)).await;
        let peering = |found: Option<Resource<VirtualNetworkPeering>>| {
            found
                .map(|found| {
                    let state = state(&found);
                    Ok(Peering { identities: vec![found.id.ok_or_else(|| missing(&self.name))?], state })
                })
                .transpose()
        };
        Ok([peering(first?)?, peering(second?)?])
    }

    async fn find(&self, side: &Side<Networks>, remote: &Side<Networks>) -> Result<Option<Resource<VirtualNetworkPeering>>, ProviderError> {
        let url = self.url(side)?;
        let Some(found) = side.networks.client.find::<Resource<VirtualNetworkPeering>>(&url).await? else { return Ok(None) };
        found.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(url.path())).ok_or_else(|| missing(&self.name))?;
        found
            .properties
            .as_ref()
            .and_then(|properties| properties.remote_virtual_network.as_ref()?.id.as_deref())
            .is_some_and(|id| id.eq_ignore_ascii_case(&remote.network.id))
            .ok_or_else(|| refused(&self.name, "the peering points to another remote network"))?;
        Ok(Some(found))
    }

    fn url(&self, side: &Side<Networks>) -> Result<Url, ProviderError> {
        let mut url = identified_url(&side.networks.subscription, &side.network.id, "Microsoft.Network", "virtualNetworks", NETWORK_API)?;
        url.path_segments_mut().map_err(|()| missing(&self.name))?.extend(["virtualNetworkPeerings", self.name.as_str()]);
        Ok(url)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualNetworkPeering {
    remote_virtual_network: Option<Reference>,
    peering_state: Option<String>,
    provisioning_state: Option<PollerStatus>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn scoped(request: Uuid, url: &Url) -> Uuid { Uuid::new_v5(&request, url.path().as_bytes()) }

fn state(found: &Resource<VirtualNetworkPeering>) -> PeeringState {
    let properties = found.properties.as_ref();
    match (properties.and_then(|held| held.peering_state.as_deref()), properties.and_then(|held| held.provisioning_state.as_ref())) {
        (_, Some(PollerStatus::UnknownValue(state))) if state.eq_ignore_ascii_case("Deleting") => PeeringState::Deleting,
        (Some("Connected"), Some(PollerStatus::Succeeded)) => PeeringState::Active,
        (Some("Initiated"), Some(PollerStatus::Succeeded)) => PeeringState::Provisioning,
        (_, Some(state)) if is_pending(state) => PeeringState::Provisioning,
        _ => PeeringState::Unknown,
    }
}
