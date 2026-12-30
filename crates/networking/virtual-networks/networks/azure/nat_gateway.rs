use core::{future::ready, net::Ipv4Addr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{PUBLIC_ADDRESSES, Reference, ResourceType, Subscription};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Natives, Observation, Operation, Ownership, ProviderError, Refusal, Submission, azure};

use super::{NETWORKS, PROVIDER, attached, observed, owned, parent_resource_id, rewrite, sibling_resource_id, unsettled, update_subnet_attachment};
use crate::networks::named;
use crate::resources::{NatGateway, NatGatewayCapabilities, NatGatewayRequest, Placement, State, TimeoutSeconds};
use crate::topology::NatSpec;

// --- [VALUES] --------------------------------------------------------------------------

const NAT_GATEWAYS: ResourceType = ResourceType { name: "natGateways", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gateway {
    provisioning_state: Option<PollerStatus>,
    idle_timeout_in_minutes: Option<NonZero<u32>>,
    #[serde(default)]
    public_ip_addresses: Vec<Reference>,
    #[serde(default)]
    public_ip_prefixes: Vec<Reference>,
    #[serde(default)]
    subnets: Vec<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_supported(nat: &NatSpec) -> bool {
    let TimeoutSeconds { tcp, udp, icmp } = nat.timeouts;
    let is_timed = udp.or(icmp).is_none() && tcp.is_none_or(|tcp| (240..=7_200).contains(&tcp.get()) && tcp.get().is_multiple_of(60));
    is_timed && nat.size.is_none() && nat.addresses.len() <= 16
}

#[async_trait]
impl Kind<Subscription> for NatGateway {
    type Native = azure::Resource<Value>;

    const ENDPOINT: ResourceType = NAT_GATEWAYS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> NatGatewayCapabilities { NatGatewayCapabilities { attaches_subnets: true, ..NatGatewayCapabilities::default() } }

    fn id(account: &Subscription, _: &NatGatewayRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling_resource_id(account, NAT_GATEWAYS, owner).map(Some) }

    async fn observe(account: &Subscription, native: azure::Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let Gateway { provisioning_state, idle_timeout_in_minutes, public_ip_addresses, public_ip_prefixes, subnets } = native.decode()?;
        let placements =
            subnets.iter().filter_map(|subnet| attached(Some(subnet))).map(|subnet| Placement { network: parent_resource_id(&subnet), subnet: Some(subnet), default_gateway: false }).collect();
        let state = unsettled(provisioning_state.as_ref()).unwrap_or(if public_ip_addresses.is_empty() && public_ip_prefixes.is_empty() { State::Stale } else { State::Active });
        let tcp = idle_timeout_in_minutes.and_then(|minutes| minutes.checked_mul(NonZero::new(60)?));
        let timeouts = TimeoutSeconds { tcp, ..TimeoutSeconds::default() };
        let found = observed(native, Self { state, size: None, placements, uplink: None, addresses: BTreeSet::new(), timeouts })?;
        let own = found.owning_request().filter(|_| state == State::Stale).map(|owner| own_address(&found.identity.id, owner));
        let held = join_all(public_ip_addresses.iter().filter_map(|held| held.id.as_deref()).chain(own.as_deref()).map(|id| account.fetch(PUBLIC_ADDRESSES, id))).await;
        let addresses = held.into_iter().filter_map(Result::transpose).filter_map_ok(|held| address(&held)).collect::<Result<_, _>>()?;
        Ok(Observation { ready: found.ready && state == State::Active, ..found.map(|gateway| Self { addresses, ..gateway }) })
    }

    async fn create(account: &Subscription, wanted: NatGatewayRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let properties = json!({ "idleTimeoutInMinutes": minutes(wanted.timeouts), "publicIpAddresses": references(account, wanted.addresses).await? });
        account.put::<Self>(&wanted, owner, json!({ "sku": { "name": "Standard" }, "zones": account.zones(), "properties": properties })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &NatGatewayRequest<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let added = match (found.observed.state, wanted.addresses.is_empty()) {
            (State::Active, _) if found.observed.placements.is_empty() => return update_subnet_attachment(account, NAT_GATEWAYS, wanted.subnet, (None, Some(id)), attempt).await,
            (State::Stale, true) => {
                let owner = PROVIDER.owner(found)?;
                let own = own_address(id, owner);
                if let Some(address) = account.fetch(PUBLIC_ADDRESSES, &own).await? {
                    owned(&address, owner)?;
                } else {
                    let properties = json!({ "publicIPAllocationMethod": "Static", "publicIPAddressVersion": "IPv4" });
                    let body = account.tracked(owner, json!({ "sku": { "name": "Standard" }, "zones": account.zones(), "properties": properties }))?;
                    return account.place(PUBLIC_ADDRESSES, &own, attempt, body).await.map(|placed| placed.operation);
                }
                vec![json!({ "id": own })]
            }
            (State::Stale, false) => references(account, wanted.addresses).await?,
            _ => Vec::new(),
        };
        let change = |native: &mut azure::Resource<Value>| {
            let settings = native.properties.get_or_insert_default();
            minutes(wanted.timeouts).into_iter().for_each(|minutes| settings["idleTimeoutInMinutes"] = minutes.into());
            rewrite(native, "publicIpAddresses", |held| Ok(held.iter().map(|held| json!(held)).chain(added.iter().cloned()).collect()))
        };
        account.edit(NAT_GATEWAYS, id, attempt, change).await
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        if let Some(subnet) = found.observed.placements.first().and_then(|place| place.subnet.as_deref()) {
            (found.observed.placements.len() == 1).ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("several subnets share this NAT gateway")))?;
            return update_subnet_attachment(account, NAT_GATEWAYS, subnet, (Some(&found.identity.id), None), attempt).await;
        }
        let owner = PROVIDER.owner(found)?;
        let bought = account.fetch(PUBLIC_ADDRESSES, &own_address(&found.identity.id, owner)).await?;
        bought.as_ref().map(|address| owned(address, owner)).transpose()?;
        match bought {
            None => account.erase(NAT_GATEWAYS, found, attempt).await,
            Some(bought) if found.observed.state == State::Stale => account.discard(PUBLIC_ADDRESSES, bought.path()?, bought.etag.as_deref(), attempt).await,
            Some(_) => {
                let change = |native: &mut azure::Resource<Value>| ["publicIpAddresses", "publicIpPrefixes"].into_iter().try_for_each(|field| rewrite(native, field, |_| Ok(Vec::new())));
                account.edit(NAT_GATEWAYS, &found.identity.id, attempt, change).await
            }
        }
    }
}

fn own_address(gateway: &str, owner: Uuid) -> String { format!("{}/{}/{}", parent_resource_id(gateway), PUBLIC_ADDRESSES.name.to_ascii_lowercase(), named(owner)) }

fn minutes(timeouts: TimeoutSeconds) -> Option<u32> { timeouts.tcp.map(|tcp| tcp.get() / 60) }

fn address(native: &azure::Resource<Value>) -> Option<Ipv4Addr> { native.properties.as_ref()?["ipAddress"].as_str()?.parse().ok() }

async fn references(account: &Subscription, addresses: &BTreeSet<Ipv4Addr>) -> Result<Vec<Value>, ProviderError> {
    let listed = stream::iter((!addresses.is_empty()).then(|| account.resources::<Value>(PUBLIC_ADDRESSES))).flatten();
    let held = listed.try_filter_map(|native| ready(Ok(address(&native).zip(native.id)))).try_collect::<BTreeMap<_, _>>().await?;
    addresses.iter().map(|ip| held.get(ip).map(|id| json!({ "id": id })).ok_or_else(|| PROVIDER.refuse(ip, Refusal::Absent))).collect()
}
