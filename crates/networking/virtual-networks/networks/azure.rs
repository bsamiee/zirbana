use core::future::ready;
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
use zirbana_accounts::azure::{NETWORK_API, Reference, Resource as Native, ResourceId, ResourceType, Revision, Subscription, is_pending, resource_url};
use zirbana_accounts::{Discovery, Location, Observation, Operation, Owner, Progress, Provider, ProviderError, Refusal, Scope, Submission};

use self::firewall::SecurityGroup;
use self::routes::Table;
use super::{Capability, Desired, NAME, NetworkProvider, Request, named_owner, rule_name};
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

#[derive(Debug, Clone, derive_more::From)]
pub struct Networks(pub Subscription);

#[async_trait]
impl Scope for Networks {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.0.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.0.account().await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.0.status(operation).await }
}

#[async_trait]
impl NetworkProvider for Networks {
    fn has(&self, capability: Capability) -> bool { matches!(capability, Capability::HoldsTables | Capability::Serial) }

    fn marks(&self, resource: &Resource) -> bool { matches!(resource, Resource::Network(_) | Resource::Firewall(_) | Resource::RouteTable(_)) }

    fn check(&self, spec: &NetworkSpec) -> Result<(), ProviderError> {
        match () {
            () if spec.prefixes.is_empty() => Err(PROVIDER.refuse("a virtual network", "creating it needs an address range")),
            () if spec.subnets.values().any(|subnet| subnet.nat.is_some()) => Err(PROVIDER.refuse("a subnet", Refusal::Unsupported("NAT gateways are deployed through DigitalOcean"))),
            () => Ok(()),
        }
    }

