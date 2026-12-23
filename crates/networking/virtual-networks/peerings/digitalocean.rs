use reqwest::Method;
use serde::Deserialize;
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use super::{Pair, Peering, PeeringState};
use crate::networks::digitalocean::{Networks, missing, parse_id, refused, unique};
use crate::operations::{Operation, Outcome};

// --- [TYPES] ---------------------------------------------------------------------------

impl Pair<Networks> {
    pub(super) async fn read(&self) -> Result<Option<Peering>, ProviderError> { self.find().await.map(|found| found.as_ref().map(Peering::from)) }

    pub(super) async fn create(&self, _: Uuid) -> Result<Outcome<Peering>, ProviderError> {
        #[derive(Deserialize)]
        struct Single {
            vpc_peering: VpcPeering,
        }

        if let Some(found) = self.find().await? {
            return Ok(Outcome::Ready(Peering::from(&found)));
        }
        let members = self.members()?;
        let [side, _] = &self.sides;
        let Single { vpc_peering: created } = side.networks.client.write(Method::POST, ["vpc_peerings"], &serde_json::json!({ "name": self.name, "vpc_ids": members })).await?;
        if created.connects(members) && created.name == self.name { Ok(Outcome::Ready(Peering::from(&created))) } else { Err(missing(&self.name).unconfirmed()) }
    }

    pub(super) async fn delete(&self, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let [side, _] = &self.sides;
        match self.find().await? {
            Some(found) if Peering::from(&found).state != PeeringState::Deleting => side.networks.client.delete(["vpc_peerings", &found.id.to_string()]).await.map(|()| None),
            Some(_) | None => Ok(None),
        }
    }

    async fn find(&self) -> Result<Option<VpcPeering>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpc_peerings: Vec<VpcPeering>,
        }

        let members = self.members()?;
        let [side, _] = &self.sides;
        let listed = side.networks.client.list(["vpc_peerings"], [], |page: Listing| page.vpc_peerings).await?;
        let found = unique(&self.name, listed.into_iter().filter(|peering| peering.connects(members)))?;
        found
            .as_ref()
            .is_none_or(|peering| peering.name == self.name || self.recorded.contains(&peering.id.to_string()))
            .ok_or_else(|| refused(&self.name, "the connection between these VPCs has another owner"))?;
        Ok(found)
    }

    fn members(&self) -> Result<[Uuid; 2], ProviderError> {
        let [left, right] = &self.sides;
        Ok([parse_id(&left.network.id)?, parse_id(&right.network.id)?])
    }
}

#[derive(Deserialize)]
struct VpcPeering {
    id: Uuid,
    name: String,
    vpc_ids: [Uuid; 2],
    status: String,
}

impl VpcPeering {
    fn connects(&self, [left, right]: [Uuid; 2]) -> bool { self.vpc_ids == [left, right] || self.vpc_ids == [right, left] }
}

impl From<&VpcPeering> for Peering {
    fn from(native: &VpcPeering) -> Self {
        let state = match native.status.as_str() {
            "PROVISIONING" => PeeringState::Provisioning,
            "ACTIVE" => PeeringState::Active,
            "DELETING" => PeeringState::Deleting,
            _ => PeeringState::Unknown,
        };
        Self { identities: vec![native.id.to_string()], state }
    }
}
