use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, NETWORK_INTERFACES, Reference, Resource as Native, ResourceType, Revision, Subscription, VIRTUAL_MACHINES, is_pending};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Identity, Kind, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Submission, Supplier};

use super::{Networks, looped, named, named_owner, untranslatable};
use crate::resources::{Connection, NatGateway, Network, Occupant, Peering, Protocol, Segment, State, Subnet};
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provisioned {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualNetwork {
    address_space: Option<AddressSpace>,
    #[serde(default)]
    subnets: Vec<Native<Value>>,
    #[serde(default, rename = "virtualNetworkPeerings")]
    peerings: Vec<Native<Value>>,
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
    nat_gateway: Option<Reference>,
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
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let is_ranged = spec.source != Source::Create || spec.prefixes.iter().any(|range| range.addr().is_ipv4());
        let misfit = spec.subnets.iter().find(|(range, subnet)| subnet.source == Source::Create && !matches!(range, IpNet::V4(range) if (2..=29).contains(&range.prefix_len())));
        let unfiltered = spec.ingress.iter().flatten().find(|rule| rule.protocol == Protocol::Icmp && rule.source.addr().is_ipv6());
        let limits = "it takes no size and no uplink, at most 16 addresses, and a timeout for TCP alone, of 4 to 120 whole minutes";
        let faults = [
            (!is_ranged).then(|| PROVIDER.refuse("a virtual network", "creating it needs an IPv4 address range")),
            misfit.map(|(range, _)| PROVIDER.refuse(range, Refusal::Unsupported("a subnet needs an IPv4 range between /2 and /29"))),
            looped(PROVIDER, spec),
            unfiltered.map(|rule| PROVIDER.refuse(rule, Refusal::Unsupported("a network security group filters no ICMPv6"))),
            untranslatable(PROVIDER, spec, |range, nat| (!nat_gateway::is_supported(range, nat)).then_some(Refusal::Unsupported(limits))),
        ];
        faults.into_iter().flatten().next().map_or(Ok(()), Err)
    }

    fn nat_gateways(&self) -> Option<&dyn Supplier<NatGateway>> { Some(self) }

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
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = NETWORKS;

    fn id(account: &Subscription, _: &&NetworkSpec, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling(account, NETWORKS, owner).map(Some) }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> {
        let prefixes = native.decode::<VirtualNetwork>()?.address_space.map_or_default(|space| space.address_prefixes);
        let region = native.location.clone();
        observed(native, Self { prefixes, region, ..Self::default() })
    }

    async fn create(account: &Subscription, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&named(owner), owner, json!({ "properties": { "addressSpace": { "addressPrefixes": spec.prefixes } } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, spec: &&NetworkSpec, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let change = |native: &mut Native<Value>| {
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
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = SUBNETS;
    const MARKS: bool = false;

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Native<Value>, ProviderError>> { children(account, |network| network.subnets) }

    fn id(_: &Subscription, wanted: &Segment<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(child(wanted.network, SUBNETS, owner))) }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> {
        let subnet = Self { network: parent(native.path()?), prefixes: native.decode::<NativeSubnet>()?.prefixes(), location: None, default: false };
        observed(native, subnet)
    }

    async fn create(account: &Subscription, Segment { network, prefix, .. }: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&child(network, SUBNETS, owner), owner, json!({ "properties": { "addressPrefix": prefix } })).await
    }
}

#[async_trait]
impl Kind<Subscription> for Peering {
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = PEERINGS;
    const MARKS: bool = false;

    fn rows<'scope>(account: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Native<Value>, ProviderError>> { children(account, |network| network.peerings) }

    fn id(_: &Subscription, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(child(wanted.network, PEERINGS, owner))) }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> {
        let held = native.decode::<NativePeering>()?;
        let remote = attached(held.remote_virtual_network.as_ref()).ok_or_else(|| native.incomplete())?;
        let peering = Self { network: parent(native.path()?), remote, state: held.state() };
        Ok(Observation { ready: peering.state == State::Active, ..observed(native, peering)? })
    }

    async fn create(account: &Subscription, Connection { network, remote, .. }: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote }, "allowVirtualNetworkAccess": true } });
        let refused = match account.put::<Self>(&child(network, PEERINGS, owner), owner, body).await {
            Err(error) if matches!(&error, ProviderError::Answered { body: answer, .. } if answer.contains("RemotePeeringIsDisconnected")) => error,
            sent => return sent,
        };
        let severed = Supplier::<Self>::find(account, Lookup::Id(&child(remote, PEERINGS, owner))).await?.filter(|found| found.observed.state == State::Stale).ok_or(refused)?;
        Self::delete(account, &severed, owner).await.map(|operation| Submission { id: None, operation })
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, _: &Connection<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let Some(native) = account.fetch(PEERINGS, id).await? else { return Ok(None) };
        let held = native.decode::<NativePeering>()?;
        match held.state() {
            State::Stale if held.is_severed() => Self::delete(account, found, attempt).await,
            State::Stale => {
                let mut url = account.url(PEERINGS, id)?;
                url.query_pairs_mut().append_pair("syncRemoteAddressSpace", "true");
                account.client.change(Method::Put, &url, native.etag.as_deref().map(Revision::Match), attempt, Some(&stated(json!(native)))).await
            }
            State::Pending | State::Active | State::Deleting => Ok(None),
        }
    }
}