    fn discover(&self) -> Discovery<'_, Resource> {
        let networks = self.0.list::<VirtualNetwork>(NETWORKS).map_ok(|native| stream::iter(contents(&native))).try_flatten().boxed();
        let groups = self.0.list::<SecurityGroup>(SECURITY_GROUPS).map(|native| firewall::group(&native?, None, &[])).boxed();
        let tables = self.0.list::<Table>(ROUTE_TABLES).map(|native| routes::table(&native?)).boxed();
        let is_here = |found: &Observation<Resource>| self.location().contains(PROVIDER, &found.location);
        stream::select_all([networks, groups, tables]).try_filter(move |found| ready(is_here(found))).boxed()
    }

    async fn read(&self, request: &Request<'_>) -> Result<Option<Observation<Resource>>, ProviderError> {
        let id = self.id(request)?;
        match &request.desired {
            Desired::Network(_) => {
                let found = self.find::<VirtualNetwork>(&id).await?.map(|found| network(&found)).transpose()?;
                found.as_ref().is_none_or(|found| self.location().contains(PROVIDER, &found.location)).ok_or_else(|| PROVIDER.refuse(&id, "it is outside the selected region"))?;
                Ok(found)
            }
            Desired::Subnet { .. } => self.find::<NativeSubnet>(&id).await?.map(|found| subnet(&found)).transpose(),
            Desired::Peering { .. } => self.find::<NativePeering>(&id).await?.map(|found| peering(&found)).transpose(),
            Desired::Firewall { .. } => self.firewall(request, &id).await,
            Desired::RouteTable { .. } => self.find::<Table>(&id).await?.map(|found| routes::table(&found)).transpose(),
            Desired::IpForwarding { subnet, machine } => self.ip_forwarding(request.network_id(), subnet, machine).await.map(Some),
            Desired::Ingress { .. } | Desired::NatGateway { .. } => Ok(None),
        }
    }

    async fn put(&self, request: &Request<'_>, found: Option<&Observation<Resource>>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = self.id(request)?;
        let revision = found.map_or(Ok(Revision::New), matching)?;
        let operation = match &request.desired {
            Desired::Network(spec) => {
                let held = found.and_then(|found| found.observed.try_as_network_ref()).map_or_default(|network| network.prefixes.clone());
                held.is_subset(&spec.prefixes).ok_or_else(|| PROVIDER.refuse(&id, Refusal::State("its owner holds a network of other address ranges")))?;
                match found {
                    Some(_) => self.edit(&id, "addressSpace", json!({ "addressPrefixes": spec.prefixes }), attempt).await?,
                    None => {
                        let body = json!({ "location": self.0.region()?, "tags": { (Owner::KEY): request.owner }, "properties": { "addressSpace": { "addressPrefixes": spec.prefixes } } });
                        self.submit(&id, Some(&body), revision, attempt).await?
                    }
                }
            }
            Desired::Subnet { prefix, .. } if found.is_none() => self.submit(&id, Some(&json!({ "properties": { "addressPrefix": prefix } })), revision, attempt).await?,
            Desired::Peering { remote, .. } => {
                let body = json!({ "properties": { "remoteVirtualNetwork": { "id": remote }, "allowVirtualNetworkAccess": true } });
                self.submit(&id, Some(&body), revision, attempt).await?
            }
            Desired::Firewall { subnets } => self.put_firewall(request, &id, subnets, found, attempt).await?,
            Desired::Ingress { firewall, rule } => self.open(request.owner, firewall, *rule, attempt).await?,
            Desired::RouteTable { subnet, routes, .. } => self.put_routes(request, &id, subnet, routes, found, attempt).await?,
            Desired::IpForwarding { machine, .. } => return Err(PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("a machine forwards traffic from its creation alone"))),
            Desired::Subnet { .. } | Desired::NatGateway { .. } => return Err(PROVIDER.refuse(&id, Refusal::Unsupported("its address range cannot change"))),
        };
        Ok(Submission::new(id, operation))
    }

    async fn mark(&self, found: &Observation<Resource>, owner: Uuid, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        self.0.client.tag(&self.url(id)?, "Merge", &json!({ (Owner::KEY): owner }), attempt).await.map(|()| Submission::new(id, None))
    }

    async fn delete(&self, found: &Observation<Resource>, attempt: Uuid) -> Result<Submission, ProviderError> {
        let id = &found.identity.id;
        let operation = match &found.observed {
            Resource::Ingress(rule) => match found.owner {
                Some(Owner::Request(owner)) => self.submit(&format!("{id}/securityrules/{}", rule_name(owner, rule)), None, Revision::Match("*"), attempt).await?,
                _ => return Err(PROVIDER.refuse(id, Refusal::Foreign)),
            },
            Resource::Firewall(_) => self.detach::<SecurityGroup>(id, "networkSecurityGroup", |group| &group.subnets, attempt).await?,
            Resource::RouteTable(_) => self.detach::<Table>(id, "routeTable", |table| &table.subnets, attempt).await?,
            Resource::Network(_) | Resource::Subnet(_) | Resource::Peering(_) => self.submit(id, None, matching(found)?, attempt).await?,
            Resource::IpForwarding(_) | Resource::NatGateway(_) => return Err(PROVIDER.refuse(id, Refusal::Unsupported("it changes with its machine alone"))),
        };
        Ok(Submission::new(id, operation))
    }
}

// --- [REQUESTS]

impl Networks {
    fn id(&self, request: &Request<'_>) -> Result<String, ProviderError> {
        let name = request.lookup().name(NAME);
        let child = |kind: &str| Ok(format!("{}/{kind}/{name}", request.network_id()));
        let sibling = |kind: ResourceType| {
            let group = self.0.group.as_deref().ok_or_else(|| PROVIDER.refuse(&*name, "naming it needs a resource group"))?;
            Ok(format!("/subscriptions/{}/resourcegroups/{group}/providers/{}/{}/{name}", self.0.id, kind.namespace, kind.name))
        };
        let id = match &request.desired {
            _ if name.starts_with('/') => Ok(name.clone().into_owned()),
            Desired::Subnet { .. } => child("subnets"),
            Desired::Peering { .. } => child("virtualnetworkpeerings"),
            Desired::Firewall { .. } | Desired::Ingress { .. } => sibling(SECURITY_GROUPS),
            Desired::RouteTable { .. } => sibling(ROUTE_TABLES),
            Desired::Network(_) | Desired::NatGateway { .. } | Desired::IpForwarding { .. } => sibling(NETWORKS),
        };
        id.map(|id| id.to_ascii_lowercase())
    }

    fn url(&self, id: &str) -> Result<Url, ProviderError> {
        match id.split('/').collect_vec().as_slice() {
            ["", subscriptions, subscription, rest @ ..] if subscriptions.eq_ignore_ascii_case("subscriptions") && subscription.eq_ignore_ascii_case(&self.0.id) =>
                resource_url(&self.0.id, rest, NETWORK_API),
            _ => Err(PROVIDER.refuse(id, "it is in another subscription")),
        }
    }

