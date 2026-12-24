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
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, Reference, Resource as Native, ResourceId, ResourceType, Revision, Subscription, is_pending};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Lookup, Observation, Operation, Owner, Provider, ProviderError, Submission, Supplier};

use super::{Networks, named, named_owner};
use crate::resources::{Connection, Network, Peering, Segment, State, Subnet};
use crate::topology::NetworkSpec;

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

#[derive(Deserialize)]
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
    peering_state: Option<String>,
    provisioning_state: Option<PollerStatus>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks for Subscription {
    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> { (!spec.prefixes.is_empty()).ok_or_else(|| PROVIDER.refuse("a virtual network", "creating it needs an address range")) }
}

// --- [NETWORKS]

#[async_trait]
impl Kind<Subscription> for Network {
    const ENDPOINT: ResourceType = NETWORKS;

    fn id(account: &Subscription, owner: Uuid) -> Result<Option<String>, ProviderError> { sibling(account, NETWORKS, owner).map(Some) }

    async fn observe(_: &Subscription, id: String, native: Native<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let VirtualNetwork { provisioning_state, resource_guid, address_space, .. } = native.decode()?;
        let network = Self { prefixes: address_space.map_or_default(|space| space.address_prefixes), account: None, region: native.location.clone() };
        observed(native, &id, resource_guid, provisioning_state.as_ref(), network)
    }

    async fn create(account: &Subscription, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&named(owner), owner, tagged(account, owner, &json!({ "addressSpace": { "addressPrefixes": spec.prefixes } }))?).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, spec: &&NetworkSpec, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        edit(account, NETWORKS, &found.identity.id, "addressSpace", json!({ "addressPrefixes": spec.prefixes }), attempt).await
    }
}

#[async_trait]
impl Kind<Subscription> for Subnet {
    const ENDPOINT: ResourceType = SUBNETS;
    const MARKS: bool = false;

    fn rows(account: &Subscription) -> BoxStream<'_, Result<(String, Native<Value>), ProviderError>> { children(account, |network| network.subnets) }

    async fn recover(account: &Subscription, wanted: &Segment<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        account.find(Lookup::Id(&child(wanted.network, SUBNETS, owner))).await
    }

    async fn observe(_: &Subscription, id: String, native: Native<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let held = native.decode::<NativeSubnet>()?;
        let subnet = Self { network: parent(&id, NETWORKS.name, "subnets")?, prefixes: held.prefixes(), location: None, default: false };
        observed(native, &id, None, held.provisioning_state.as_ref(), subnet)
    }

    async fn create(account: &Subscription, Segment { network, prefix, .. }: Segment<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&child(network, SUBNETS, owner), owner, json!({ "properties": { "addressPrefix": prefix } })).await
    }
}

#[async_trait]
impl Kind<Subscription> for Peering {
    const ENDPOINT: ResourceType = PEERINGS;
    const MARKS: bool = false;

    fn rows(account: &Subscription) -> BoxStream<'_, Result<(String, Native<Value>), ProviderError>> { children(account, |network| network.peerings) }

    async fn recover(account: &Subscription, wanted: &Connection<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> {
        account.find(Lookup::Id(&child(wanted.network, PEERINGS, owner))).await
    }

    async fn observe(_: &Subscription, id: String, native: Native<Value>) -> Result<Option<Observation<Self>>, ProviderError> {
        let held = native.decode::<NativePeering>()?;
        let remote = held.remote_virtual_network.and_then(|network| network.id).ok_or_else(|| native.incomplete())?.to_ascii_lowercase();
        let state = match (held.peering_state.as_deref(), &held.provisioning_state) {
            (_, Some(PollerStatus::UnknownValue(state))) if state.eq_ignore_ascii_case("Deleting") => State::Deleting,
            (Some("Connected"), Some(PollerStatus::Succeeded)) => State::Active,
            (Some("Initiated"), _) => State::Pending,
            (_, Some(state)) if is_pending(state) => State::Pending,
            (state, _) => State::Other(state.unwrap_or_default().to_owned()),
        };
        let ready = state == State::Active;
        let peering = Self { network: parent(&id, NETWORKS.name, "virtualNetworkPeerings")?, remote, state };
        Ok(observed(native, &id, None, Some(&PollerStatus::Succeeded), peering)?.map(|found| Observation { ready, ..found }))
    }

    async fn create(account: &Subscription, Connection { network, remote, .. }: Connection<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote }, "allowVirtualNetworkAccess": true } });
        account.put::<Self>(&child(network, PEERINGS, owner), owner, body).await
    }

    async fn apply(_: &Subscription, _: &Observation<Self>, _: &Connection<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Ok(None) }
}

fn children(account: &Subscription, held: fn(VirtualNetwork) -> Vec<Native<Value>>) -> BoxStream<'_, Result<(String, Native<Value>), ProviderError>> {
    let listed = account.resources::<VirtualNetwork>(NETWORKS).map_ok(move |network| {
        let parts = network.properties.map_or_default(held);
        stream::iter(parts.into_iter().map(|native| Ok((native.id.clone().unwrap_or_default(), native))))
    });
    listed.try_flatten().boxed()
}

// --- [IDENTITIES]

fn sibling(account: &Subscription, kind: ResourceType, owner: Uuid) -> Result<String, ProviderError> { Ok(account.url(kind, &named(owner))?.path().to_ascii_lowercase()) }

fn child(network: &str, kind: ResourceType, owner: Uuid) -> String { format!("{network}/{}/{}", kind.name.rsplit('/').next().unwrap_or_default().to_ascii_lowercase(), named(owner)) }

fn parent(id: &str, kind: &str, child: &str) -> Result<String, ProviderError> {
    ResourceId::parse(id).and_then(|id| id.parent(kind, child)).map(str::to_ascii_lowercase).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))
}

fn attached(reference: Option<&Reference>) -> Option<String> { reference?.id.as_deref().map(str::to_ascii_lowercase) }

// --- [REQUESTS]

fn tagged(account: &Subscription, owner: Uuid, properties: &Value) -> Result<Value, ProviderError> {
    Ok(json!({ "location": account.region()?, "tags": { (Owner::KEY): owner }, "properties": properties }))
}

async fn edit(account: &Subscription, kind: ResourceType, id: &str, field: &str, value: Value, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let url = account.url(kind, id)?;
    let send = async || {
        let mut native = account.client.get::<Value>(url.clone()).await?;
        let etag = native.get("etag").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let properties = native.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        if value.is_null() {
            properties.remove(field)
        } else {
            properties.insert(field.to_owned(), value.clone())
        };
        account.client.change(Method::Put, &url, Some(Revision::Match(&etag)), attempt, Some(&native)).await
    };
    send.retry(ExponentialBuilder::default().with_jitter()).when(|error| error.status() == Some(StatusCode::PRECONDITION_FAILED)).await
}

async fn detach<P: serde::de::DeserializeOwned>(
    account: &Subscription,
    kind: ResourceType,
    id: &str,
    field: &str,
    subnets: fn(P) -> Vec<Reference>,
    attempt: Uuid,
) -> Result<Option<Operation>, ProviderError> {
    let url = account.url(kind, id)?;
    let Some(found) = account.client.resource::<P>(&url).await? else { return Ok(None) };
    match found.properties.map(subnets).and_then(|subnets| attached(subnets.first())) {
        Some(subnet) => edit(account, SUBNETS, &subnet, field, Value::Null, attempt).await,
        None => account.client.change(Method::Delete, &url, found.etag.as_deref().map(Revision::Match), attempt, None::<&Value>).await,
    }
}

// --- [OBSERVATIONS]

fn observed<T>(native: Native<Value>, id: &str, guid: Option<String>, state: Option<&PollerStatus>, observed: T) -> Result<Option<Observation<T>>, ProviderError> {
    let id = id.to_ascii_lowercase();
    let mark = ResourceId::parse(&id).and_then(|id| named_owner(id.name));
    let found = native.observe(Some(guid.map_or_else(|| id.clone(), |guid| guid.to_ascii_lowercase())), state, observed)?;
    Ok(found.map(|found| Observation { identity: zirbana_accounts::Identity { id, ..found.identity }, owner: found.owner.or(mark), ..found }))
}
