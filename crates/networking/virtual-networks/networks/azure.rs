use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use futures::{StreamExt, TryStreamExt, future::join_all, stream, stream::BoxStream};
use ipnet::IpNet;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, NETWORK_INTERFACES, Reference, ResourceType, Revision, Subscription, VIRTUAL_MACHINES, is_pending};
use zirbana_accounts::{
    Guarantees, Idempotency, Identity, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Submission, Supplier, azure, http::omit_nulls,
};

use super::{Claim, NAME, Networks, named};
use crate::resources::{FirewallEffects, Network, NetworkCapabilities, Occupant, Peering, PeeringRequest, Protocol, State, Subnet, SubnetRequest};
use crate::topology::NetworkSpec;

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualNetwork {
    address_space: Option<AddressSpace>,
    #[serde(default)]
    subnets: Vec<azure::Resource<Value>>,
    #[serde(default, rename = "virtualNetworkPeerings")]
    peerings: Vec<azure::Resource<Value>>,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddressSpace {
    #[serde(default)]
    address_prefixes: BTreeSet<IpNet>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeSubnet {
    provisioning_state: Option<PollerStatus>,
    address_prefix: Option<IpNet>,
    #[serde(default)]
    address_prefixes: BTreeSet<IpNet>,
    network_security_group: Option<Reference>,
    #[serde(default)]
    ip_configurations: Vec<Reference>,
    #[serde(default)]
    private_endpoints: Vec<Reference>,
}

impl NativeSubnet {
    fn prefixes(&self) -> BTreeSet<IpNet> { self.address_prefix.into_iter().chain(self.address_prefixes.iter().copied()).collect() }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativePeering {
    remote_virtual_network: Option<Reference>,
    remote_address_space: Option<AddressSpace>,
    remote_virtual_network_address_space: Option<AddressSpace>,
    peering_state: Option<String>,
    provisioning_state: Option<PollerStatus>,
}

impl NativePeering {
    fn is_severed(&self) -> bool { self.peering_state.as_deref() == Some("Disconnected") }

    fn state(&self) -> State {
        let is_outgrown = self.remote_address_space.as_ref().zip(self.remote_virtual_network_address_space.as_ref()).is_some_and(|(peered, current)| peered != current);
        match (unsettled(self.provisioning_state.as_ref()), self.peering_state.as_deref()) {
            (Some(state), _) => state,
            _ if self.is_severed() || is_outgrown => State::Stale,
            (_, Some("Connected")) => State::Active,
            _ => State::Pending,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Subscription {
    fn fault(&self, _: &NetworkSpec, claim: Claim<'_>) -> Option<Refusal> {
        Some(match claim {
            Claim::Network(ranges) if !ranges.iter().any(|range| range.addr().is_ipv4()) => "creating it needs an IPv4 address range".into(),
            Claim::Subnet(range, _) if !(range.addr().is_ipv4() && (2..=29).contains(&range.prefix_len())) => Refusal::Unsupported("a subnet needs an IPv4 range between /2 and /29"),
            Claim::NatGateway(_, nat) if !nat_gateway::is_supported(nat) => Refusal::Unsupported("it takes no size, at most 16 addresses, and a timeout for TCP alone, of 4 to 120 whole minutes"),
            Claim::Ingress(rule) if rule.protocol == Protocol::Icmp && rule.source.addr().is_ipv6() => Refusal::Unsupported("a network security group filters no ICMPv6"),
            _ => return None,
        })
    }

    async fn occupants(&self, _: &str, subnet: &str) -> Result<Vec<Occupant>, ProviderError> {
        let Some(found) = self.fetch(SUBNETS, subnet).await? else { return Ok(Vec::new()) };
        let NativeSubnet { ip_configurations, private_endpoints, .. } = found.decode()?;
        let users = ip_configurations.into_iter().chain(private_endpoints).filter_map(|held| held.id);
        join_all(users.map(async |user| match user.split_once("/ipConfigurations/") {
            Some((interface, _)) => occupant(self, interface).await,
            None => Ok(Occupant::Other(user)),
        }))
        .await
        .into_iter()
        .collect()
    }
}

// --- [NETWORKS]

#[async_trait]
impl Kind<Subscription> for Network {
    type Native = azure::Resource<Value>;

    const ENDPOINT: ResourceType = NETWORKS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> NetworkCapabilities { NetworkCapabilities { firewall: FirewallEffects { denies_unlisted: true, ends_connections: false }, .. } }

    fn id(account: &Subscription, _: &&NetworkSpec, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling_resource_id(account, NETWORKS, owner).map(Some) }

    async fn observe(_: &Subscription, native: azure::Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let prefixes = native.decode::<VirtualNetwork>()?.address_space.map_or_default(|space| space.address_prefixes);
        let region = native.location.clone();
        observed(native, Self { prefixes, region, ..Self::default() })
    }

    async fn create(account: &Subscription, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&spec, owner, json!({ "properties": { "addressSpace": { "addressPrefixes": spec.prefixes } } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, spec: &&NetworkSpec, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let change = |native: &mut azure::Resource<Value>| {
            let ranges =
                native.properties.as_mut().and_then(|settings| settings.pointer_mut("/addressSpace/addressPrefixes")).ok_or_else(|| ProviderError::incomplete(PROVIDER, &found.identity.id))?;
            let held = PROVIDER.decode::<BTreeSet<IpNet>>(&*ranges)?;
            let kept = held.iter().filter(|range| !spec.prefixes.iter().any(|wanted| wanted.contains(*range)));
            *ranges = json!(kept.chain(&spec.prefixes).collect::<BTreeSet<_>>());
            Ok(())
        };
        account.edit(NETWORKS, &found.identity.id, attempt, change).await
    }

    async fn check_removal(account: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let held = account.fetch(NETWORKS, &found.identity.id).await?.map(|native| native.decode::<VirtualNetwork>()).transpose()?;
        let is_empty = held.is_none_or(|held| held.subnets.is_empty() && held.peerings.is_empty());
        is_empty.ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::State("its subnets and peerings would go with it")))
    }
}

#[async_trait]
impl Kind<Subscription> for Subnet {
    type Native = azure::Resource<Value>;

    const ENDPOINT: ResourceType = SUBNETS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<azure::Resource<Value>, ProviderError>> { children(account, |network| network.subnets) }

    fn id(_: &Subscription, wanted: &SubnetRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(child_resource_id(wanted.network, SUBNETS, owner))) }

    async fn observe(_: &Subscription, native: azure::Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let subnet = Self { network: parent_resource_id(native.path()?), prefixes: native.decode::<NativeSubnet>()?.prefixes(), ipv6: None, location: None, default: false };
        observed(native, subnet)
    }

    async fn create(account: &Subscription, wanted: SubnetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&wanted, owner, json!({ "properties": { "addressPrefix": wanted.prefix } })).await
    }
}

#[async_trait]
impl Kind<Subscription> for Peering {
    type Native = azure::Resource<Value>;

    const ENDPOINT: ResourceType = PEERINGS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<azure::Resource<Value>, ProviderError>> { children(account, |network| network.peerings) }

    fn id(_: &Subscription, wanted: &PeeringRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(child_resource_id(wanted.network, PEERINGS, owner))) }

    async fn observe(_: &Subscription, native: azure::Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let held = native.decode::<NativePeering>()?;
        let remote = attached(held.remote_virtual_network.as_ref()).ok_or_else(|| native.incomplete())?;
        let peering = Self { network: parent_resource_id(native.path()?), remote, state: held.state() };
        Ok(Observation { ready: peering.state == State::Active, ..observed(native, peering)? })
    }

    async fn create(account: &Subscription, wanted: PeeringRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "properties": { "remoteVirtualNetwork": { "id": wanted.remote }, "allowVirtualNetworkAccess": true } });
        let refused = match account.put::<Self>(&wanted, owner, body).await {
            Err(error) if matches!(&error, ProviderError::Answered { body: answer, .. } if answer.contains("RemotePeeringIsDisconnected")) => error,
            sent => return sent,
        };
        let severed = Supplier::<Self>::find(account, Lookup::Id(&child_resource_id(wanted.remote, PEERINGS, owner))).await?.filter(|found| found.observed.state == State::Stale).ok_or(refused)?;
        Self::delete(account, &severed, owner).await.map(|operation| Submission { id: None, operation })
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, _: &PeeringRequest<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let Some(native) = account.fetch(PEERINGS, id).await? else { return Ok(None) };
        let held = native.decode::<NativePeering>()?;
        match held.state() {
            State::Stale if held.is_severed() => Self::delete(account, found, attempt).await,
            State::Stale => {
                let mut url = account.url(PEERINGS, id)?;
                url.query_pairs_mut().append_pair("syncRemoteAddressSpace", "true");
                account.client.change(Method::PUT, &url, native.etag.as_deref().map(Revision::Match), attempt, Some(&omit_nulls(json!(native)))).await
            }
            State::Pending | State::Active | State::Deleting => Ok(None),
        }
    }
}

fn children(account: &Subscription, held: fn(VirtualNetwork) -> Vec<azure::Resource<Value>>) -> BoxStream<'_, Result<azure::Resource<Value>, ProviderError>> {
    account.resources::<VirtualNetwork>(NETWORKS).map_ok(move |network| stream::iter(network.properties.map_or_default(held).into_iter().map(Ok))).try_flatten().boxed()
}

