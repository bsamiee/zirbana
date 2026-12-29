use core::fmt;
use std::{collections::BTreeMap, error::Report, sync::Arc};

use futures::{StreamExt, future::OptionFuture};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::{
    names::Name,
    network::Mesh,
    project::Document,
    reference::{Address, Kind, Segment},
};
use zirbana_accounts::{Holder, Identity, Location, Observation, Provider, Resource, Scope, Supplier, Survey, is_same};
use zirbana_machine::facts::network::Interface;
use zirbana_placement::services::ServicePlacement;

use super::Unread;
use crate::DeploymentError;
use crate::definition::disclosure::Disclose;
use crate::definition::target::Apps;
use crate::grants::Grants;
use crate::host::{Host, Run};
use crate::network::ingress::dns::{PUBLISHED, Published};
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::plan::inventory::holdings::{Held, Holdings, Surveying};
use crate::plan::{Planner, Review};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "InventoryObject")]
pub struct Object {
    pub kind: String,
    pub provider: String,
    pub account: Option<String>,
    pub region: Option<String>,
    pub zone: Option<String>,
    pub parent: Option<Identity>,
    #[serde(flatten)]
    pub identity: Identity,
    pub name: Option<String>,
    pub address: Option<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related: Option<Address>,
    pub holder: Option<String>,
    pub observed: Value,
}

impl Object {
    fn observed<T: Serialize>(scope: &Account<'_>, kind: &(impl fmt::Display + ?Sized), found: &Observation<T>, address: Option<Address>, holder: Option<Holder>) -> Result<Self, serde_json::Error> {
        let Observation { identity, name, location, .. } = found;
        let Location { region, zone } = if location == &Location::default() { scope.location.clone() } else { location.clone() };
        Ok(Self {
            kind: kind.to_string(),
            provider: scope.provider.to_string(),
            account: scope.id.clone(),
            region,
            zone,
            parent: scope.parent.cloned(),
            identity: identity.clone(),
            name: name.clone(),
            address,
            related: None,
            holder: holder.map(|holder| holder.to_string()),
            observed: serde_json::to_value(found)?.disclosed(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "AccountInventory")]
pub struct Inventory {
    pub backend: Name,
    pub environment: Name,
    #[schemars(with = "String")]
    pub observed_at: jiff::Timestamp,
    pub objects: Vec<Object>,
    pub unread: Vec<Unread>,
}

impl fmt::Display for Inventory {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Accounts visible to {}/{} at {}", self.backend, self.environment, self.observed_at)?;
        self.objects.iter().try_for_each(|object| {
            write!(out, "{} {} {}", object.provider, object.kind, object.identity.id)?;
            object.name.iter().filter(|name| **name != object.identity.id).try_for_each(|name| write!(out, " ({name})"))?;
            object.parent.iter().try_for_each(|parent| write!(out, " under {}", parent.id))?;
            object.account.iter().chain(&object.region).chain(&object.zone).try_for_each(|name| write!(out, " in {name}"))?;
            object.related.iter().try_for_each(|related| write!(out, " beside {related}"))?;
            match &object.address {
                Some(address) => writeln!(out, " serves {address}"),
                None => writeln!(out, " is undeclared"),
            }
        })?;
        self.unread.iter().try_for_each(|failure| writeln!(out, "unread: {}", failure.reason))
    }
}

#[derive(Clone)]
struct Account<'scope> {
    provider: Provider,
    id: Option<String>,
    location: Location,
    parent: Option<&'scope Identity>,
    state: &'scope crate::state::Snapshot,
}

impl<'scope> Account<'scope> {
    async fn open(scope: &dyn Scope, state: &'scope crate::state::Snapshot) -> Result<Self, DeploymentError> {
        Ok(Self { provider: scope.provider(), id: scope.account().await?, location: scope.location().clone(), parent: None, state })
    }

