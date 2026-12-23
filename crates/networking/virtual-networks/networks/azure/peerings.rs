use async_trait::async_trait;
use azure_core::http::Url;
use azure_core::http::poller::PollerStatus;
use futures::future::join;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::azure::{Reference, Revision, is_pending};
use zirbana_accounts::{Operation, ProviderError};

use super::{Networks, canonical, missing, outcome, refused};
use crate::networks::{Network, Outcome};
use crate::peerings::{Pair, PeeringLink, PeeringProvider, PeeringState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualNetworkPeering {
    remote_virtual_network: Option<Reference>,
    peering_state: Option<String>,
    provisioning_state: Option<PollerStatus>,
    allow_virtual_network_access: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl PeeringProvider for Pair<Networks> {
    async fn links(&self) -> Result<Vec<Option<PeeringLink>>, ProviderError> {
        let [left, right] = &self.sides;
        let (first, second) = join(self.link(left, &right.1), self.link(right, &left.1)).await;
        Ok([first?, second?].into_iter().map(|found| found.map(|(link, _)| link)).collect())
    }

    async fn connect(&self, side: usize, _: Option<&PeeringLink>, request: Uuid) -> Result<Outcome<PeeringLink>, ProviderError> {
        let (local, remote) = self.direction(side);
        let url = self.url(local)?;
        let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote.id }, "allowVirtualNetworkAccess": true } });
        let operation = local.0.submit(&url, Some(&body), Revision::New, Uuid::new_v5(&request, url.path().as_bytes())).await?;
        outcome(&self.name, operation, async || self.link(local, remote).await.map(|found| found.map(|(link, _)| link))).await
    }

    async fn disconnect(&self, side: usize, expected: &PeeringLink, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (local, remote) = self.direction(side);
        let url = self.url(local)?;
        let Some((found, etag)) = self.link(local, remote).await? else { return Ok(None) };
        (found.identity == expected.identity).ok_or_else(|| refused(&self.name, "the peering changed before it could be deleted"))?;
        if found.state == PeeringState::Deleting {
            return Ok(None);
        }
        let etag = etag.ok_or_else(|| missing(&self.name))?;
        local.0.submit(&url, None, Revision::Match(&etag), Uuid::new_v5(&request, url.path().as_bytes())).await
    }
}

impl Pair<Networks> {
    fn url(&self, (networks, network): &(Networks, Network)) -> Result<Url, ProviderError> { networks.url("virtualNetworks", &network.id, Some(("virtualNetworkPeerings", &self.name))) }

    async fn link(&self, local: &(Networks, Network), remote: &Network) -> Result<Option<(PeeringLink, Option<String>)>, ProviderError> {
        let url = self.url(local)?;
        let Some(found) = local.0.client.resource::<VirtualNetworkPeering>(&url).await? else { return Ok(None) };
        let properties = found.properties.ok_or_else(|| missing(&self.name))?;
        let target = properties.remote_virtual_network.and_then(|network| network.id).ok_or_else(|| missing(&self.name))?;
        target.eq_ignore_ascii_case(&remote.id).ok_or_else(|| refused(&self.name, "the peering points to another remote network"))?;
        let state = match (properties.peering_state.as_deref(), &properties.provisioning_state) {
            (_, Some(PollerStatus::UnknownValue(state))) if state.eq_ignore_ascii_case("Deleting") => PeeringState::Deleting,
            (Some("Connected"), Some(PollerStatus::Succeeded)) if properties.allow_virtual_network_access == Some(true) => PeeringState::Active,
            (Some("Initiated"), Some(PollerStatus::Succeeded)) => PeeringState::Provisioning,
            (_, Some(state)) if is_pending(state) => PeeringState::Provisioning,
            _ => PeeringState::Unknown,
        };
        Ok(Some((PeeringLink { identity: canonical(&url), state, owned: true }, found.etag)))
    }
}
