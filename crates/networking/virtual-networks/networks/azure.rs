use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::Method;
use azure_core::http::poller::PollerStatus;
use backon::{ExponentialBuilder, Retryable};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, Reference, Resource as Native, ResourceId, ResourceType, Revision, Subscription, is_pending};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Identity, Kind, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Submission, Supplier};

use super::{Networks, named, named_owner};
use crate::resources::{Connection, Network, Peering, Protocol, Segment, State, Subnet};
use crate::topology::{NetworkSpec, Source};

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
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
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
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
        match (&self.provisioning_state, self.peering_state.as_deref()) {
            (Some(PollerStatus::UnknownValue(state)), _) if state.eq_ignore_ascii_case("Deleting") => State::Deleting,
            (Some(state), _) if is_pending(state) => State::Pending,
            _ if self.is_severed() || is_outgrown => State::Stale,
            (_, Some("Connected")) => State::Active,
            _ => State::Pending,
        }
    }
}

#[derive(Deserialize)]
struct Attachments {
    #[serde(default)]
    subnets: Vec<Reference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Subscription {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        let is_ranged = spec.source != Source::Create || spec.prefixes.iter().any(|range| range.addr().is_ipv4());
        let mut created = spec.subnets.iter().filter(|(_, subnet)| subnet.source == Source::Create).map(|(range, _)| range);
        let misfit = created.find(|range| !matches!(range, IpNet::V4(range) if (2..=29).contains(&range.prefix_len())));
        let looped = spec.subnets.iter().find(|(_, subnet)| {
            let mut outward = subnet.routes.iter().filter(|(destination, _)| destination.prefix_len() == 0).filter_map(|(_, via)| via.as_ref());
            outward.any(|machine| subnet.machines.contains(machine))
        });
        let unfiltered = spec.ingress.iter().flatten().find(|rule| rule.protocol == Protocol::Icmp && rule.source.addr().is_ipv6());
        let faults = [
            (!is_ranged).then(|| PROVIDER.refuse("a virtual network", "creating it needs an IPv4 address range")),
            misfit.map(|range| PROVIDER.refuse(range, Refusal::Unsupported("a subnet needs an IPv4 range between /2 and /29"))),
            looped.map(|(range, _)| PROVIDER.refuse(range, "its default route leads to a machine inside it, whose own traffic would come back to it")),
            unfiltered.map(|rule| PROVIDER.refuse(rule, Refusal::Unsupported("a network security group filters no ICMPv6"))),
        ];
        faults.into_iter().flatten().next().map_or(Ok(()), Err)
    }
}

// --- [NETWORKS]

#[async_trait]
impl Kind<Subscription> for Network {
    type Native = Native<Value>;

    const ENDPOINT: ResourceType = NETWORKS;

    fn id(account: &Subscription, _: &&NetworkSpec, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling(account, NETWORKS, owner).map(Some) }

    async fn observe(_: &Subscription, native: Native<Value>) -> Result<Observation<Self>, ProviderError> {
        let VirtualNetwork { provisioning_state, resource_guid, address_space, .. } = native.decode()?;
        let network = Self { prefixes: address_space.map_or_default(|space| space.address_prefixes), account: None, region: native.location.clone(), default: false };
        observed(native, resource_guid, provisioning_state.as_ref(), network)
    }

    async fn create(account: &Subscription, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&named(owner), owner, json!({ "properties": { "addressSpace": { "addressPrefixes": spec.prefixes } } })).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, spec: &&NetworkSpec, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        let change = |native: &mut Native<Map<String, Value>>| {
            let space = native.properties.as_mut().and_then(|settings| settings.get_mut("addressSpace")).and_then(Value::as_object_mut);
            space.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?.insert("addressPrefixes".to_owned(), json!(spec.prefixes));
            Ok(())
        };
        edit(account, NETWORKS, id, attempt, change).await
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
        let held = native.decode::<NativeSubnet>()?;
        let subnet = Self { network: parent(native.path()?, NETWORKS.name, "subnets")?, prefixes: held.prefixes(), location: None, default: false };
        observed(native, None, held.provisioning_state.as_ref(), subnet)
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
        let state = held.state();
        let peering = Self { network: parent(native.path()?, NETWORKS.name, "virtualNetworkPeerings")?, remote, state };
        Ok(Observation { ready: state == State::Active, ..observed(native, None, held.provisioning_state.as_ref(), peering)? })
    }

    async fn create(account: &Subscription, Connection { network, remote, .. }: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote }, "allowVirtualNetworkAccess": true } });
        let refused = match account.put::<Self>(&child(network, PEERINGS, owner), owner, body).await {
            Err(error) if matches!(&error, ProviderError::Answered { body: answer, .. } if answer.contains("RemotePeeringIsDisconnected")) => error,
            sent => return sent,
        };
        match Supplier::<Self>::find(account, Lookup::Id(&child(remote, PEERINGS, owner))).await {
            Ok(Some(severed)) => Self::delete(account, &severed, owner).await.map(|operation| Submission { id: None, operation }),
            Ok(None) | Err(_) => Err(refused),
        }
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

