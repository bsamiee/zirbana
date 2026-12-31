use core::{net::Ipv4Addr, num::NonZero};
use std::collections::BTreeSet;

use async_trait::async_trait;
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use serde_with::{NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Observation, Operation, Ownership, ProviderError, Refusal, Scope, Submission, http::omit_nulls};

use super::{PROVIDER, Status, observed};
use crate::networks::named;
use crate::resources::{Integrity, NatGateway, NatGatewayRequest, Placement, TimeoutSeconds};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct NativeGateway {
    id: String,
    name: String,
    region: String,
    state: Status,
    size: Option<NonZero<u64>>,
    vpcs: Option<BTreeSet<Placement>>,
    #[serde(flatten)]
    timeouts: TimeoutSeconds,
    egresses: Option<Egresses>,
}

#[derive(Debug, Clone, Deserialize)]
struct Egresses {
    public_gateways: Option<Vec<PublicGateway>>,
}

#[serde_as]
#[derive(Debug, Clone, Deserialize)]
struct PublicGateway {
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    ipv4: Option<Ipv4Addr>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for NatGateway {
    type Native = NativeGateway;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "vpc_nat_gateways", listings: &[("vpc_nat_gateways", &[])], tagged_as: None };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::None };

    fn check(_: &Team, wanted: &NatGatewayRequest<'_>) -> Result<(), ProviderError> {
        wanted.uplink.is_none().ok_or_else(|| PROVIDER.refuse("the NAT gateway", Refusal::Unsupported("the provider puts none into a subnet. Leave out its uplink")))
    }

    fn observe(_: &Team, native: NativeGateway, (): &()) -> Result<Observation<Self>, ProviderError> {
        let addresses = native.egresses.and_then(|egresses| egresses.public_gateways).into_iter().flatten().filter_map(|gateway| gateway.ipv4).collect();
        let gateway = Self { integrity: Integrity::Intact, size: native.size, placements: native.vpcs.unwrap_or_default(), uplink: None, addresses, timeouts: native.timeouts };
        Ok(observed(&native.id, native.name, Some(native.region), native.state.into(), gateway))
    }

    async fn create(team: &Team, wanted: NatGatewayRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let place = Placement { network: wanted.network.to_owned(), subnet: Some(wanted.subnet.to_owned()), default_gateway: false };
        let size = wanted.size.ok_or_else(|| ProviderError::incomplete(PROVIDER, "a NAT gateway size"))?;
        let body = gateway(&named(owner), size, wanted.timeouts, [&place], Some((team.region()?, wanted.addresses.first())));
        team.post(&["vpc_nat_gateways"], body).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, wanted: &NatGatewayRequest<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let held = &found.observed;
        let (name, size) = found.name.as_deref().zip(wanted.size.or(held.size)).ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        let body = gateway(name, size, wanted.timeouts.or(held.timeouts), &held.placements, None);
        team.client.submit(Method::PUT, <Self as Kind<Team>>::ENDPOINT.at(&found.identity.id), Some(&omit_nulls(body))).await
    }
}

fn gateway<'held>(
    name: &str,
    size: NonZero<u64>,
    TimeoutSeconds { tcp, udp, icmp }: TimeoutSeconds,
    placements: impl IntoIterator<Item = &'held Placement>,
    creation: Option<(&str, Option<&Ipv4Addr>)>,
) -> Value {
    let (region, address) = creation.unzip();
    let vpcs = placements.into_iter().map(|Placement { network, subnet, default_gateway }| json!({ "vpc_uuid": network, "subnet_uuid": subnet, "default_gateway": default_gateway }));
    json!({
        "name": name, "size": size, "vpcs": vpcs.collect_vec(), "tcp_timeout_seconds": tcp, "udp_timeout_seconds": udp, "icmp_timeout_seconds": icmp,
        "type": region.map(|_| "PUBLIC"), "region": region, "egresses": address.flatten().map(|address| json!({ "public_gateways": [{ "ipv4": address }] })),
    })
}
