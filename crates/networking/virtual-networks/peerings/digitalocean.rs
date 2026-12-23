use async_trait::async_trait;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};

use super::{Pair, PeeringLink, PeeringProvider, PeeringState};
use crate::networks::digitalocean::{Networks, unique};
use crate::outcome::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct VpcPeering {
    id: String,
    name: String,
    vpc_ids: Vec<String>,
    status: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl PeeringProvider for Pair<Networks> {
    fn repeats_creation(&self) -> bool { false }

    async fn links(&self) -> Result<Vec<Option<PeeringLink>>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            vpc_peerings: Vec<VpcPeering>,
        }

        let [(networks, local), (_, remote)] = &self.sides;
        let listed = networks.client.list(["vpc_peerings"], [], |page: Listing| page.vpc_peerings).await?;
        let found = unique(&self.name, listed.into_iter().filter(|peering| [local, remote].into_iter().all(|network| peering.vpc_ids.contains(&network.id))))?;
        Ok(vec![found.map(|native| self.link(native))])
    }

    async fn connect(&self, _: usize, _: Option<&PeeringLink>, _: Uuid) -> Result<Outcome<PeeringLink>, ProviderError> {
        #[derive(Deserialize)]
        struct Single {
            vpc_peering: VpcPeering,
        }

        let [(networks, local), (_, remote)] = &self.sides;
        let body = json!({ "name": self.name, "vpc_ids": [local.id, remote.id] });
        networks.client.write::<Single>(Method::POST, ["vpc_peerings"], &body).await.map(|created| Outcome::Ready(self.link(created.vpc_peering)))
    }

    async fn disconnect(&self, _: usize, link: &PeeringLink, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let [(networks, _), _] = &self.sides;
        networks.client.delete(["vpc_peerings", &link.identity]).await.map(|()| None)
    }
}

impl Pair<Networks> {
    fn link(&self, native: VpcPeering) -> PeeringLink {
        let state = match native.status.as_str() {
            "PROVISIONING" => PeeringState::Provisioning,
            "ACTIVE" => PeeringState::Active,
            "DELETING" => PeeringState::Deleting,
            _ => PeeringState::Unknown,
        };
        PeeringLink { identity: native.id, state, owned: native.name == self.name }
    }
}
