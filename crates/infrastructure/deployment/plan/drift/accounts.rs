use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::names::Name;
use zirbana::network::Mesh;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::{Holder, Identity, Location, Observation, Provider, Resource, Scope, Supplier, Survey, Surveyed};
use zirbana_dns::zones::Content;
use zirbana_placement::services::ServicePlacement;

use super::Unread;
use crate::definition::disclosure::disclosed;
use crate::definition::target::placement;
use crate::host::each;
use crate::network::ingress::dns;
use crate::operator::Operator;
use crate::plan::inventory::Unresolved;
use crate::plan::inventory::holdings::{Holdings, Surveying, Visitor};
use crate::state::Snapshot;
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, FailureClass};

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
    fn observed<T: Serialize>(scope: &Account<'_>, kind: &(impl fmt::Display + ?Sized), found: &Observation<T>, address: Option<Address>, holder: Option<&Holder>) -> Result<Self, serde_json::Error> {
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
            holder: holder.map(ToString::to_string),
            observed: disclosed(serde_json::to_value(found)?),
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
    pub unread: BTreeSet<Unread>,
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
    state: &'scope Snapshot,
}

impl<'scope> Account<'scope> {
    async fn open(scope: &dyn Scope, state: &'scope Snapshot) -> Result<Self, DeploymentError> {
        Ok(Self { provider: scope.provider(), id: scope.account().await?, location: scope.location().clone(), parent: None, state })
    }

    fn matched<T>(&self, found: &Observation<T>, declared: Option<&(Address, String)>) -> Option<Address> {
        let (address, id) = declared?;
        let same = self.state.object(address).is_none_or(|held| {
            let superseded = held.owner.is_none() && !held.identity.has_id(id);
            superseded || held.scope.as_ref().is_none_or(|scope| scope.contains(self.provider, &self.location)) && held.matches(self.provider, self.id.as_deref(), found)
        });
        same.then(|| address.clone())
    }

    async fn objects<T: Resource>(&self, supplier: &dyn Supplier<T>, kind: Kind, declared: &[(Address, String)]) -> Vec<Result<Object, DeploymentError>> {
        supplier
            .discover()
            .map(|found| {
                let found = found?;
                let address = self.matched(&found, declared.iter().find(|(_, id)| found.identity.id.eq_ignore_ascii_case(id)));
                Ok(Object::observed(self, &kind, &found, address, None)?)
            })
            .collect()
            .await
    }
}

struct Observer<'account> {
    account: Account<'account>,
    declared: Vec<(Address, String)>,
    objects: Vec<Result<Object, Unread>>,
}

impl<'account> Observer<'account> {
    fn observed(Holdings { provider, account, location, held, declarations }: Holdings, state: &'account Snapshot) -> Vec<Result<Object, Unread>> {
        let mut read = Self { account: Account { provider, id: account, location, parent: None, state }, declared: declarations, objects: Vec::new() };
        held.each(&mut read);
        read.objects
    }
}