    fn matched<T>(&self, found: &Observation<T>, declared: Option<&(Address, String)>) -> Result<Option<Address>, DeploymentError> {
        let Some((address, id)) = declared else { return Ok(None) };
        let same = self.state.held(address)?.is_none_or(|held| {
            let superseded = held.owner.is_none() && [&held.identity.id, &held.identity.immutable].into_iter().all(|former| !is_same(self.provider, id, former));
            superseded || held.scope.as_ref().is_none_or(|scope| scope.contains(self.provider, &self.location)) && held.matches(self.provider, self.id.as_deref(), found)
        });
        Ok(same.then(|| address.clone()))
    }

    async fn objects<T: Resource + Serialize>(&self, supplier: &dyn Supplier<T>, kind: Kind, declared: &[(Address, String)]) -> Vec<Result<Object, DeploymentError>> {
        supplier
            .discover()
            .map(|found| {
                let found = found?;
                let address = self.matched(&found, declared.iter().find(|(_, id)| is_same(self.provider, id, &found.identity.id)))?;
                Ok(Object::observed(self, &kind, &found, address, None)?)
            })
            .collect()
            .await
    }

    fn survey<T: Resource + Serialize>(&self, survey: Survey<T>, kind: Kind, declared: &[(Address, String)]) -> Vec<Result<Object, DeploymentError>> {
        let resources = survey.resources.into_iter().map(|resource| {
            let native = resource.found.observed.native_account().map(|id| Account { id: Some(id.to_owned()), ..self.clone() });
            let scope = native.as_ref().unwrap_or(self);
            let address = declared.iter().find(|(address, id)| address.kind() == kind && (resource.requested.as_ref() == Some(id) || is_same(self.provider, id, &resource.found.identity.id)));
            let matched = scope.matched(&resource.found, address)?;
            Ok(Object::observed(scope, &kind, &resource.found, matched, Some(resource.holder))?)
        });
        resources.chain(survey.failures.into_iter().map(|failure| Err(failure.into()))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn inventory(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Inventory, DeploymentError> {
    run.observing(async || Box::pin(survey(run, document, environment, host)).await).await
}

async fn survey(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Inventory, DeploymentError> {
    fn key(object: &Object) -> impl Ord + '_ { (&object.provider, &object.account, &object.region, &object.zone, &object.parent, &object.kind, &object.identity) }

    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
    let state = operator.state().await?;
    let intent = crate::definition::target::placement(document, named, &state.native())?;
    let planner = Planner { operator, named, apps: Apps::new(), restored: None, bound: run.parallel, review: Review::Direct, grants: Grants::default() };
    let accounts = &planner.operator.accounts;
    let topology = crate::network::Topology { ingress: named.public_ingress(&intent.routes), ..planner.operator.topology(named) };
    let instances = &intent.resources.instances;
    let databases = instances.iter().filter_map(|instance| Some((instance.address(), crate::services::hosted::managed(instance)?))).collect();
    let holdings = Surveying { planner: &planner, topology, state: &state, databases, all: true };
    let zones = crate::network::ingress::dns::declared(named).unique_by(|(address, ..)| address.clone());
    let bucket_accounts = instances.iter().filter_map(|instance| {
        let offering = instance.placed.provider()?;
        let declared = instance.shares.iter().filter(|share| share.owner.kind() == Kind::Bucket).map(|share| (share.owner.clone(), share.object().to_owned())).collect::<Vec<_>>();
        (!declared.is_empty()).then_some((offering, declared))
    });
    let bucket_accounts = zirbana::errors::grouped::<_, _, Vec<_>>(bucket_accounts);
    let buckets = each(bucket_accounts, run.parallel, async |(offering, declared)| {
        let supplier = accounts.service_storage(offering).await?;
        let objects = async |storage: Arc<dyn Supplier<zirbana_object_storage::buckets::Bucket>>| {
            let account = Account::open(&*storage, &state).await?;
            Ok::<_, DeploymentError>(account.objects(&*storage, Kind::Bucket, &declared).await)
        };
        Ok::<_, DeploymentError>(OptionFuture::from(supplier.map(objects)).await.transpose()?.unwrap_or_default())
    });
    let tunnels = each(crate::network::ingress::edge::tunnels(named), run.parallel, async |(address, (zone, tunnel))| {
        let client = accounts.edge(zone, tunnel).await?;
        let account = Account::open(&client, &state).await?;
        let declared = state.acquired(&address, &tunnel.origin, Some(account.provider))?.map(|held| held.identity.id).or_else(|| tunnel.origin.id().map(str::to_owned)).map(|id| (address, id));
        Ok::<_, DeploymentError>(account.objects(&client, Kind::Tunnel, declared.as_slice()).await)
    });
    let records = each(zones, run.parallel, async |(address, zone, origin)| {
        let zone = accounts.zone_client(zone).await?;
        let scope = Account { provider: zone.managed()?.provider(), id: zone.account().await?, location: zone.zone().location.clone(), parent: Some(&zone.zone().identity), state: &state };
        let recorded = super::resources::zone_record(&state, &address, origin, Some(scope.provider));
        let zone_matches = recorded.as_ref().is_ok_and(|recorded| recorded.as_ref().is_none_or(|held| held.matches(scope.provider, scope.id.as_deref(), zone.zone())));
        let routes = intent.routes.iter().filter(|route| route.route.visibility == zirbana::route::Visibility::Public && Address::from(route.address.zone.id()) == address);
        let (publications, unread): (BTreeMap<_, _>, Vec<_>) = routes
            .map(|route| {
                let route_address = Address::from(Segment::Route(route.address.fqdn.clone()));
                let published = state.output::<Published>(&route_address, PUBLISHED).map_err(|error| error.at(route_address.clone()))?;
                Ok::<_, DeploymentError>((route.address.fqdn.to_string(), (route_address, published)))
            })
            .partition_result();
        let parent = Object::observed(&Account { parent: None, ..scope.clone() }, &Kind::Zone, zone.zone(), zone_matches.then(|| address.clone()), None);
        let (rows, failure) = match zone.records(None).await {
            Ok(rows) => (rows, None),
            Err(error) => (Vec::new(), Some(DeploymentError::from(error).at(address))),
        };
        let objects = rows.into_iter().flat_map(|found| {
            let key = &found.observed.key;
            let name = key.name.to_utf8();
            let route = publications.get(name.trim_end_matches('.'));
            let claimed = zone_matches && route.and_then(|(_, publication)| publication.as_ref()).is_some_and(|held| held.claims(&zone, scope.id.as_deref(), &found));
            let route_address = route.map(|(publication, _)| publication.clone());
            let (owner, related) = if claimed { (route_address, None) } else { (None, route_address) };
            let record_error = found.failure.as_ref().map(|reason| DeploymentError::Reported(format!("{key} under {}: {reason}", zone.zone().identity.id)));
            let observed = found.map(|record| json!({ "key": record.key, "set": record.value, "native": record.native, "supported": record.value.is_some() }));
            let object = Object::observed(&scope, "dns-record", &observed, owner, None).map(|object| Object { related, ..object }).map_err(DeploymentError::from);
            core::iter::once(object).chain(record_error.map(Err))
        });
        let failures = recorded.err().into_iter().chain(unread).chain(failure);
        Ok::<_, DeploymentError>(core::iter::once(parent.map_err(DeploymentError::from)).chain(objects).chain(failures.map(Err)).collect())
    });
    let peers = OptionFuture::from(document.network.as_ref().map(async |mesh| {
        let (provider, id) = match mesh {
            Mesh::Tailscale(held) => (Provider::Tailscale, held.tailnet.to_string()),
            Mesh::Netbird(held) => (Provider::Netbird, held.endpoint.as_ref().origin().ascii_serialization()),
        };
        let account = Account { provider, id: Some(id), location: Location::default(), parent: None, state: &state };
        let peers = accounts.mesh_peers(mesh).await?;
        let connections = planner.operator.connections(named);
        let candidates = named.machines.iter().filter(|machine| peers.iter().any(|peer| peer.ready && peer.name.as_deref() == Some(machine.id.name().as_ref())));
        let interfaces = each(candidates, run.parallel, async |machine| {
            let read = async {
                let connection = connections.open(machine, (&state).into()).await?;
                let remote = zirbana_machine::Machine::from(connection);
                let interfaces = Interface::observe(&remote).await?;
                Ok::<_, DeploymentError>((machine.id.name(), interfaces.iter().flat_map(Interface::routable_addresses).collect::<std::collections::BTreeSet<_>>()))
            };
            read.await.map_err(|error| error.at(&machine.id))
        })
        .await;
        let (interfaces, unread): (BTreeMap<_, _>, Vec<_>) = interfaces.into_iter().partition_result();
        let objects = peers.iter().map(|peer| {
            let candidate = named.machines.iter().find(|machine| Some(machine.id.name().as_ref()) == peer.name.as_deref());
            let matches = candidate.and_then(|machine| {
                let addresses = interfaces.get(machine.id.name())?;
                peers.iter().filter(|other| other.ready && other.name == peer.name && !other.observed.addresses.is_disjoint(addresses)).exactly_one().ok()
            });
            let address = candidate.map(|machine| Address::from(&machine.id));
            let (address, related) = if matches == Some(peer) { (address, None) } else { (None, address) };
            Ok(Object { related, ..Object::observed(&account, "mesh-peer", peer, address, None)? })
        });
        Ok::<_, DeploymentError>(objects.chain(unread.into_iter().map(Err)).collect())
    }));
    let ((holdings, errors), buckets, tunnels, records, peers) = tokio::join!(holdings.read(|_| true), buckets, tunnels, records, peers);
    let extra = buckets.into_iter().chain(tunnels).chain(records).chain(peers).flatten_ok().map(Result::flatten);
    let (mut objects, unread): (Vec<_>, Vec<_>) = holdings.into_iter().flat_map(|held| objects(held, &state)).chain(extra).chain(errors.into_iter().map(Err)).partition_result();
    objects.sort_by(|left, right| (key(left), left.address.is_none()).cmp(&(key(right), right.address.is_none())));
    objects.dedup_by(|right, left| {
        let repeated = key(left) == key(right);
        if repeated && left.holder.is_none() {
            left.holder = right.holder.take();
        }
        repeated
    });
    let unread = unread.into_iter().map(|error| failure(&error)).sorted_by(|left, right| (&left.address, &left.reason).cmp(&(&right.address, &right.reason))).dedup().collect();
    Ok(Inventory { backend: document.backend.clone(), environment: environment.clone(), observed_at: jiff::Timestamp::now(), objects, unread })
}

pub(super) fn failure(error: &DeploymentError) -> Unread {
    let address = match error {
        DeploymentError::At { subject: zirbana::errors::Subject::Declared(address), .. } => Some(address.clone()),
        DeploymentError::Resource { address, .. } => Some((**address).clone()),
        _ => None,
    };
    Unread { address, reason: Report::new(error).to_string() }
}

fn objects(Holdings { provider, account, location, held, declarations }: Holdings, state: &crate::state::Snapshot) -> Vec<Result<Object, DeploymentError>> {
    let scope = Account { provider, id: account, location, parent: None, state };
    let declared = &declarations;
    match held {
        Held::Compute(stock) => {
            let mut objects = scope.survey(stock.machines, Kind::Machine, declared);
            objects.extend(stock.disks.into_iter().flat_map(|survey| scope.survey(survey, Kind::Disk, declared)));
            objects.extend(stock.snapshots.into_iter().flat_map(|survey| scope.survey(survey, Kind::Snapshot, declared)));
            objects.extend(stock.images.into_iter().flat_map(|survey| scope.survey(survey, Kind::Image, declared)));
            objects.extend(stock.addresses.into_iter().flat_map(|survey| scope.survey(survey, Kind::Address, declared)));
            objects
        }
        Held::Networks { networks, subnets } => scope.survey(networks, Kind::Network, declared).into_iter().chain(scope.survey(subnets, Kind::Subnet, declared)).collect(),
        Held::Databases(servers) => scope.survey(servers, Kind::Runtime, declared),
        Held::Zones(zones) => scope.survey(zones, Kind::Zone, declared),
    }
}
