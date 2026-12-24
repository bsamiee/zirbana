use core::iter;
use std::collections::BTreeSet;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_API, Reference, Resource as Native, ResourceId, ResourceType, Revision, Subscription, failure, is_pending, resource_url};
use zirbana_accounts::rest::Kind;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Submission};

use self::firewall::SecurityGroup;
use self::routes::Table;
use super::{Capability, Desired, NAME, Networks, Request, UNSUPPORTED, erase, found, named_owner, put, rule_name};
use crate::resources::{Network, Peering, Resource, State, Subnet};
use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod firewall;
mod routes;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const NETWORKS: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "virtualNetworks", version: NETWORK_API };
const SECURITY_GROUPS: ResourceType = ResourceType { name: "networkSecurityGroups", ..NETWORKS };
const ROUTE_TABLES: ResourceType = ResourceType { name: "routeTables", ..NETWORKS };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualNetwork {
    provisioning_state: Option<PollerStatus>,
    resource_guid: Option<String>,
    address_space: Option<AddressSpace>,
    #[serde(default)]
    subnets: Vec<Native<NativeSubnet>>,
    #[serde(default, rename = "virtualNetworkPeerings")]
    peerings: Vec<Native<NativePeering>>,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativePeering {
    remote_virtual_network: Option<Reference>,
    peering_state: Option<String>,
    provisioning_state: Option<PollerStatus>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Networks for Subscription {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::HoldsTables | Capability::Serial) }

    fn marks(&self, resource: &Resource) -> bool { matches!(resource, Resource::Network(_) | Resource::Firewall(_) | Resource::RouteTable(_)) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> { (!spec.prefixes.is_empty()).ok_or_else(|| PROVIDER.refuse("a virtual network", "creating it needs an address range")) }

    fn list(&self) -> Discovery<'_, Resource> {
        let networks = self.resources::<VirtualNetwork>(NETWORKS).map_ok(|native| stream::iter(contents(&native))).try_flatten().boxed();
        let groups = self.resources::<SecurityGroup>(SECURITY_GROUPS).map(|native| firewall::group(&native?, None, &[])).boxed();
        let tables = self.resources::<Table>(ROUTE_TABLES).map(|native| routes::table(&native?)).boxed();
        stream::select_all([networks, groups, tables]).boxed()
    }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let id = resource_id(self, request)?;
        match &request.desired {
            Desired::Network(_) => found::<Network>(self, Lookup::Id(&id)).await,
            Desired::Subnet(_) => find::<NativeSubnet>(self, &id).await?.map(|found| subnet(&found)).transpose(),
            Desired::Peering { .. } => find::<NativePeering>(self, &id).await?.map(|found| peering(&found)).transpose(),
            Desired::Firewall { .. } => firewall::read(self, request, &id).await,
            Desired::RouteTable { .. } => find::<Table>(self, &id).await?.map(|found| routes::table(&found)).transpose(),
            Desired::IpForwarding { subnet, machine } => routes::ip_forwarding(self, request.network_id(), subnet, machine).await.map(Some),
            Desired::Ingress { .. } | Desired::NatGateway(_) => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, held: Option<&Observation<Resource>>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = resource_id(self, request)?;
        let revision = held.map_or(Ok(Revision::New), matching)?;
        let operation = match &request.desired {
            Desired::Network(spec) => return put::<Network>(self, (request.owner, attempt), held, spec, spec).await,
            Desired::Subnet(wanted) => submit(self, &id, Some(&json!({ "properties": { "addressPrefix": wanted.prefixes.first() } })), revision, attempt).await?,
            Desired::Peering { remote, .. } => {
                let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote }, "allowVirtualNetworkAccess": true } });
                submit(self, &id, Some(&body), revision, attempt).await?
            }
            Desired::Firewall { subnets } => firewall::put(self, request, &id, subnets, held, attempt).await?,
            Desired::Ingress { firewall, rule } => firewall::open(self, request.owner, firewall, *rule, attempt).await?,
            Desired::RouteTable { subnet, routes, .. } => routes::put(self, request, &id, subnet, routes, held, attempt).await?,
            Desired::IpForwarding { .. } | Desired::NatGateway(_) => return Err(PROVIDER.refuse(&id, UNSUPPORTED)),
        };
        Ok(Submission::new(id, operation))
    }

    async fn mark(&self, found: &Observation<Resource>, owner: Uuid, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        self.client.tag(&url(self, id)?, "Merge", &json!({ (Owner::KEY): owner }), attempt).await.map(|()| Submission::new(id, None))
    }

    async fn delete(&self, found: &Observation<Resource>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        let operation = match &found.observed {
            Resource::Ingress(rule) => match found.owner {
                Some(Owner::Request(owner)) => submit(self, &format!("{id}/securityrules/{}", rule_name(owner, rule)), None, Revision::Match("*"), attempt).await?,
                _ => return Err(PROVIDER.refuse(id, Refusal::Foreign)),
            },
            Resource::Firewall(_) => detach::<SecurityGroup>(self, id, "networkSecurityGroup", |group| &group.subnets, attempt).await?,
            Resource::RouteTable(_) => detach::<Table>(self, id, "routeTable", |table| &table.subnets, attempt).await?,
            Resource::Network(network) => return erase(self, found, network, attempt).await,
            Resource::Subnet(_) | Resource::Peering(_) => submit(self, id, None, matching(found)?, attempt).await?,
            Resource::IpForwarding(_) | Resource::NatGateway(_) => return Err(PROVIDER.refuse(id, UNSUPPORTED)),
        };
        Ok(Submission::new(id, operation))
    }
}

