use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::join_all, stream, stream::BoxStream};
use ipnet::IpNet;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, Reference, ResourceId, ResourceType, Revision, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Identity, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Submission, Supplier, azure};

use super::{NAME, Networks, named};
use crate::resources::{FirewallEffects, Integrity, Network, NetworkCapabilities, Occupant, Peering, PeeringRequest, Subnet, SubnetRequest};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod nat_gateway;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const NETWORKS: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "virtualNetworks", version: NETWORK_API };
const SUBNETS: ResourceType = ResourceType { name: "virtualNetworks/subnets", ..NETWORKS };
const PEERINGS: ResourceType = ResourceType { name: "virtualNetworks/virtualNetworkPeerings", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualNetwork {
    resource_guid: Option<String>,
    address_space: Option<AddressSpace>,
    #[serde(default)]
    subnets: Vec<azure::Resource<NativeSubnet>>,
    #[serde(default, rename = "virtualNetworkPeerings")]
    peerings: Vec<azure::Resource<NativePeering>>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AddressSpace {
    #[serde(default)]
    address_prefixes: BTreeSet<IpNet>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSubnet {
    address_prefix: Option<IpNet>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    address_prefixes: BTreeSet<IpNet>,
    network_security_group: Option<Reference>,
    nat_gateway: Option<Reference>,
    route_table: Option<Reference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ip_configurations: Vec<Reference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    private_endpoints: Vec<Reference>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl NativeSubnet {
    fn prefixes(&self) -> BTreeSet<IpNet> { self.address_prefix.into_iter().chain(self.address_prefixes.iter().copied()).collect() }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePeering {
    remote_virtual_network: Option<Reference>,
    remote_address_space: Option<AddressSpace>,
    remote_virtual_network_address_space: Option<AddressSpace>,
    peering_state: Option<PeeringState>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum PeeringState {
    Connected,
    Disconnected,
    #[serde(other)]
    Initiated,
}

impl NativePeering {
    fn is_severed(&self) -> bool { self.peering_state == Some(PeeringState::Disconnected) }

    fn is_outgrown(&self) -> bool {
        self.remote_address_space.as_ref().zip(self.remote_virtual_network_address_space.as_ref()).is_some_and(|(peered, current)| peered.address_prefixes != current.address_prefixes)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualMachine {
    vm_id: Option<String>,
    network_profile: Option<NetworkProfile>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Subscription {
    async fn occupants(&self, _: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError> {
        let Some(NativeSubnet { ip_configurations, private_endpoints, .. }) = Subnet::fetch(self, subnet).await?.and_then(|native| native.properties) else { return Ok(Vec::new()) };
        let users = ip_configurations.into_iter().chain(private_endpoints).filter_map(|held| held.id);
        join_all(users.map(|user| occupant(self, user))).await.into_iter().collect()
    }
}

async fn occupant(account: &Subscription, user: String) -> Result<Occupant, ProviderError> {
    let interface = ResourceId::parse(&user).and_then(|part| part.parent(NETWORK_INTERFACES.name, "ipConfigurations"));
    let Some(interface) = interface.filter(|interface| account.url(NETWORK_INTERFACES, interface).is_ok()) else { return Ok(Occupant::Other(user)) };
    let native = Natives::<azure::Resource<NetworkInterface>>::fetch(account, NETWORK_INTERFACES, interface).await?;
    let Some(id) = native.and_then(|native| native.properties?.virtual_machine?.id) else { return Ok(Occupant::Other(interface.to_owned())) };
    let machine = Natives::<azure::Resource<VirtualMachine>>::fetch(account, VIRTUAL_MACHINES, &id).await?;
    Ok(match machine.and_then(|machine| machine.properties?.vm_id) {
        Some(immutable) => Occupant::Machine(Identity { id, immutable }),
        None => Occupant::Other(id),
    })
}

// --- [NETWORKS]

#[async_trait]
impl Kind<Subscription> for Network {
    type Native = azure::Resource<VirtualNetwork>;

    const ENDPOINT: ResourceType = NETWORKS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> NetworkCapabilities { NetworkCapabilities { firewall: FirewallEffects { denies_unlisted: true, ends_connections: false }, .. } }

    fn check(_: &Subscription, spec: &&NetworkSpec) -> Result<(), ProviderError> {
        let is_addressed = spec.source != Source::Create || spec.prefixes.iter().any(|range| range.addr().is_ipv4());
        is_addressed.ok_or_else(|| PROVIDER.refuse("the new network", "creating it needs an IPv4 address range"))
    }

    fn id(account: &Subscription, _: &&NetworkSpec, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling_resource_id(account, NETWORKS, owner).map(Some) }

    fn observe(_: &Subscription, native: azure::Resource<VirtualNetwork>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, VirtualNetwork { resource_guid, address_space, .. }) = native.into_parts()?;
        let network = Self { prefixes: address_space.map_or_default(|space| space.address_prefixes), region: native.location.clone(), ..Self::default() };
        observed(native, resource_guid, network)
    }

    async fn create(account: &Subscription, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&spec, owner, json!({ "properties": { "addressSpace": { "addressPrefixes": spec.prefixes } } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, spec: &&NetworkSpec, attempt: Uuid) -> Result<Operation, ProviderError> {
        let change = |native: &mut azure::Resource<VirtualNetwork>| {
            let held = &mut native.properties.get_or_insert_default().address_space.get_or_insert_default().address_prefixes;
            held.retain(|range| !spec.prefixes.iter().any(|wanted| wanted.contains(range)));
            held.extend(&spec.prefixes);
            Ok(())
        };
        account.edit(NETWORKS, &found.identity.id, attempt, change).await
    }

    async fn check_removal(account: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let held = Self::fetch(account, &found.identity.id).await?.and_then(|native| native.properties);
        let is_empty = held.is_none_or(|held| held.subnets.is_empty() && held.peerings.is_empty());
        is_empty.ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("its subnets and peerings would go with it")))
    }
}

#[async_trait]
impl Kind<Subscription> for Subnet {
    type Native = azure::Resource<NativeSubnet>;

    const ENDPOINT: ResourceType = SUBNETS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn check(_: &Subscription, wanted: &SubnetRequest<'_>) -> Result<(), ProviderError> {
        let is_supported = wanted.prefix.addr().is_ipv4() && (2..=29).contains(&wanted.prefix.prefix_len());
        is_supported.ok_or_else(|| PROVIDER.refuse(wanted.prefix, Refusal::Unsupported("a subnet needs an IPv4 range between /2 and /29")))
    }

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<azure::Resource<NativeSubnet>, ProviderError>> { children(account, |network| network.subnets) }

    fn id(_: &Subscription, wanted: &SubnetRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(child_resource_id(wanted.network, SUBNETS, owner))) }

    fn observe(_: &Subscription, native: azure::Resource<NativeSubnet>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, held) = native.into_parts()?;
        let subnet = Self { network: parent_resource_id(native.path()?), prefixes: held.prefixes(), ipv6: None, location: None, default: false };
        observed(native, None, subnet).map(owned_by_name)
    }

    async fn create(account: &Subscription, wanted: SubnetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&wanted, owner, json!({ "properties": { "addressPrefix": wanted.prefix } })).await
    }
}

#[async_trait]
impl Kind<Subscription> for Peering {
    type Native = azure::Resource<NativePeering>;

    const ENDPOINT: ResourceType = PEERINGS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<azure::Resource<NativePeering>, ProviderError>> { children(account, |network| network.peerings) }

    fn id(_: &Subscription, wanted: &PeeringRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(child_resource_id(wanted.network, PEERINGS, owner))) }

    fn observe(_: &Subscription, native: azure::Resource<NativePeering>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, held) = native.into_parts()?;
        let remote = attached(held.remote_virtual_network.as_ref()).ok_or_else(|| native.incomplete())?;
        let is_stale = native.condition() == Condition::Ready && (held.is_severed() || held.is_outgrown());
        let peering = Self { network: parent_resource_id(native.path()?), remote, integrity: if is_stale { Integrity::Stale } else { Integrity::Intact } };
        let is_joined = held.peering_state == Some(PeeringState::Connected) && !is_stale;
        observed(native, None, peering).map(|found| ready_once(is_joined, owned_by_name(found)))
    }

    async fn create(account: &Subscription, wanted: PeeringRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "properties": { "remoteVirtualNetwork": { "id": wanted.remote }, "allowVirtualNetworkAccess": true } });
        let refused = match account.put::<Self>(&wanted, owner, body).await {
            Err(error) if matches!(&error, ProviderError::Answered { body: answer, .. } if answer.contains("RemotePeeringIsDisconnected")) => error,
            sent => return sent,
        };
        let severed = Supplier::<Self>::find(account, Lookup::Id(&child_resource_id(wanted.remote, PEERINGS, owner))).await?;
        let severed = severed.filter(|found| found.observed.integrity == Integrity::Stale).ok_or(refused)?;
        Self::delete(account, &severed, owner).await.map(|operation| Submission { id: None, operation })
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, _: &PeeringRequest<'_>, attempt: Uuid) -> Result<Operation, ProviderError> {
        let Some(native) = Self::fetch(account, &found.identity.id).await? else { return Ok(Operation::default()) };
        match native.properties.as_ref().filter(|_| native.condition() == Condition::Ready) {
            Some(held) if held.is_severed() => Self::delete(account, found, attempt).await,
            Some(held) if held.is_outgrown() => {
                let mut url = account.url(PEERINGS, &found.identity.id)?;
                url.query_pairs_mut().append_pair("syncRemoteAddressSpace", "true");
                account.client.change(Method::PUT, &url, native.etag.as_deref().map(Revision::Match), attempt, Some(&json!(native))).await
            }
            Some(_) | None => Ok(Operation::default()),
        }
    }
}

fn children<P: Send + 'static>(account: &Subscription, held: fn(VirtualNetwork) -> Vec<azure::Resource<P>>) -> BoxStream<'_, Result<azure::Resource<P>, ProviderError>> {
    account.resources::<VirtualNetwork>(NETWORKS).map_ok(move |network| stream::iter(network.properties.map_or_default(held).into_iter().map(Ok))).try_flatten().boxed()
}

// --- [IDENTITIES]

fn sibling_resource_id(account: &Subscription, kind: ResourceType, owner: Uuid) -> Result<String, ProviderError> { Ok(account.url(kind, &named(owner))?.path().to_ascii_lowercase()) }

fn child_resource_id(network: &str, kind: ResourceType, owner: Uuid) -> String { format!("{network}{}/{}", kind.name.trim_start_matches(NETWORKS.name).to_ascii_lowercase(), named(owner)) }

fn parent_resource_id(id: &str) -> String { id.rsplitn(3, '/').nth(2).unwrap_or_default().to_ascii_lowercase() }

fn attached(reference: Option<&Reference>) -> Option<String> { reference?.id.as_deref().map(str::to_ascii_lowercase) }

fn reference(id: &str) -> Reference { Reference { id: Some(id.to_owned()), ..Reference::default() } }

fn owner_of(id: &str) -> Option<Owner> { Owner::named(NAME, id.rsplit('/').next()?) }

fn owned<P>(native: &azure::Resource<P>, owner: Uuid) -> Result<(), ProviderError> {
    (native.owner() == Some(Owner::Request(owner))).ok_or_else(|| PROVIDER.refuse(native.id.as_deref().unwrap_or("the Azure resource"), Refusal::Foreign))
}

// --- [ATTACHMENTS]

async fn attach(account: &Subscription, field: fn(&mut NativeSubnet) -> &mut Option<Reference>, subnet: &str, id: &str, is_attached: bool, attempt: Uuid) -> Result<Operation, ProviderError> {
    let change = |native: &mut azure::Resource<NativeSubnet>| {
        let held = field(native.properties.get_or_insert_default());
        let is_free = held.as_ref().and_then(|held| held.id.as_deref()).is_none_or(|held| held.eq_ignore_ascii_case(id));
        *held = is_attached.then(|| reference(id));
        is_free.ok_or_else(|| PROVIDER.refuse(format_args!("{subnet}, which uses another one than {id}"), Refusal::Foreign))
    };
    account.edit(SUBNETS, subnet, attempt, change).await
}

// --- [OBSERVATIONS]

fn observed<T>(native: azure::Resource<()>, guid: Option<String>, observed: T) -> Result<Observation<T>, ProviderError> {
    let id = native.path()?.to_ascii_lowercase();
    azure::Resource { id: Some(id.clone()), ..native }.observe(Some(guid.unwrap_or(id)), observed)
}

fn owned_by_name<T>(found: Observation<T>) -> Observation<T> { Observation { owner: owner_of(&found.identity.id), ..found } }

fn ready_once<T>(is_whole: bool, found: Observation<T>) -> Observation<T> {
    let condition = if found.is_ready() { is_whole.into() } else { found.condition };
    Observation { condition, ..found }
}
