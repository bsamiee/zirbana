use async_trait::async_trait;
use aws_sdk_ec2::types::{ResourceType, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode, VpcPeeringConnectionVpcInfo};
use futures::future::join;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{account_id, read_error, write_error};
use zirbana_accounts::{Operation, ProviderError};

use super::{Networks, PROVIDER, filter, is_owned, missing, owner_tags, refused};
use crate::networks::{Network, Outcome};
use crate::peerings::{Pair, PeeringLink, PeeringProvider, PeeringState};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl PeeringProvider for Pair<Networks> {
    async fn links(&self) -> Result<Vec<Option<PeeringLink>>, ProviderError> { self.find().await?.map(|(native, ..)| self.link(&native)).transpose().map(|link| vec![link]) }

    async fn connect(&self, _: usize, pending: Option<&PeeringLink>, request: Uuid) -> Result<Outcome<PeeringLink>, ProviderError> {
        let native = match self.find().await? {
            Some((native, _, accepter)) => {
                let current = self.link(&native)?;
                match pending {
                    Some(held) if held.identity != current.identity => return Err(refused(&self.name, "the VPC peering changed before it could be accepted")),
                    Some(_) if current.state == PeeringState::PendingAcceptance =>
                        accepter.client.accept_vpc_peering_connection().vpc_peering_connection_id(&current.identity).send().await.map_err(write_error("accept VPC peering"))?.vpc_peering_connection,
                    Some(_) => return Ok(Outcome::Ready(current)),
                    None if current.owned => return Ok(Outcome::Ready(current)),
                    None => return Err(refused(&self.name, "the VPC peering has another owner")),
                }
            }
            None if pending.is_some() => return Err(refused(&self.name, "the VPC peering disappeared before it could be accepted")),
            None => {
                let [(requester, local), (accepter, remote)] = &self.sides;
                let creation = requester.once.create_vpc_peering_connection().vpc_id(&local.id).peer_vpc_id(&remote.id).peer_region(self.region(accepter)?);
                let creation = creation.peer_owner_id(account_id(&accepter.config).await?).tag_specifications(owner_tags(&self.name, ResourceType::VpcPeeringConnection, request));
                creation.send().await.map_err(write_error("request the VPC peering"))?.vpc_peering_connection
            }
        };
        native.ok_or_else(|| missing(&self.name)).and_then(|native| self.link(&native)).map(Outcome::Ready).map_err(ProviderError::unconfirmed)
    }

    async fn disconnect(&self, _: usize, link: &PeeringLink, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        match self.find().await? {
            Some((native, requester, _)) if native.vpc_peering_connection_id() == Some(&link.identity) =>
                requester.client.delete_vpc_peering_connection().vpc_peering_connection_id(&link.identity).send().await.map(|_| None).map_err(write_error("delete the VPC peering")),
            Some(_) => Err(refused(&self.name, "the VPC peering changed before it could be deleted")),
            None => Ok(None),
        }
    }
}

impl Pair<Networks> {
    fn link(&self, native: &VpcPeeringConnection) -> Result<PeeringLink, ProviderError> {
        let state = match native.status().and_then(|status| status.code()) {
            Some(VpcPeeringConnectionStateReasonCode::Active) => PeeringState::Active,
            Some(VpcPeeringConnectionStateReasonCode::PendingAcceptance) => PeeringState::PendingAcceptance,
            Some(VpcPeeringConnectionStateReasonCode::Provisioning | VpcPeeringConnectionStateReasonCode::InitiatingRequest) => PeeringState::Provisioning,
            Some(VpcPeeringConnectionStateReasonCode::Deleting) => PeeringState::Deleting,
            _ => PeeringState::Unknown,
        };
        let identity = native.vpc_peering_connection_id().ok_or_else(|| missing(&self.name))?.to_owned();
        Ok(PeeringLink { identity, state, owned: is_owned(native.tags(), &self.name) })
    }

    async fn find(&self) -> Result<Option<(VpcPeeringConnection, &Networks, &Networks)>, ProviderError> {
        let [left, right] = &self.sides;
        let (forward, reverse) = join(self.requested(left, right), self.requested(right, left)).await;
        let found = forward?.into_iter().map(|native| (native, &left.0, &right.0)).chain(reverse?.into_iter().map(|native| (native, &right.0, &left.0)));
        found.at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, &self.name))
    }

    async fn requested(&self, (requester, local): &(Networks, Network), (accepter, remote): &(Networks, Network)) -> Result<Vec<VpcPeeringConnection>, ProviderError> {
        let (source, target) = (self.region(requester)?, self.region(accepter)?);
        let is_end = |info: Option<&VpcPeeringConnectionVpcInfo>, network: &Network, region: &str| {
            info.is_some_and(|info| info.vpc_id() == Some(&network.id) && info.region().is_none_or(|actual| actual == region))
        };
        let request = requester.client.describe_vpc_peering_connections().filters(filter("requester-vpc-info.vpc-id", &local.id)).filters(filter("accepter-vpc-info.vpc-id", &remote.id));
        let mut found: Vec<VpcPeeringConnection> = request.into_paginator().items().send().try_collect().await.map_err(read_error("read VPC peerings"))?;
        found.retain(|native| {
            let is_ended = matches!(
                native.status().and_then(|status| status.code()),
                Some(
                    VpcPeeringConnectionStateReasonCode::Deleted
                        | VpcPeeringConnectionStateReasonCode::Rejected
                        | VpcPeeringConnectionStateReasonCode::Expired
                        | VpcPeeringConnectionStateReasonCode::Failed
                )
            );
            !is_ended && is_end(native.requester_vpc_info(), local, source) && is_end(native.accepter_vpc_info(), remote, target)
        });
        Ok(found)
    }

    fn region<'networks>(&self, networks: &'networks Networks) -> Result<&'networks str, ProviderError> {
        networks.config.region().map(AsRef::as_ref).ok_or_else(|| refused(&self.name, "a peering needs the region of both networks"))
    }
}
