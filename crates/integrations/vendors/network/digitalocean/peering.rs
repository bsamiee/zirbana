use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::names::Name;

use super::{Account, missing, refuse};
use crate::error::VendorsError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peering {
    pub id: Uuid,
    pub name: String,
    pub members: [Uuid; 2],
    pub state: PeeringState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeeringState {
    Provisioning,
    Active,
    Deleting,
    Unknown,
}

#[derive(Deserialize)]
struct Native {
    id: Uuid,
    name: String,
    vpc_ids: [Uuid; 2],
    status: String,
}

impl From<Native> for Peering {
    fn from(native: Native) -> Self {
        let mut members = native.vpc_ids;
        members.sort_unstable();
        let state = match native.status.as_str() {
            "PROVISIONING" => PeeringState::Provisioning,
            "ACTIVE" => PeeringState::Active,
            "DELETING" => PeeringState::Deleting,
            _ => PeeringState::Unknown,
        };
        Self { id: native.id, name: native.name, members, state }
    }
}

impl Peering {
    #[must_use]
    pub fn connects(&self, mut members: [Uuid; 2]) -> bool {
        members.sort_unstable();
        self.members == members && self.state == PeeringState::Active
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const PATH: &str = "vpc_peerings";

impl Account {
    pub async fn peering(&self, id: Uuid) -> Result<Option<Peering>, VendorsError> {
        self.read::<Native>([PATH, &id.to_string()]).await?.map(|found| (found.id == id).then(|| found.into()).ok_or_else(|| missing(id))).transpose()
    }

    pub async fn peerings(&self) -> Result<Vec<Peering>, VendorsError> { Ok(self.list::<Native>([PATH]).await?.into_iter().map(Peering::from).collect()) }

    pub async fn create_peering(&self, name: &Name, mut members: [Uuid; 2]) -> Result<Peering, VendorsError> {
        let [first, second] = members;
        (first != second).ok_or_else(|| refuse(name.as_ref(), "a peering requires two distinct VPCs"))?;
        members.sort_unstable();
        let body = serde_json::json!({ "name": name, "vpc_ids": members });
        let created = Peering::from(self.write::<Native>(Method::POST, [PATH], &body).await?);
        (created.members == members && created.name == name.as_ref()).then_some(created).ok_or_else(|| missing(name).unconfirmed())
    }

    pub async fn retire_peering(&self, known: &Peering) -> Result<(), VendorsError> {
        match self.peering(known.id).await? {
            None => Ok(()),
            Some(current) if current.name == known.name && current.members == known.members => match current.state {
                PeeringState::Deleting => Ok(()),
                _ => self.remove([PATH, &current.id.to_string()]).await,
            },
            Some(_) => Err(refuse(&known.name, "the peering changed after it was observed")),
        }
    }
}