// --- [REQUESTS]

fn resource_id(account: &Subscription, request: &Request<'_>) -> Result<String, ProviderError> {
    let name = request.lookup().name(NAME);
    let child = |kind: &str| Ok(format!("{}/{kind}/{name}", request.network_id()));
    let sibling = |kind: ResourceType| account.url(kind, &name).map(|url| url.path().to_owned());
    let id = match &request.desired {
        _ if name.starts_with('/') => Ok(name.clone().into_owned()),
        Desired::Subnet(_) => child("subnets"),
        Desired::Peering { .. } => child("virtualnetworkpeerings"),
        Desired::Firewall { .. } | Desired::Ingress { .. } => sibling(SECURITY_GROUPS),
        Desired::RouteTable { .. } => sibling(ROUTE_TABLES),
        Desired::Network(_) | Desired::NatGateway(_) | Desired::IpForwarding { .. } => sibling(NETWORKS),
    };
    id.map(|id| id.to_ascii_lowercase())
}

fn url(account: &Subscription, id: &str) -> Result<Url, ProviderError> {
    match id.split('/').collect_vec().as_slice() {
        ["", subscriptions, subscription, rest @ ..] if subscriptions.eq_ignore_ascii_case("subscriptions") && subscription.eq_ignore_ascii_case(&account.id) =>
            resource_url(&account.id, rest, NETWORK_API),
        _ => Err(PROVIDER.refuse(id, "it is in another subscription")),
    }
}

async fn find<P: DeserializeOwned>(account: &Subscription, id: &str) -> Result<Option<Native<P>>, ProviderError> { account.client.resource(&url(account, id)?).await }

async fn submit(account: &Subscription, id: &str, body: Option<&Value>, revision: Revision<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let attempt = Uuid::new_v5(&attempt, id.as_bytes());
    account.client.change(body.map_or(Method::Delete, |_| Method::Put), &url(account, id)?, Some(revision), attempt, body).await
}

fn body(account: &Subscription, owner: Uuid, properties: &Value) -> Result<Value, ProviderError> {
    Ok(json!({ "location": account.region()?, "tags": { (Owner::KEY): owner }, "properties": properties }))
}

async fn edit(account: &Subscription, id: &str, field: &str, value: Value, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let mut body = account.client.get::<Value>(url(account, id)?).await?;
    let etag = body.get("etag").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| missing(id))?;
    let properties = body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(id))?;
    if value.is_null() {
        properties.remove(field)
    } else {
        properties.insert(field.to_owned(), value)
    };
    submit(account, id, Some(&body), Revision::Match(&etag), attempt).await
}

async fn detach<P: DeserializeOwned>(account: &Subscription, id: &str, field: &str, subnets: fn(&P) -> &[Reference], attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
    let Some(found) = find::<P>(account, id).await? else { return Ok(None) };
    match found.properties.as_ref().map(subnets).and_then(<[_]>::first).and_then(|subnet| subnet.id.as_deref()) {
        Some(subnet) => edit(account, subnet, field, Value::Null, attempt).await,
        None => submit(account, id, None, Revision::Match(found.etag.as_deref().ok_or_else(|| missing(id))?), attempt).await,
    }
}

// --- [OBSERVATIONS]

#[async_trait]
impl Kind<Subscription> for Network {
    const ENDPOINT: ResourceType = NETWORKS;

