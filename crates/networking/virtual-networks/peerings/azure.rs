use async_trait::async_trait;
use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use futures::future::join;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Resource, Revision, is_pending};
use zirbana_accounts::{Operation, ProviderError};

use super::{Pair, PeeringLink, PeeringProvider, PeeringState};
use crate::networks::Network;
use crate::networks::azure::{Networks, PROVIDER, canonical, missing, refused};
use crate::outcome::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualNetworkPeering {
    remote_virtual_network: Option<Reference>,
    peering_state: Option<String>,
    provisioning_state: Option<PollerStatus>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl PeeringProvider for Pair<Networks> {
    async fn links(&self) -> Result<Vec<Option<PeeringLink>>, ProviderError> {
        let [left, right] = &self.sides;
        let (first, second) = join(self.link(left, &right.1), self.link(right, &left.1)).await;
        Ok(vec![first?, second?])
    }

    async fn connect(&self, side: usize, _: Option<&PeeringLink>, request: Uuid) -> Result<Outcome<PeeringLink>, ProviderError> {
        let (local, remote) = self.direction(side);
        let url = self.url(local)?;
        let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote.id }, "allowVirtualNetworkAccess": true } });
        let operation = local.0.submit(&url, Some(&body), Revision::New, Uuid::new_v5(&request, url.path().as_bytes())).await?;
        Outcome::of(PROVIDER, &self.name, operation, async || self.link(local, remote).await).await
    }

    async fn disconnect(&self, side: usize, _: &PeeringLink, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (local, _) = self.direction(side);
        let url = self.url(local)?;
        let etag = self.native(local).await?.and_then(|found| found.etag).ok_or_else(|| missing(&self.name))?;
        local.0.submit(&url, None, Revision::Match(&etag), Uuid::new_v5(&request, url.path().as_bytes())).await
    }
}

impl Pair<Networks> {
    fn url(&self, (networks, network): &(Networks, Network)) -> Result<Url, ProviderError> { networks.url("virtualNetworks", &network.id, Some(("virtualNetworkPeerings", &self.name))) }

    async fn native(&self, local: &(Networks, Network)) -> Result<Option<Resource<VirtualNetworkPeering>>, ProviderError> { local.0.client.resource(&self.url(local)?).await }

    async fn link(&self, local: &(Networks, Network), remote: &Network) -> Result<Option<PeeringLink>, ProviderError> {
        let Some(found) = self.native(local).await? else { return Ok(None) };
        let properties = found.properties.ok_or_else(|| missing(&self.name))?;
        let target = properties.remote_virtual_network.and_then(|network| network.id).ok_or_else(|| missing(&self.name))?;
        target.eq_ignore_ascii_case(&remote.id).ok_or_else(|| refused(&self.name, "the peering points to another remote network"))?;
        let state = match (properties.peering_state.as_deref(), &properties.provisioning_state) {
            (_, Some(PollerStatus::UnknownValue(state))) if state.eq_ignore_ascii_case("Deleting") => PeeringState::Deleting,
            (Some("Connected"), Some(PollerStatus::Succeeded)) => PeeringState::Active,
            (Some("Initiated"), Some(PollerStatus::Succeeded)) => PeeringState::Provisioning,
            (_, Some(state)) if is_pending(state) => PeeringState::Provisioning,
            _ => PeeringState::Unknown,
        };
        Ok(Some(PeeringLink { identity: canonical(&self.url(local)?), state, owned: true }))
    }
}
