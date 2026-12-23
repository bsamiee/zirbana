use async_trait::async_trait;
use futures::future::join;
use google_cloud_compute_v1::model::network_peering::State;
use google_cloud_compute_v1::model::{NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest};
use google_cloud_gax::options::RequestOptionsBuilder;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location, resource_path};
use zirbana_accounts::{Operation, ProviderError};

use super::{Pair, PeeringLink, PeeringProvider, PeeringState};
use crate::networks::Network;
use crate::networks::google::{Networks, PROVIDER, refused};
use crate::outcome::Outcome;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl PeeringProvider for Pair<Networks> {
    async fn links(&self) -> Result<Vec<Option<PeeringLink>>, ProviderError> {
        let [left, right] = &self.sides;
        let (first, second) = join(self.link(left, &right.1), self.link(right, &left.1)).await;
        Ok(vec![first?, second?])
    }

    async fn connect(&self, side: usize, _: Option<&PeeringLink>, request: Uuid) -> Result<Outcome<PeeringLink>, ProviderError> {
        let ((networks, local), remote) = self.direction(side);
        let peering = NetworkPeering::new().set_name(&self.name).set_network(&remote.id).set_exchange_subnet_routes(true);
        let call = networks.vpcs().await?.add_peering().set_project(&networks.project).set_network(networks.name(&local.id, "global/networks")?);
        let call = call.set_body(NetworksAddPeeringRequest::new().set_network_peering(peering)).set_request_id(Uuid::new_v5(&request, local.id.as_bytes()).to_string());
        let operation = networks.submitted(&Location::Global, call.with_idempotency(true).send().await, "add the VPC peering")?;
        Ok(Outcome::Pending { resource: self.name.clone(), operation })
    }

    async fn disconnect(&self, side: usize, _: &PeeringLink, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let ((networks, local), _) = self.direction(side);
        let call = networks.vpcs().await?.remove_peering().set_project(&networks.project).set_network(networks.name(&local.id, "global/networks")?);
        let call = call.set_body(NetworksRemovePeeringRequest::new().set_name(&self.name)).set_request_id(Uuid::new_v5(&request, local.id.as_bytes()).to_string());
        networks.submitted(&Location::Global, call.with_idempotency(true).send().await, "remove the VPC peering").map(Some)
    }
}

impl Pair<Networks> {
    async fn link(&self, (networks, local): &(Networks, Network), remote: &Network) -> Result<Option<PeeringLink>, ProviderError> {
        let call = networks.vpcs().await?.get().set_project(&networks.project).set_network(networks.name(&local.id, "global/networks")?);
        let found = call.send().await.map_err(ProviderError::sdk(PROVIDER, "read VPC peerings"))?;
        let Some(peering) = found.peerings.into_iter().find(|peering| peering.name.as_ref() == Some(&self.name)) else { return Ok(None) };
        peering.network.is_some_and(|link| resource_path(&link) == remote.id).ok_or_else(|| refused(&self.name, "the peering points to another remote network"))?;
        let state = match peering.state {
            Some(State::Active) => PeeringState::Active,
            Some(State::Inactive) => PeeringState::Provisioning,
            _ => PeeringState::Unknown,
        };
        Ok(Some(PeeringLink { identity: format!("{}/{}", local.id, self.name), state, owned: true }))
    }
}