    fn id(account: &Subscription, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(account.url(NETWORKS, &Lookup::Owner(owner).name(NAME))?.path().to_owned())) }

    async fn observe(_: &Subscription, _: String, native: Native<Value>) -> Result<Option<Observation<Self>>, ProviderError> { network(&native, &native.decode()?).map(Some) }

    async fn create(account: &Subscription, spec: &NetworkSpec, owner: Uuid) -> Result<Submission, ProviderError> {
        account.put::<Self>(&Lookup::Owner(owner).name(NAME), owner, body(account, owner, &json!({ "addressSpace": { "addressPrefixes": spec.prefixes } }))?).await
    }

    async fn apply(account: &Subscription, found: &Observation<Self>, spec: &&NetworkSpec, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        edit(account, &found.identity.id, "addressSpace", json!({ "addressPrefixes": spec.prefixes }), attempt).await
    }
}

fn contents(native: &Native<VirtualNetwork>) -> Vec<Result<Observation<Resource>, ProviderError>> {
    let held = native.properties.as_ref();
    let subnets = held.into_iter().flat_map(|network| &network.subnets).map(subnet);
    let peerings = held.into_iter().flat_map(|network| &network.peerings).map(peering);
    let own = parts(native).and_then(|(_, properties)| network(native, properties)).map(|found| found.map(Resource::from));
    iter::once(own).chain(subnets).chain(peerings).collect()
}

fn network<P>(native: &Native<P>, properties: &VirtualNetwork) -> Result<Observation<Network>, ProviderError> {
    let id = identity(native)?;
    let prefixes = properties.address_space.as_ref().map_or_default(|space| space.address_prefixes.clone());
    let network = Network { prefixes, account: None, region: native.location.clone() };
    observed(native, &id, properties.resource_guid.as_deref(), properties.provisioning_state.as_ref(), network)
}

fn subnet(native: &Native<NativeSubnet>) -> Result<Observation<Resource>, ProviderError> {
    let (id, properties) = parts(native)?;
    let prefixes = properties.address_prefix.into_iter().chain(properties.address_prefixes.iter().copied()).collect();
    let subnet = Subnet { network: parent(&id, "subnets")?, prefixes, location: None, default: false };
    observed(native, &id, None, properties.provisioning_state.as_ref(), subnet.into())
}

fn peering(native: &Native<NativePeering>) -> Result<Observation<Resource>, ProviderError> {
    let (id, properties) = parts(native)?;
    let remote = properties.remote_virtual_network.as_ref().and_then(|network| network.id.as_deref()).ok_or_else(|| missing(&id))?.to_ascii_lowercase();
    let state = match (properties.peering_state.as_deref(), &properties.provisioning_state) {
        (_, Some(PollerStatus::UnknownValue(state))) if state.eq_ignore_ascii_case("Deleting") => State::Deleting,
        (Some("Connected"), Some(PollerStatus::Succeeded)) => State::Active,
        (Some("Initiated"), _) => State::Pending,
        (_, Some(state)) if is_pending(state) => State::Pending,
        (state, _) => State::Other(state.unwrap_or_default().to_owned()),
    };
    let ready = state == State::Active;
    let found = observed(native, &id, None, Some(&PollerStatus::Succeeded), Peering { network: parent(&id, "virtualNetworkPeerings")?, remote, state }.into())?;
    Ok(Observation { ready, ..found })
}

fn identity<P>(native: &Native<P>) -> Result<String, ProviderError> { native.id.as_deref().map(str::to_ascii_lowercase).ok_or_else(|| native.incomplete()) }

fn parts<P>(native: &Native<P>) -> Result<(String, &P), ProviderError> { Ok((identity(native)?, native.properties.as_ref().ok_or_else(|| native.incomplete())?)) }

fn observed<P, T>(native: &Native<P>, id: &str, guid: Option<&str>, state: Option<&PollerStatus>, resource: T) -> Result<Observation<T>, ProviderError> {
    let (state, failure) = (state.ok_or_else(|| native.incomplete())?, failure(state));
    let owner = native.owner().or_else(|| named_owner(ResourceId::parse(id)?.name));
    let location = Location { region: native.location.clone(), zone: None };
    let immutable = guid.map_or_else(|| id.to_owned(), str::to_ascii_lowercase);
    Ok(Observation { name: native.name.clone(), location, revision: native.etag.clone(), failure, ..Observation::new(id, immutable, owner, *state == PollerStatus::Succeeded, resource) })
}

fn parent(id: &str, child: &str) -> Result<String, ProviderError> { ResourceId::parse(id).and_then(|id| id.parent(NETWORKS.name, child)).map(str::to_owned).ok_or_else(|| missing(id)) }

fn matching(found: &Observation<Resource>) -> Result<Revision<'_>, ProviderError> { found.revision.as_deref().map(Revision::Match).ok_or_else(|| missing(&found.identity.id)) }

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }
