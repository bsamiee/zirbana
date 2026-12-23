use async_trait::async_trait;
use futures::future::join;
use google_cloud_compute_v1::model::network_peering::State;
use google_cloud_compute_v1::model::{NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest};
use google_cloud_gax::options::RequestOptionsBuilder;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location, resource_path};
use zirbana_accounts::google::optional;
use zirbana_accounts::{Operation, ProviderError};

use super::{Networks, refused};
use crate::networks::{Network, Outcome};
use crate::peerings::{Pair, PeeringLink, PeeringProvider, PeeringState};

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

    async fn disconnect(&self, side: usize, expected: &PeeringLink, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (endpoint, remote) = self.direction(side);
        let (networks, local) = endpoint;
        let Some(found) = self.link(endpoint, remote).await? else { return Ok(None) };
        (found.identity == expected.identity).ok_or_else(|| refused(&self.name, "the peering changed before it could be removed"))?;
        let call = networks.vpcs().await?.remove_peering().set_project(&networks.project).set_network(networks.name(&local.id, "global/networks")?);
        let call = call.set_body(NetworksRemovePeeringRequest::new().set_name(&self.name)).set_request_id(Uuid::new_v5(&request, local.id.as_bytes()).to_string());
        networks.submitted(&Location::Global, call.with_idempotency(true).send().await, "remove the VPC peering").map(Some)
    }
}

impl Pair<Networks> {
    async fn link(&self, (networks, local): &(Networks, Network), remote: &Network) -> Result<Option<PeeringLink>, ProviderError> {
        let call = networks.vpcs().await?.get().set_project(&networks.project).set_network(networks.name(&local.id, "global/networks")?);
        let Some(found) = optional(call.send().await, "read VPC peerings")? else { return Ok(None) };
        found.id.is_some_and(|id| id.to_string() == local.identity).ok_or_else(|| refused(&self.name, "the peered network has another identity"))?;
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