// --- [IDENTITIES]

fn sibling_resource_id(account: &Subscription, kind: ResourceType, owner: Uuid) -> Result<String, ProviderError> { Ok(account.url(kind, &named(owner))?.path().to_ascii_lowercase()) }

fn child_resource_id(network: &str, kind: ResourceType, owner: Uuid) -> String { format!("{network}{}/{}", kind.name.trim_start_matches(NETWORKS.name).to_ascii_lowercase(), named(owner)) }

fn parent_resource_id(id: &str) -> String { id.rsplitn(3, '/').nth(2).unwrap_or_default().to_ascii_lowercase() }

fn attached(reference: Option<&Reference>) -> Option<String> { reference?.id.as_deref().map(str::to_ascii_lowercase) }

fn owner_of(id: &str) -> Option<Owner> { Owner::named(NAME, id.rsplit('/').next()?) }

// --- [REQUESTS]

fn rewrite(native: &mut azure::Resource<Value>, field: &str, rows: impl FnOnce(Vec<azure::Resource<Value>>) -> Result<Vec<Value>, ProviderError>) -> Result<(), ProviderError> {
    let held = &mut native.properties.get_or_insert_default()[field];
    *held = rows(PROVIDER.decode::<Option<Vec<_>>>(held.take())?.unwrap_or_default())?.into();
    Ok(())
}