    async fn find<P: DeserializeOwned>(&self, id: &str) -> Result<Option<Native<P>>, ProviderError> { self.0.client.resource(&self.url(id)?).await }

    async fn submit(&self, id: &str, body: Option<&Value>, revision: Revision<'_>, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let attempt = Uuid::new_v5(&attempt, id.as_bytes());
        self.0.client.change("change the network resource", body.map_or(Method::Delete, |_| Method::Put), &self.url(id)?, Some(revision), attempt, body).await
    }

    async fn edit(&self, id: &str, field: &str, value: Value, attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let mut body = self.0.client.get::<Value>(self.url(id)?).await?;
        let etag = body.get("etag").and_then(Value::as_str).map(str::to_owned).ok_or_else(|| missing(id))?;
        let properties = body.get_mut("properties").and_then(Value::as_object_mut).ok_or_else(|| missing(id))?;
        if value.is_null() {
            properties.remove(field)
        } else {
            properties.insert(field.to_owned(), value)
        };
        self.submit(id, Some(&body), Revision::Match(&etag), attempt).await
    }

    async fn detach<P: DeserializeOwned>(&self, id: &str, field: &str, subnets: fn(&P) -> &[Reference], attempt: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Some(found) = self.find::<P>(id).await? else { return Ok(None) };
        match found.properties.as_ref().map(subnets).and_then(<[_]>::first).and_then(|subnet| subnet.id.as_deref()) {
            Some(subnet) => self.edit(subnet, field, Value::Null, attempt).await,
            None => self.submit(id, None, Revision::Match(found.etag.as_deref().ok_or_else(|| missing(id))?), attempt).await,
        }
    }
}

// --- [WIRE]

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

fn contents(native: &Native<VirtualNetwork>) -> Vec<Result<Observation<Resource>, ProviderError>> {
    let held = native.properties.as_ref();
    let subnets = held.into_iter().flat_map(|network| &network.subnets).map(subnet);
    let peerings = held.into_iter().flat_map(|network| &network.peerings).map(peering);
    iter::once(network(native)).chain(subnets).chain(peerings).collect()
}

fn network(native: &Native<VirtualNetwork>) -> Result<Observation<Resource>, ProviderError> {
    let (id, properties) = parts(native)?;
    let prefixes = properties.address_space.as_ref().map_or_default(|space| space.address_prefixes.clone());
    let network = Network { prefixes, account: None, region: native.location.clone() };
    observed(native, &id, properties.resource_guid.as_deref(), properties.provisioning_state.as_ref(), network.into())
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

fn parts<P>(native: &Native<P>) -> Result<(String, &P), ProviderError> {
    let id = native.id.as_deref().ok_or_else(|| missing("a network resource"))?.to_ascii_lowercase();
    let properties = native.properties.as_ref().ok_or_else(|| missing(&id))?;
    Ok((id, properties))
}

fn observed<P>(native: &Native<P>, id: &str, guid: Option<&str>, state: Option<&PollerStatus>, resource: Resource) -> Result<Observation<Resource>, ProviderError> {
    let state = state.ok_or_else(|| missing(id))?;
    let failure = matches!(state, PollerStatus::Failed | PollerStatus::Canceled).then(|| format!("its provisioning ended as {state:?}"));
    let owner = native.owner().or_else(|| named_owner(ResourceId::parse(id)?.name));
    let location = Location { region: native.location.clone(), zone: None };
    let immutable = guid.map_or_else(|| id.to_owned(), str::to_ascii_lowercase);
    Ok(Observation { name: native.name.clone(), location, revision: native.etag.clone(), failure, ..Observation::new(id, immutable, owner, *state == PollerStatus::Succeeded, resource) })
}

fn parent(id: &str, child: &str) -> Result<String, ProviderError> { ResourceId::parse(id).and_then(|id| id.parent(NETWORKS.name, child)).map(str::to_owned).ok_or_else(|| missing(id)) }

fn matching(found: &Observation<Resource>) -> Result<Revision<'_>, ProviderError> { found.revision.as_deref().map(Revision::Match).ok_or_else(|| missing(&found.identity.id)) }

fn missing(resource: impl core::fmt::Display) -> ProviderError { ProviderError::incomplete(PROVIDER, resource) }