impl Visitor for Observer<'_> {
    fn visit<T: Resource>(&mut self, kind: Kind, survey: &Survey<T>) {
        let (account, declared) = (&self.account, &self.declared);
        let resources = survey.resources.iter().map(|Surveyed { found, holder, requested, .. }| {
            let native = found.observed.native_account().map(|id| Account { id: Some(id.to_owned()), ..account.clone() });
            let scope = native.as_ref().unwrap_or(account);
            let address = declared.iter().find(|(address, id)| address.kind() == kind && (requested.as_ref() == Some(id) || found.identity.id.eq_ignore_ascii_case(id)));
            Object::observed(scope, &kind, found, scope.matched(found, address), Some(holder)).map_err(|error| Unread { address: None, reason: Report::new(error).to_string() })
        });
        let unread = survey.failures.iter().map(|failure| Err(Unread { address: None, reason: Report::new(failure).to_string() }));
        self.objects.extend(resources.chain(unread));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn account_objects(&self, undeclared: bool) -> Result<(Inventory, Option<DeploymentError>), DeploymentError> {
        let mut inventory = self.run.observing(async || Box::pin(self.survey_accounts()).await).await?;
        inventory.objects.retain(|object| !undeclared || object.address.is_none());
        let unresolved = (!inventory.unread.is_empty()).then_some(DeploymentError::Unresolved("account inventory"));
        Ok((inventory, unresolved))
    }

    async fn survey_accounts(&self) -> Result<Inventory, DeploymentError> {
        fn key(object: &Object) -> impl Ord + '_ { (&object.provider, &object.account, &object.region, &object.zone, &object.parent, &object.kind, &object.identity) }

        let (state, environment) = (self.state().await?, self.environment);
        let intent = placement(self.document, environment, &state.native())?;
        let accounts = &self.accounts;
        let instances = &intent.resources.instances;
        let databases = instances.iter().filter_map(|instance| Some((instance.address(), crate::services::hosted::managed(instance)?))).collect();
        let holdings = Surveying { operator: self, state: &state, databases, all: true };
        let zones = dns::declared(environment).unique_by(|(address, ..)| address.clone());
        let bucket_accounts = instances.iter().filter_map(|instance| {
            let offering = instance.hosting.provider()?;
            let declared = instance.shares.iter().filter(|share| share.owner.kind() == Kind::Bucket).map(|share| (share.owner.clone(), share.object().to_owned())).collect::<Vec<_>>();
            (!declared.is_empty()).then_some((offering, declared))
        });
        let bucket_accounts = zirbana::errors::grouped::<_, _, Vec<_>>(bucket_accounts);
        let buckets = each(bucket_accounts, self.run.parallel, async |(offering, declared)| {
            let supplier = accounts.service_storage(offering).await?;
            let objects = async |storage: Arc<dyn Supplier<zirbana_object_storage::buckets::Bucket>>| {
                let account = Account::open(&*storage, &state).await?;
                Ok::<_, DeploymentError>(account.objects(&*storage, Kind::Bucket, &declared).await)
            };
            Ok::<_, DeploymentError>(OptionFuture::from(supplier.map(objects)).await.transpose()?.unwrap_or_default())
        });
        let tunnels = each(crate::network::ingress::edge::tunnels(environment), self.run.parallel, async |(address, (zone, tunnel))| {
            let client = accounts.edge(zone, tunnel).await?;
            let account = Account::open(&client, &state).await?;
            let declared = state.acquired(&address, &tunnel.origin, Some(account.provider))?.map(|held| held.identity.id).or_else(|| tunnel.origin.id().map(str::to_owned)).map(|id| (address, id));
            Ok::<_, DeploymentError>(account.objects::<zirbana_edge::Tunnel>(&client, Kind::Tunnel, declared.as_slice()).await)
        });
        let records = each(zones, self.run.parallel, async |(address, zone, origin)| {
            let zone = accounts.zone_client(zone).await?;
            let scope =
                Account { provider: zone.managed()?.provider(), id: zone.zone().observed.account.clone(), location: zone.zone().location.clone(), parent: Some(&zone.zone().identity), state: &state };
            let recorded = state.recorded_zone(&address, origin, Some(scope.provider));
            let zone_matches = recorded.as_ref().is_ok_and(|recorded| recorded.as_ref().is_none_or(|held| held.matches(scope.provider, scope.id.as_deref(), zone.zone())));
            let routes = intent.routes.iter().filter(|route| Address::from(route.zone.id()) == address);
            let left = state.names().filter(|(_, known)| Address::from(known.declared.id()) == address);
            let names = routes.map(|route| (&route.hostname, state.name(&route.hostname))).chain(left.map(|(host, known)| (host, Some(known))));
            let names = names.map(|(host, known)| (host.to_string(), (Address::from(Segment::Route(host.clone())), known))).collect::<BTreeMap<_, _>>();
            let parent = Object::observed(&Account { parent: None, ..scope.clone() }, &Kind::Zone, zone.zone(), zone_matches.then(|| address.clone()), None);
            let (rows, failure) = match zone.records(None).await {
                Ok(rows) => (rows, None),
                Err(error) => (Vec::new(), Some(DeploymentError::from(error).at(address))),
            };
            let objects = rows.into_iter().flat_map(|found| {
                let key = &found.observed.key;
                let name = key.name.to_ascii();
                let route = names.get(name.trim_end_matches('.'));
                let claimed = zone_matches && route.and_then(|(_, known)| *known).is_some_and(|known| known.claims(&zone, &found));
                let route_address = route.map(|(address, _)| address.clone());
                let (owner, related) = if claimed { (route_address, None) } else { (None, route_address) };
                let record_error = match &found.observed.content {
                    Content::Unreadable { reason } => Some(DeploymentError::reported(FailureClass::Refused, format!("{key} under {}: {reason}", zone.zone().identity.id))),
                    _ => None,
                };
                let observed = found.map(|record| json!({ "key": record.key, "set": record.content.set(), "native": record.native, "supported": record.content.set().is_some() }));
                let object = Object::observed(&scope, "dns-record", &observed, owner, None).map(|object| Object { related, ..object }).map_err(DeploymentError::from);
                core::iter::once(object).chain(record_error.map(Err))
            });
            let failures = recorded.err().into_iter().chain(failure);
            Ok::<_, DeploymentError>(core::iter::once(parent.map_err(DeploymentError::from)).chain(objects).chain(failures.map(Err)).collect())
        });
        let controlled = self.mesh().and_then(|mesh| match mesh {
            Mesh::Tailscale(held) => Some((mesh, Provider::Tailscale, held.tailnet.to_string())),
            Mesh::Netbird(held) => Some((mesh, Provider::Netbird, held.endpoint.as_ref().origin().ascii_serialization())),
            Mesh::Wireguard(_) => None,
        });
        let peers = OptionFuture::from(controlled.map(async |(mesh, provider, id)| {
            let account = Account { provider, id: Some(id), location: Location::default(), parent: None, state: &state };
            let members = state.memberships().map(|(machine, mesh, joined)| (&joined.membership.member.identity, Address::from(StepKind::Membership(machine, &mesh)))).collect::<BTreeMap<_, _>>();
            let network = accounts.mesh(mesh).await?;
            let listed = stream::iter(network.peers()).flat_map(<dyn Supplier<_>>::discover);
            let objects = listed.map(|peer| {
                let peer = peer?;
                Ok(Object::observed(&account, "mesh-peer", &peer, members.get(&peer.identity).cloned(), None)?)
            });
            Ok::<_, DeploymentError>(objects.collect::<Vec<_>>().await)
        }));
        let ((holdings, errors), buckets, tunnels, records, peers) = tokio::join!(holdings.read(|_| true), buckets, tunnels, records, peers);
        let others = buckets.into_iter().chain(tunnels).chain(records).chain(peers).flatten_ok().map(Result::flatten).chain(errors.into_iter().map(Err));
        let others = others.flat_map(|read| match read {
            Ok(object) => vec![Ok(object)],
            Err(error) => Unresolved::of(&error).into_iter().map(|unresolved| Err(unresolved.into())).collect(),
        });
        let (mut objects, unread): (Vec<_>, BTreeSet<_>) = holdings.into_iter().flat_map(|held| Observer::observed(held, &state)).chain(others).partition_result();
        objects.sort_by(|left, right| (key(left), left.address.is_none()).cmp(&(key(right), right.address.is_none())));
        objects.dedup_by(|right, left| {
            let repeated = key(left) == key(right);
            if repeated && left.holder.is_none() {
                left.holder = right.holder.take();
            }
            repeated
        });
        Ok(Inventory { backend: self.document.backend.clone(), environment: self.name().clone(), observed_at: jiff::Timestamp::now(), objects, unread })
    }
}