fn child(network: &str, kind: ResourceType, owner: Uuid) -> String { format!("{network}/{}/{}", kind.name.rsplit('/').next().unwrap_or_default().to_ascii_lowercase(), named(owner)) }

fn parent(id: &str, kind: &str, child: &str) -> Result<String, ProviderError> {
    ResourceId::parse(id).and_then(|id| id.parent(kind, child)).map(str::to_ascii_lowercase).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))
}

fn attached(reference: Option<&Reference>) -> Option<String> { reference?.id.as_deref().map(str::to_ascii_lowercase) }

fn owner_of(id: &str) -> Option<Owner> { ResourceId::parse(id).and_then(|id| named_owner(id.name)) }

// --- [REQUESTS]

async fn edit(
    account: &Subscription,
    kind: ResourceType,
    id: &str,
    attempt: Uuid,
    change: impl Fn(&mut Native<Map<String, Value>>) -> Result<(), ProviderError> + Send + Sync,
) -> Result<Option<Operation>, ProviderError> {
    let url = account.url(kind, id)?;
    let send = async || {
        let mut native = account.client.resource::<Map<String, Value>>(&url).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let etag = native.etag.clone().ok_or_else(|| native.incomplete())?;
        change(&mut native)?;
        account.client.change(Method::Put, &url, Some(Revision::Match(&etag)), attempt, Some(&stated(json!(native)))).await
    };
    send.retry(ExponentialBuilder::default().with_jitter()).when(|error| error.status() == Some(StatusCode::PRECONDITION_FAILED)).await
}

async fn rewrite(
    account: &Subscription,
    kind: ResourceType,
    id: &str,
    field: &str,
    attempt: Uuid,
    rows: impl Fn(Vec<Native<Value>>) -> Result<Vec<Value>, ProviderError> + Send + Sync,
) -> Result<Option<Operation>, ProviderError> {
    let change = |native: &mut Native<Map<String, Value>>| {
        let settings = native.properties.get_or_insert_default();
        let held = PROVIDER.decode::<Option<Vec<_>>>(settings.remove(field).unwrap_or_default())?;
        settings.insert(field.to_owned(), rows(held.unwrap_or_default())?.into());
        Ok(())
    };
    edit(account, kind, id, attempt, change).await
}

async fn refer(account: &Subscription, subnet: &str, field: &str, holder: &str, reference: &Value, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let change = |native: &mut Native<Map<String, Value>>| {
        let settings = native.properties.get_or_insert_default();
        let held = settings.get(field).and_then(|held| held.get("id")).and_then(Value::as_str);
        held.is_none_or(|held| held.eq_ignore_ascii_case(holder)).ok_or_else(|| PROVIDER.refuse(format_args!("the {field} of {subnet}"), Refusal::Foreign))?;
        settings.insert(field.to_owned(), reference.clone());
        Ok(())
    };
    edit(account, SUBNETS, subnet, attempt, change).await
}

async fn detach(account: &Subscription, kind: ResourceType, holder: &str, field: &str, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let url = account.url(kind, holder)?;
    let Some(found) = account.client.resource::<Attachments>(&url).await? else { return Ok(None) };
    match found.properties.and_then(|held| attached(held.subnets.first())) {
        Some(subnet) => refer(account, &subnet, field, holder, &Value::Null, attempt).await,
        None => account.client.change(Method::Delete, &url, found.etag.as_deref().map(Revision::Match), attempt, None::<&Value>).await,
    }
}

// --- [OBSERVATIONS]

fn observed<T>(native: Native<Value>, guid: Option<String>, state: Option<&PollerStatus>, observed: T) -> Result<Observation<T>, ProviderError> {
    let id = native.path()?.to_ascii_lowercase();
    let found = native.observe(Some(guid.map_or_else(|| id.clone(), |guid| guid.to_ascii_lowercase())), state, observed)?;
    Ok(Observation { owner: found.owner.or_else(|| owner_of(&id)), identity: Identity { id, ..found.identity }, ..found })
}
