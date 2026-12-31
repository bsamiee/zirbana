use core::{future::ready, net::Ipv4Addr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{PUBLIC_ADDRESSES, PublicAddress, Reference, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Natives, Observation, Operation, Ownership, ProviderError, Refusal, Submission, azure};

use super::{NETWORKS, PROVIDER, attach, attached, observed, owned, parent_resource_id, ready_once, reference, sibling_resource_id};
use crate::networks::named;
use crate::resources::{Integrity, NatGateway, NatGatewayCapabilities, NatGatewayRequest, Placement, TimeoutSeconds};

// --- [VALUES] --------------------------------------------------------------------------

const NAT_GATEWAYS: ResourceType = ResourceType { name: "natGateways", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Gateway {
    resource_guid: Option<String>,
    idle_timeout_in_minutes: Option<NonZero<u32>>,
    #[serde(default)]
    public_ip_addresses: Vec<Reference>,
    #[serde(default)]
    public_ip_prefixes: Vec<Reference>,
    #[serde(default)]
    subnets: Vec<Reference>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl Gateway {
    fn is_stale<P>(&self, native: &azure::Resource<P>) -> bool {
        self.public_ip_addresses.is_empty() && self.public_ip_prefixes.is_empty() && !matches!(native.condition(), Condition::Pending | Condition::Leaving)
    }

    fn own_address<P>(&self, native: &azure::Resource<P>) -> Option<String> { Some(own_address(native.path().ok().filter(|_| self.is_stale(native))?, native.owner()?.request()?)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for NatGateway {
    type Native = azure::Resource<Gateway>;
    type Related = ResourceIndex<PublicAddress>;

    const ENDPOINT: ResourceType = NAT_GATEWAYS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> NatGatewayCapabilities { NatGatewayCapabilities { attaches_subnets: true, ..NatGatewayCapabilities::default() } }

    fn check(_: &Subscription, wanted: &NatGatewayRequest<'_>) -> Result<(), ProviderError> {
        let TimeoutSeconds { tcp, udp, icmp } = wanted.timeouts;
        let is_timed = udp.or(icmp).is_none() && tcp.is_none_or(|tcp| (240..=7_200).contains(&tcp.get()) && tcp.get().is_multiple_of(60));
        let is_supported = is_timed && wanted.size.is_none() && wanted.uplink.is_none() && wanted.addresses.len() <= 16;
        let limits = Refusal::Unsupported("it takes neither a size nor an uplink, at most 16 addresses, and a timeout for TCP alone, of 4 to 120 whole minutes");
        is_supported.ok_or_else(|| PROVIDER.refuse("the NAT gateway", limits))
    }

    fn id(account: &Subscription, _: &NatGatewayRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling_resource_id(account, NAT_GATEWAYS, owner).map(Some) }

    async fn related(account: &Subscription, natives: &[azure::Resource<Gateway>]) -> Result<ResourceIndex<PublicAddress>, ProviderError> {
        let gateways = natives.iter().filter_map(|native| Some((native, native.properties.as_ref()?)));
        let addresses = gateways.flat_map(|(native, gateway)| gateway.public_ip_addresses.iter().filter_map(|held| held.id.clone()).chain(gateway.own_address(native)));
        account.related(PUBLIC_ADDRESSES, addresses.collect()).await
    }

    fn observe(_: &Subscription, native: azure::Resource<Gateway>, addresses: &ResourceIndex<PublicAddress>) -> Result<Observation<Self>, ProviderError> {
        let (native, gateway) = native.into_parts()?;
        let (is_stale, own) = (gateway.is_stale(&native), gateway.own_address(&native));
        let held = gateway.public_ip_addresses.iter().filter_map(|held| held.id.as_deref()).chain(own.as_deref());
        let placements = gateway.subnets.iter().filter_map(|subnet| attached(Some(subnet)));
        let tcp = gateway.idle_timeout_in_minutes.and_then(|minutes| minutes.checked_mul(NonZero::new(60)?));
        let observation = Self {
            integrity: if is_stale { Integrity::Stale } else { Integrity::Intact },
            size: None,
            placements: placements.map(|subnet| Placement { network: parent_resource_id(&subnet), subnet: Some(subnet), default_gateway: false }).collect(),
            uplink: None,
            addresses: held.filter_map(|id| addresses.properties(id)?.ipv4()).collect(),
            timeouts: TimeoutSeconds { tcp, ..TimeoutSeconds::default() },
        };
        observed(native, gateway.resource_guid, observation).map(|found| ready_once(!is_stale, found))
    }

    async fn create(account: &Subscription, wanted: NatGatewayRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let properties = json!({ "idleTimeoutInMinutes": minutes(wanted.timeouts), "publicIpAddresses": references(account, wanted.addresses).await? });
        account.put::<Self>(&wanted, owner, json!({ "sku": { "name": "Standard" }, "zones": account.zones(), "properties": properties })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, wanted: &NatGatewayRequest<'_>, attempt: Uuid) -> Result<Operation, ProviderError> {
        let id = &found.identity.id;
        let added = match (found.observed.integrity, wanted.addresses.is_empty()) {
            (Integrity::Stale, true) => {
                let owner = PROVIDER.owner(found)?;
                let own = own_address(id, owner);
                let Some(address) = Natives::<azure::Resource<PublicAddress>>::fetch(account, PUBLIC_ADDRESSES, &own).await? else {
                    let properties = json!({ "publicIPAllocationMethod": "Static", "publicIPAddressVersion": "IPv4" });
                    let body = json!({ "sku": { "name": "Standard" }, "zones": account.zones(), "properties": properties });
                    return account.place(PUBLIC_ADDRESSES, &own, Some(owner), attempt, body).await.map(Operation::from);
                };
                owned(&address, owner)?;
                vec![reference(&own)]
            }
            (Integrity::Stale, false) => references(account, wanted.addresses).await?,
            (Integrity::Intact | Integrity::Ended, _) if found.is_ready() && found.observed.placements.is_empty() =>
                return attach(account, |held| &mut held.nat_gateway, wanted.subnet, id, true, attempt).await,
            (Integrity::Intact | Integrity::Ended, _) => Vec::new(),
        };
        let change = |native: &mut azure::Resource<Gateway>| {
            let gateway = native.properties.get_or_insert_default();
            gateway.idle_timeout_in_minutes = minutes(wanted.timeouts).or(gateway.idle_timeout_in_minutes);
            gateway.public_ip_addresses.extend(added.iter().cloned());
            Ok(())
        };
        account.edit(NAT_GATEWAYS, id, attempt, change).await
    }

    async fn delete(account: &Subscription, found: &Observation<Self>, attempt: Uuid) -> Result<Operation, ProviderError> {
        let id = &found.identity.id;
        if let Some(subnet) = found.observed.placements.first().and_then(|place| place.subnet.as_deref()) {
            (found.observed.placements.len() == 1).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("several subnets share this NAT gateway")))?;
            return attach(account, |held| &mut held.nat_gateway, subnet, id, false, attempt).await;
        }
        let owner = PROVIDER.owner(found)?;
        let Some(bought) = Natives::<azure::Resource<PublicAddress>>::fetch(account, PUBLIC_ADDRESSES, &own_address(id, owner)).await? else {
            return Natives::<azure::Resource<Gateway>>::erase(account, NAT_GATEWAYS, found, attempt).await;
        };
        owned(&bought, owner)?;
        if found.observed.integrity == Integrity::Stale {
            return account.discard(PUBLIC_ADDRESSES, bought.path()?, bought.etag.as_deref(), attempt).await;
        }
        let change = |native: &mut azure::Resource<Gateway>| {
            let gateway = native.properties.get_or_insert_default();
            (gateway.public_ip_addresses, gateway.public_ip_prefixes) = (Vec::new(), Vec::new());
            Ok(())
        };
        account.edit(NAT_GATEWAYS, id, attempt, change).await
    }
}

fn own_address(gateway: &str, owner: Uuid) -> String { format!("{}/{}/{}", parent_resource_id(gateway), PUBLIC_ADDRESSES.name.to_ascii_lowercase(), named(owner)) }

fn minutes(timeouts: TimeoutSeconds) -> Option<NonZero<u32>> { timeouts.tcp.and_then(|tcp| NonZero::new(tcp.get() / 60)) }

async fn references(account: &Subscription, addresses: &BTreeSet<Ipv4Addr>) -> Result<Vec<Reference>, ProviderError> {
    let listed = stream::iter((!addresses.is_empty()).then(|| account.resources::<PublicAddress>(PUBLIC_ADDRESSES))).flatten();
    let held = listed.try_filter_map(|native| ready(Ok(native.properties.as_ref().and_then(PublicAddress::ipv4).zip(native.id)))).try_collect::<BTreeMap<_, _>>().await?;
    addresses.iter().map(|ip| held.get(ip).map(|id| reference(id)).ok_or_else(|| PROVIDER.refuse(ip, Refusal::Absent))).collect()
}
