use rsdo::types::{
    VpcPeeringsCreateBody, VpcPeeringsCreateResponseVpcPeering, VpcPeeringsCreateResponseVpcPeeringStatus, VpcPeeringsGetResponseVpcPeering, VpcPeeringsGetResponseVpcPeeringStatus,
    VpcPeeringsListResponseVpcPeeringsItem, VpcPeeringsListResponseVpcPeeringsItemStatus,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::names::Name;

use super::{Account, missing, refuse};
use crate::account::Provider;
use crate::digitalocean::catalog;
use crate::error::sdk;
use crate::network::Error;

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
}

impl Peering {
    #[must_use]
    pub fn connects(&self, mut members: [Uuid; 2]) -> bool {
        members.sort_unstable();
        self.members == members && self.state == PeeringState::Active
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account<'_> {
    pub async fn peering(&self, id: Uuid) -> Result<Option<Peering>, Error> {
        match self.native()?.vpc_peerings_get(&id).await {
            Ok(response) => response.into_inner().vpc_peering.map(Peering::try_from).transpose()?.filter(|held| held.id == id).map(Some).ok_or_else(|| missing(id)),
            Err(rsdo::Error::UnexpectedResponse(response)) if response.status().as_u16() == 404 => Ok(None),
            Err(error) => Err(sdk(Provider::Digitalocean, "observe the VPC peering")(error).into()),
        }
    }

    pub async fn peerings(&self) -> Result<Vec<Peering>, Error> {
        let api = self.native()?;
        let peers = catalog(async |page, per_page| {
            let page = api.vpc_peerings_list(Some(page), Some(per_page), None).await.map_err(sdk(Provider::Digitalocean, "list VPC peerings"))?.into_inner();
            let next = page.links.and_then(|links| links.pages).and_then(|pages| pages.subtype_0).and_then(|pages| pages.next);
            Ok((page.vpc_peerings, next))
        })
        .await?;
        peers.into_iter().map(Peering::try_from).collect()
    }

    pub async fn create_peering(&self, name: &Name, mut members: [Uuid; 2]) -> Result<Peering, Error> {
        let [first, second] = members;
        (first != second).ok_or_else(|| refuse(name.as_ref(), "a peering requires two distinct VPCs"))?;
        members.sort_unstable();
        let body = VpcPeeringsCreateBody { name: name.as_ref().parse().map_err(sdk(Provider::Digitalocean, "encode peering name"))?, vpc_ids: members };
        let created = self.native()?.vpc_peerings_create(&body).await.map_err(sdk(Provider::Digitalocean, "submit the peering"))?.into_inner();
        created.vpc_peering.ok_or_else(|| missing(name))?.try_into()
    }

    pub async fn retire_peering(&self, known: &Peering) -> Result<(), Error> {
        match self.peering(known.id).await? {
            None => Ok(()),
            Some(current) if current.name == known.name && current.members == known.members => match current.state {
                PeeringState::Deleting => Ok(()),
                _ => match self.native()?.vpc_peerings_delete(&current.id).await {
                    Ok(_) => Ok(()),
                    Err(rsdo::Error::UnexpectedResponse(response)) if response.status().as_u16() == 404 => Ok(()),
                    Err(error) => Err(sdk(Provider::Digitalocean, "retire the VPC peering")(error).into()),
                },
            },
            Some(_) => Err(refuse(&known.name, "the peering changed after it was observed")),
        }
    }
}

// --- [CONVERSION] ----------------------------------------------------------------------

macro_rules! peering {
    ($($row:ident => $status:ident),+ $(,)?) => {$(
        impl TryFrom<$row> for Peering {
            type Error = Error;

            fn try_from(row: $row) -> Result<Self, Self::Error> {
                let id = row.id.ok_or_else(|| missing("VPC peering"))?;
                let name = row.name.ok_or_else(|| missing(id))?.into();
                let mut members = row.vpc_ids.ok_or_else(|| missing(id))?;
                members.sort_unstable();
                let state = match row.status.ok_or_else(|| missing(id))? {
                    $status::Active => PeeringState::Active,
                    $status::Provisioning => PeeringState::Provisioning,
                    $status::Deleting => PeeringState::Deleting,
                };
                Ok(Self { id, name, members, state })
            }
        }
    )+};
}

peering!(
    VpcPeeringsGetResponseVpcPeering => VpcPeeringsGetResponseVpcPeeringStatus,
    VpcPeeringsListResponseVpcPeeringsItem => VpcPeeringsListResponseVpcPeeringsItemStatus,
    VpcPeeringsCreateResponseVpcPeering => VpcPeeringsCreateResponseVpcPeeringStatus,
);
