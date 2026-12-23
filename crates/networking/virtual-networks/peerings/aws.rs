use aws_sdk_ec2::types::{ResourceType, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode, VpcPeeringConnectionVpcInfo};
use futures::future::join;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{account_id, read_error, write_error};
use zirbana_accounts::{Provider, ProviderError};

use super::{Pair, Peering, PeeringState, Side};
use crate::networks::aws::{Networks, filter, is_owned, missing, once, owner_tags, refused};
use crate::operations::{Operation, Outcome};

// --- [TYPES] ---------------------------------------------------------------------------

struct Connection<'pair> {
    native: VpcPeeringConnection,
    requester: &'pair Side<Networks>,
    accepter: &'pair Side<Networks>,
}

impl Pair<Networks> {
    pub(super) async fn read(&self) -> Result<Option<Peering>, ProviderError> { self.find().await?.map(|connection| self.peering(&connection.native)).transpose() }

    pub(super) async fn create(&self, request: Uuid) -> Result<Outcome<Peering>, ProviderError> {
        let connection = match self.find().await? {
            Some(connection) => {
                let current = self.peering(&connection.native)?;
                if current.state != PeeringState::PendingAcceptance {
                    return Ok(Outcome::Ready(current));
                }
                connection
                    .accepter
                    .networks
                    .client
                    .accept_vpc_peering_connection()
                    .set_vpc_peering_connection_id(connection.native.vpc_peering_connection_id)
                    .send()
                    .await
                    .map_err(write_error("accept the VPC peering"))?
                    .vpc_peering_connection
            }
            None => {
                let [requester, accepter] = &self.sides;
                requester
                    .networks
                    .client
                    .create_vpc_peering_connection()
                    .vpc_id(&requester.network.id)
                    .peer_vpc_id(&accepter.network.id)
                    .peer_region(self.region(accepter)?)
                    .peer_owner_id(account_id(&accepter.networks.config).await?)
                    .tag_specifications(owner_tags(&self.name, ResourceType::VpcPeeringConnection, request))
                    .customize()
                    .config_override(once())
                    .send()
                    .await
                    .map_err(write_error("request the VPC peering"))?
                    .vpc_peering_connection
            }
        };
        connection.ok_or_else(|| missing(&self.name)).and_then(|native| self.peering(&native)).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    pub(super) async fn delete(&self, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(Connection { native, requester, .. }) = self.find().await? else { return Ok(None) };
        match self.peering(&native)?.state {
            PeeringState::Deleting => Ok(None),
            PeeringState::PendingAcceptance | PeeringState::Provisioning | PeeringState::Active | PeeringState::Unknown => requester
                .networks
                .client
                .delete_vpc_peering_connection()
                .set_vpc_peering_connection_id(native.vpc_peering_connection_id)
                .send()
                .await
                .map(|_| None)
                .map_err(write_error("delete the VPC peering")),
        }
    }

    async fn find(&self) -> Result<Option<Connection<'_>>, ProviderError> {
        let [left, right] = &self.sides;
        let (forward, reverse) = join(self.requested(left, right), self.requested(right, left)).await;
        let found = forward?.into_iter().chain(reverse?).at_most_one().map_err(|_| ProviderError::ambiguous(Provider::Aws, &self.name))?;
        found
            .as_ref()
            .is_none_or(|Connection { native, .. }| native.vpc_peering_connection_id().is_some_and(|id| self.recorded.iter().any(|held| held == id)) || is_owned(native.tags(), &self.name))
            .ok_or_else(|| refused(&self.name, "the connection between these VPCs has another owner"))?;
        Ok(found)
    }

    async fn requested<'pair>(&self, requester: &'pair Side<Networks>, accepter: &'pair Side<Networks>) -> Result<Vec<Connection<'pair>>, ProviderError> {
        let (source, target) = (self.region(requester)?, self.region(accepter)?);
        let is_side = |info: Option<&VpcPeeringConnectionVpcInfo>, side: &Side<Networks>, region: &str| {
            info.is_some_and(|info| info.vpc_id() == Some(&side.network.id) && info.region().is_none_or(|actual| actual == region))
        };
        let found: Vec<VpcPeeringConnection> = requester
            .networks
            .client
            .describe_vpc_peering_connections()
            .filters(filter("requester-vpc-info.vpc-id", &requester.network.id))
            .filters(filter("accepter-vpc-info.vpc-id", &accepter.network.id))
            .into_paginator()
            .items()
            .send()
            .try_collect()
            .await
            .map_err(read_error("read VPC peerings"))?;
        Ok(found
            .into_iter()
            .filter(|native| {
                let is_ended = matches!(
                    native.status().and_then(|status| status.code()),
                    Some(
                        VpcPeeringConnectionStateReasonCode::Deleted
                            | VpcPeeringConnectionStateReasonCode::Rejected
                            | VpcPeeringConnectionStateReasonCode::Expired
                            | VpcPeeringConnectionStateReasonCode::Failed
                    )
                );
                !is_ended && is_side(native.requester_vpc_info(), requester, source) && is_side(native.accepter_vpc_info(), accepter, target)
            })
            .map(|native| Connection { native, requester, accepter })
            .collect())
    }

    fn region<'pair>(&self, side: &'pair Side<Networks>) -> Result<&'pair str, ProviderError> {
        side.networks.config.region().map(AsRef::as_ref).ok_or_else(|| refused(&self.name, "a peering needs the region of both networks"))
    }

    fn peering(&self, native: &VpcPeeringConnection) -> Result<Peering, ProviderError> {
        let id = native.vpc_peering_connection_id().ok_or_else(|| missing(&self.name))?.to_owned();
        let state = match native.status().and_then(|status| status.code()) {
            Some(VpcPeeringConnectionStateReasonCode::Active) => PeeringState::Active,
            Some(VpcPeeringConnectionStateReasonCode::PendingAcceptance) => PeeringState::PendingAcceptance,
            Some(VpcPeeringConnectionStateReasonCode::Provisioning | VpcPeeringConnectionStateReasonCode::InitiatingRequest) => PeeringState::Provisioning,
            Some(VpcPeeringConnectionStateReasonCode::Deleting) => PeeringState::Deleting,
            _ => PeeringState::Unknown,
        };
        Ok(Peering { identities: vec![id], state })
    }
}