fn children(account: &Subscription, held: fn(VirtualNetwork) -> Vec<Native<Value>>) -> BoxStream<'_, Result<Native<Value>, ProviderError>> {
    account.resources::<VirtualNetwork>(NETWORKS).map_ok(move |network| stream::iter(network.properties.map_or_default(held).into_iter().map(Ok))).try_flatten().boxed()
}

// --- [IDENTITIES]

fn sibling(account: &Subscription, kind: ResourceType, owner: Uuid) -> Result<String, ProviderError> { Ok(account.url(kind, &named(owner))?.path().to_ascii_lowercase()) }

fn child(network: &str, kind: ResourceType, owner: Uuid) -> String { format!("{network}{}/{}", kind.name.trim_start_matches(NETWORKS.name).to_ascii_lowercase(), named(owner)) }

fn parent(id: &str) -> String { id.rsplitn(3, '/').nth(2).unwrap_or_default().to_ascii_lowercase() }

fn attached(reference: Option<&Reference>) -> Option<String> { reference?.id.as_deref().map(str::to_ascii_lowercase) }

fn owner_of(id: &str) -> Option<Owner> { id.rsplit('/').next().and_then(named_owner) }

// --- [REQUESTS]

fn rewrite(native: &mut Native<Value>, field: &str, rows: impl FnOnce(Vec<Native<Value>>) -> Result<Vec<Value>, ProviderError>) -> Result<(), ProviderError> {
    let held = &mut native.properties.get_or_insert_default()[field];
    *held = rows(PROVIDER.decode::<Option<Vec<_>>>(held.take())?.unwrap_or_default())?.into();
    Ok(())
}

async fn refer(account: &Subscription, kind: ResourceType, subnet: &str, (earlier, next): (Option<&str>, Option<&str>), attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let field = kind.name.trim_end_matches('s');
    let change = |native: &mut Native<Value>| {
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
    let stated = |native: Option<Native<Value>>, pointer: &str| Some(native?.properties?.pointer(pointer)?.as_str()?.to_owned());
    let Some(id) = stated(account.fetch(NETWORK_INTERFACES, interface).await?, "/virtualMachine/id") else { return Ok(Occupant::Other(interface.to_owned())) };
    let immutable = stated(account.fetch(VIRTUAL_MACHINES, &id).await?, "/vmId");
    Ok(immutable.map_or_else(|| Occupant::Other(id.clone()), |immutable| Occupant::Machine(Identity { id: id.clone(), immutable })))
}

fn observed<T>(native: Native<Value>, observed: T) -> Result<Observation<T>, ProviderError> {
    let Provisioned { provisioning_state, resource_guid } = native.decode()?;
    let id = native.path()?.to_ascii_lowercase();
    let guid = resource_guid.or_else(|| Some(id.clone()));
    let found = Native { id: Some(id), ..native }.observe(guid, provisioning_state.as_ref(), observed)?;
    Ok(Observation { owner: found.owner.or_else(|| owner_of(&found.identity.id)), ..found })
}
