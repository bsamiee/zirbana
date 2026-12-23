use futures::future::join;
use google_cloud_compute_v1::model::network_peering::State;
use google_cloud_compute_v1::model::{NetworkPeering, NetworksAddPeeringRequest, NetworksRemovePeeringRequest};
use google_cloud_gax::options::RequestOptionsBuilder;
use uuid::Uuid;
use zirbana_accounts::google::Location;
use zirbana_accounts::{Progress, Provider, ProviderError, google};

use super::{Pair, Peering, PeeringState, Side, combined, settled};
use crate::networks::google::{Networks, missing, refused};
use crate::networks::is_same;
use crate::operations::{Operation, Outcome, foreign};

// --- [TYPES] ---------------------------------------------------------------------------

impl Pair<Networks> {
    pub(super) async fn read(&self) -> Result<Option<Peering>, ProviderError> { self.both().await.map(combined) }

    pub(super) async fn create(&self, request: Uuid) -> Result<Outcome<Peering>, ProviderError> {
        let sides = self.both().await?;
        if let Some(peering) = settled(&sides) {
            return Ok(Outcome::Ready(peering));
        }
        let [(side, remote), reverse] = self.directions();
        let (side, remote) = if sides.first().is_some_and(Option::is_none) { (side, remote) } else { reverse };
        let request = Uuid::new_v5(&request, side.network.id.as_bytes());
        let peering = NetworkPeering::new().set_name(&self.name).set_network(&remote.network.id).set_exchange_subnet_routes(true);
        let answer = side
            .networks
            .vpcs()
            .await?
            .add_peering()
            .set_project(&side.networks.project)
            .set_network(self.network_name(side)?)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .set_body(NetworksAddPeeringRequest::new().set_network_peering(peering))
            .send()
            .await;
        let (operation, _) = side.networks.submitted(Location::Global, &self.name, request, answer, "add the VPC peering")?;
        Ok(Outcome::pending(&self.name, operation))
    }

    pub(super) async fn delete(&self, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let sides = self.both().await?;
        let Some((side, _)) = self.directions().into_iter().zip(sides).find_map(|(direction, found)| found.map(|_| direction)) else { return Ok(None) };
        let request = Uuid::new_v5(&request, side.network.id.as_bytes());
        let answer = side
            .networks
            .vpcs()
            .await?
            .remove_peering()
            .set_project(&side.networks.project)
            .set_network(self.network_name(side)?)
            .set_request_id(request.to_string())
            .with_idempotency(true)
            .set_body(NetworksRemovePeeringRequest::new().set_name(&self.name))
            .send()
            .await;
        side.networks.submitted(Location::Global, &self.name, request, answer, "remove the VPC peering").map(|(operation, _)| Some(operation))
    }

    pub(super) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let held: &google::Operation = operation.try_into()?;
        let side = self.sides.iter().find(|side| held.project == side.networks.project);
        side.ok_or_else(|| foreign(Provider::Google, operation))?.networks.status(operation).await
    }

    const fn directions(&self) -> [(&Side<Networks>, &Side<Networks>); 2] {
        let [left, right] = &self.sides;
        [(left, right), (right, left)]
    }

    async fn both(&self) -> Result<[Option<Peering>; 2], ProviderError> {
        let [left, right] = &self.sides;
        let (first, second) = join(self.find(left, right), self.find(right, left)).await;
        Ok([first?, second?])
    }

    async fn find(&self, side: &Side<Networks>, remote: &Side<Networks>) -> Result<Option<Peering>, ProviderError> {
        let found = side
            .networks
            .vpcs()
            .await?
            .get()
            .set_project(&side.networks.project)
            .set_network(self.network_name(side)?)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "read VPC peerings"))?;
        let Some(peering) = found.peerings.into_iter().find(|peering| peering.name.as_ref() == Some(&self.name)) else { return Ok(None) };
        peering.network.is_some_and(|link| is_same(Provider::Google, &link, &remote.network.id)).ok_or_else(|| refused(&self.name, "the peering points to another remote network"))?;
        let state = match peering.state {
            Some(State::Active) => PeeringState::Active,
            Some(State::Inactive) => PeeringState::Provisioning,
            _ => PeeringState::Unknown,
        };
        Ok(Some(Peering { identities: vec![format!("{}/{}", side.network.id, self.name)], state }))
    }

    fn network_name<'side>(&self, side: &'side Side<Networks>) -> Result<&'side str, ProviderError> {
        side.network.id.rsplit('/').next().filter(|name| !name.is_empty()).ok_or_else(|| missing(&self.name))
    }
}
