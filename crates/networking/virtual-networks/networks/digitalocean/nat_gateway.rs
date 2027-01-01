use core::{net::Ipv4Addr, num::NonZero};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{NoneAsEmptyString, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, PROVIDER, Team};
use zirbana_accounts::{Kind, Observation, Operation, ProviderError, Refusal, Scope, Submission};

use super::{Status, observed};
use crate::networks::named;
use crate::resources::{Integrity, NatGateway, NatGatewayRequest, Placement, TimeoutSeconds};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct NativeGateway {
    #[serde(skip_serializing)]
    id: String,
    #[serde(skip_serializing)]
    state: Option<Status>,
    name: String,
    region: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    size: Option<NonZero<u64>>,
    vpcs: Option<Vec<Attachment>>,
    tcp_timeout_seconds: Option<NonZero<u32>>,
    udp_timeout_seconds: Option<NonZero<u32>>,
    icmp_timeout_seconds: Option<NonZero<u32>>,
    egresses: Option<Egresses>,
}

impl NativeGateway {
    fn new(name: String, size: NonZero<u64>, TimeoutSeconds { tcp, udp, icmp }: TimeoutSeconds, vpcs: impl IntoIterator<Item = Placement>) -> Self {
        let vpcs = vpcs.into_iter().map(|Placement { network, subnet, default_gateway }| Attachment { vpc_uuid: network, subnet_uuid: subnet, default_gateway });
        Self { name, size: Some(size), vpcs: Some(vpcs.collect()), tcp_timeout_seconds: tcp, udp_timeout_seconds: udp, icmp_timeout_seconds: icmp, ..Self::default() }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Attachment {
    vpc_uuid: String,
    subnet_uuid: Option<String>,
    #[serde(default)]
    default_gateway: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Egresses {
    public_gateways: Option<Vec<PublicGateway>>,
}

#[serde_as]
#[derive(Debug, Clone, Deserialize, Serialize)]
struct PublicGateway {
    #[serde(default)]
    #[serde_as(as = "NoneAsEmptyString")]
    ipv4: Option<Ipv4Addr>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Kind<Team> for NatGateway {
    type Native = NativeGateway;

    const ENDPOINT: Endpoint = Endpoint { collections: &["vpc_nat_gateways"], .. };

    fn observe(_: &Team, native: NativeGateway, (): &()) -> Result<Observation<Self>, ProviderError> {
        let state = native.state.ok_or_else(|| ProviderError::incomplete(PROVIDER, &native.id))?;
        let addresses = native.egresses.and_then(|egresses| egresses.public_gateways).into_iter().flatten().filter_map(|gateway| gateway.ipv4).collect();
        let placements = native.vpcs.into_iter().flatten().map(|held| Placement { network: held.vpc_uuid, subnet: held.subnet_uuid, default_gateway: held.default_gateway }).collect();
        let timeouts = TimeoutSeconds { tcp: native.tcp_timeout_seconds, udp: native.udp_timeout_seconds, icmp: native.icmp_timeout_seconds };
        let gateway = Self { integrity: Integrity::Intact, size: native.size, placements, uplink: None, addresses, timeouts };
        Ok(observed(&native.id, native.name, native.region, state.into(), gateway))
    }

    fn check(_: &Team, wanted: &NatGatewayRequest<'_>) -> Result<(), ProviderError> {
        wanted.uplink.is_none().ok_or_else(|| PROVIDER.refuse("the NAT gateway", Refusal::Unsupported("the provider puts none into a subnet. Leave out its uplink")))
    }

    async fn create(team: &Team, wanted: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let place = Placement { network: wanted.network.to_owned(), subnet: Some(wanted.subnet.to_owned()), default_gateway: false };
        let size = wanted.size.ok_or_else(|| ProviderError::incomplete(PROVIDER, "a NAT gateway size"))?;
        let (region, kind) = (Some(team.region()?.to_owned()), Some("PUBLIC".to_owned()));
        let egresses = wanted.addresses.first().map(|address| Egresses { public_gateways: Some(vec![PublicGateway { ipv4: Some(*address) }]) });
        team.post(&["vpc_nat_gateways"], json!(NativeGateway { region, kind, egresses, ..NativeGateway::new(named(owner), size, wanted.timeouts, [place]) })).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, wanted: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let held = &found.observed;
        let (name, size) = found.name.clone().zip(wanted.size.or(held.size)).ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
        let changed = NativeGateway::new(name, size, wanted.timeouts.or(held.timeouts), held.placements.iter().cloned());
        team.client.submit(Method::PUT, <Self as Kind<Team>>::ENDPOINT.at(&found.identity.id), Some(&changed)).await
    }
}