async fn update_subnet_attachment(account: &Subscription, kind: ResourceType, subnet: &str, (earlier, next): (Option<&str>, Option<&str>), attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let field = kind.name.trim_end_matches('s');
    let change = |native: &mut azure::Resource<Value>| {
        let held = &mut native.properties.get_or_insert_default()[field];
        let is_free = held["id"].as_str().is_none_or(|id| [earlier, next].into_iter().flatten().any(|known| id.eq_ignore_ascii_case(known)));
        *held = json!(next.map(|next| json!({ "id": next })));
        is_free.ok_or_else(|| PROVIDER.refuse(format_args!("the {field} of {subnet}"), Refusal::Foreign))
    };
    account.edit(SUBNETS, subnet, attempt, change).await
}

// --- [OBSERVATIONS]

fn unsettled(state: Option<&PollerStatus>) -> Option<State> {
    match state? {
        PollerStatus::UnknownValue(state) if state.eq_ignore_ascii_case("Deleting") => Some(State::Deleting),
        state => is_pending(state).then_some(State::Pending),
    }
}

async fn occupant(account: &Subscription, interface: &str) -> Result<Occupant, ProviderError> {
    let stated = |native: Option<azure::Resource<Value>>, pointer: &str| Some(native?.properties?.pointer(pointer)?.as_str()?.to_owned());
    let Some(id) = stated(account.fetch(NETWORK_INTERFACES, interface).await?, "/virtualMachine/id") else { return Ok(Occupant::Other(interface.to_owned())) };
    let immutable = stated(account.fetch(VIRTUAL_MACHINES, &id).await?, "/vmId");
    Ok(immutable.map_or_else(|| Occupant::Other(id.clone()), |immutable| Occupant::Machine(Identity { id: id.clone(), immutable })))
}

fn observed<T: Kind<Subscription, Native = azure::Resource<Value>>>(native: azure::Resource<Value>, observed: T) -> Result<Observation<T>, ProviderError> {
    let id = native.path()?.to_ascii_lowercase();
    let guid = native.properties.as_ref().and_then(|properties| properties.get("resourceGuid")?.as_str()).unwrap_or(&id).to_owned();
    let found = azure::Resource { id: Some(id), ..native }.observe(Some(guid), observed)?;
    Ok(Observation { owner: found.owner.or_else(|| owner_of(&found.identity.id).filter(|_| T::GUARANTEES.ownership == Ownership::ReadOnly)), ..found })
}

fn owned<P>(native: &azure::Resource<P>, owner: Uuid) -> Result<(), ProviderError> {
    (native.owner() == Some(Owner::Request(owner))).ok_or_else(|| PROVIDER.refuse(native.id.as_deref().unwrap_or("the Azure resource"), Refusal::Foreign))
}
