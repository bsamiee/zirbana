use core::{net::Ipv4Addr, num::NonZero};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{NoneAsEmptyString, serde_as, with_suffix};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, PROVIDER, Team};
use zirbana_accounts::{Kind, Observation, Operation, ProviderError, Refusal, Scope, Submission};

use super::{Status, observed};
use crate::networks::named;
use crate::resources::{Integrity, NatGateway, NatGatewayRequest, Placement, TimeoutSeconds};

// --- [TYPES] ---------------------------------------------------------------------------

with_suffix!(timeout_seconds "_timeout_seconds");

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
    #[serde(flatten, with = "timeout_seconds")]
    timeouts: TimeoutSeconds,
    egresses: Option<Egresses>,
}

impl NativeGateway {
    fn configured(self, wanted: &NatGatewayRequest<'_>) -> Self { Self { size: wanted.size.or(self.size), timeouts: wanted.timeouts.or(self.timeouts), ..self } }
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
        let placements = native.vpcs.into_iter().flatten().map(|held| Placement { network: held.vpc_uuid, subnet: held.subnet_uuid }).collect();
        let gateway = Self { integrity: Integrity::Intact, size: native.size, placements, uplink: None, addresses, timeouts: native.timeouts };
        Ok(observed(&native.id, native.name, native.region, state.into(), gateway))
    }

    fn check(_: &Team, wanted: &NatGatewayRequest<'_>) -> Result<(), ProviderError> {
        wanted.uplink.is_none().ok_or_else(|| PROVIDER.refuse("the NAT gateway", Refusal::Unsupported("the provider puts none into a subnet. Leave out its uplink")))
    }

    async fn create(team: &Team, wanted: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let vpcs = Some(vec![Attachment { vpc_uuid: wanted.network.to_owned(), subnet_uuid: Some(wanted.subnet.to_owned()), default_gateway: false }]);
        let (region, kind) = (Some(team.region()?.to_owned()), Some("PUBLIC".to_owned()));
        let egresses = wanted.addresses.first().map(|address| Egresses { public_gateways: Some(vec![PublicGateway { ipv4: Some(*address) }]) });
        let gateway = NativeGateway { name: named(owner), region, kind, vpcs, egresses, ..NativeGateway::default() };
        team.post(&["vpc_nat_gateways"], json!(gateway.configured(&wanted))).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, wanted: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let changed = NativeGateway { region: None, kind: None, egresses: None, ..Self::current(team, found).await?.configured(wanted) };
        team.client.submit(Method::PUT, <Self as Kind<Team>>::ENDPOINT.at(&found.identity.id), Some(&changed)).await
    }
}
