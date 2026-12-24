use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{ResourceType, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode as Code};
use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::aws::write_error;
use zirbana_accounts::ec2::{filter, observation, once, owner_tags};
use zirbana_accounts::{Observation, Owner, ProviderError, Submission};

use super::{PROVIDER, Request, missing};
use crate::resources::{Network, Peering, Resource, State};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(client: &Client, request: &Request<'_>, remote: &str, accepts: bool) -> Result<Option<Observation<Resource>>, ProviderError> {
    let network = request.network_id();
    let (requester, accepter) = if accepts { (remote, network) } else { (network, remote) };
    let found = super::vpc_peerings(client, Some(vec![filter("requester-vpc-info.vpc-id", requester), filter("accepter-vpc-info.vpc-id", accepter)])).try_collect::<Vec<_>>().await?;
    PROVIDER.unique(request.lookup(), found.into_iter().filter(is_live))?.map(|native| peering(&native, accepts.then_some(request.owner))).transpose()
}

pub(super) async fn put(client: &Client, request: &Request<'_>, (remote, network): (&str, &Network), accepts: bool, found: Option<&Observation<Resource>>) -> Result<Submission, ProviderError> {
    let answered = match found {
        Some(found) if accepts => {
            let acceptance = client.accept_vpc_peering_connection().vpc_peering_connection_id(&found.identity.id).send().await;
            acceptance.map_err(write_error("accept the VPC peering"))?.vpc_peering_connection
        }
        None if !accepts => {
            let region = network.region.as_deref().ok_or_else(|| PROVIDER.refuse(remote, "a peering needs the region of both networks"))?;
            let creation = client.create_vpc_peering_connection().vpc_id(request.network_id()).peer_vpc_id(remote).peer_region(region).set_peer_owner_id(network.account.clone());
            creation
                .tag_specifications(owner_tags(ResourceType::VpcPeeringConnection, request.owner))
                .customize()
                .config_override(once())
                .send()
                .await
                .map_err(write_error("request the VPC peering"))?
                .vpc_peering_connection
        }
        _ => return Ok(Submission { id: None, operation: None }),
    };
    let id = answered.and_then(|native| native.vpc_peering_connection_id).ok_or_else(|| missing(request.owner).unconfirmed())?;
    Ok(Submission::new(id, None))
}

pub(super) fn peering(native: &VpcPeeringConnection, accepter: Option<Uuid>) -> Result<Observation<Resource>, ProviderError> {
    let ends = [native.requester_vpc_info(), native.accepter_vpc_info()].map(|end| end.and_then(|end| end.vpc_id()).unwrap_or_default().to_owned());
    let [network, remote] = ends;
    let (network, remote) = if accepter.is_some() { (remote, network) } else { (network, remote) };
    let state = match code(native) {
        Some(Code::Active) => State::Active,
        Some(Code::PendingAcceptance | Code::Provisioning | Code::InitiatingRequest) => State::Pending,
        Some(Code::Deleting) => State::Deleting,
        code => State::Other(code.map_or_default(|code| code.as_str().to_owned())),
    };
    let ready = state == State::Active;
    let found = observation(native.vpc_peering_connection_id(), native.tags(), ready, Peering { network, remote, state }.into())?;
    Ok(Observation { owner: found.owner.or(accepter.map(Owner::Request)), ..found })
}

pub(super) fn is_live(native: &VpcPeeringConnection) -> bool { !matches!(code(native), Some(Code::Deleted | Code::Rejected | Code::Expired | Code::Failed)) }

fn code(native: &VpcPeeringConnection) -> Option<&Code> { native.status().and_then(|status| status.code()) }
