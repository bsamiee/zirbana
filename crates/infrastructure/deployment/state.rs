use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::{EitherOrBoth, Itertools};
use jiff::{SignedDuration, Timestamp};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_with::{TryFromInto, serde_as, skip_serializing_none};
use strum::VariantArray;
use uuid::Uuid;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::network::{INTERNET, Subnet, Vpc};
use zirbana::reference::{Address, Id, Kind, Origin, RecordedAddress, Segment};
use zirbana::route::Route;
use zirbana::{environment::Environment, machine::assets::Asset};
use zirbana_accounts::{ObjectReference, Provider, is_same};
use zirbana_code_hosts::Commit;
use zirbana_docker::{Project, projects};
use zirbana_placement::services::{DeliveryMode, MessageBinding, NativeNames, reverse_proxy};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::{Exposed, Outputs};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::grants::Granted;
use crate::DeploymentError;
use crate::application::task::TaskRun;
use crate::changes::{Protections, machine_address};
use crate::definition::disclosure::Disclose;
use crate::development::checkouts::Checkout;
use crate::errors::refused;
use crate::host::ownership::ServiceRole;

// --- [MODULES] -------------------------------------------------------------------------

mod claims;
pub mod clients;
pub mod copies;
pub(crate) mod grants;
pub mod record;
pub(crate) mod release;
pub(crate) mod renames;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OBJECT: &str = "object";

pub(crate) const CONTAINERS: &str = "containers";

const ORIGIN: &str = "origin";

pub(crate) const DEFAULT: &str = "default";

pub(crate) const VOLUME: &str = "volume";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RELEASES]

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: Fingerprint,
    #[schemars(with = "Option<String>")]
    pub source: Option<Commit>,
    pub restores: Option<Uuid>,
    pub reviewed: Option<ReviewedRelease> = None,
    pub publication: Option<Uuid> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewedRelease {
    pub fingerprint: Fingerprint,
    pub scope: Scope,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[display("{}, covering {}", release.revision, covers.iter().format_with(", ", |app, out| out(&format_args!("app:{app}"))))]
pub struct Committed {
    pub release: DeploymentIdentity,
    #[schemars(with = "String")]
    pub at: Timestamp,
    #[serde_as(as = "BTreeSet<TryFromInto<Id<{ Kind::App }>>>")]
    #[schemars(with = "BTreeSet<Id<{ Kind::App }>>")]
    pub covers: BTreeSet<Name>,
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::App }>>, _>")]
    pub apps: BTreeMap<Name, Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) basis: BTreeMap<Address, Fingerprint>,
}

impl Committed {
    fn without_basis(&self) -> Self { Self { release: self.release.clone(), at: self.at, covers: self.covers.clone(), apps: self.apps.clone(), basis: BTreeMap::new() } }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Progress<'state> {
    Unstarted,
    Pending,
    Applied(&'state Committed),
}

// --- [REVIEWS]

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Basis {
    pub(crate) scope: Scope,
    pub(crate) parts: BTreeMap<Address, Fingerprint>,
    pub(crate) moves: BTreeMap<Address, Address>,
}

impl Basis {
    pub(crate) fn of(state: &Snapshot, scope: Scope) -> Result<Self, StateFailure> {
        let parts = state.objects(|address| scope.covers(address)).into_iter().map(|(address, part)| Ok((address, Fingerprint::of(&part)?)));
        let parts = parts.collect::<Result<_, serde_json::Error>>()?;
        Ok(Self { scope, parts, moves: state.moving.clone() })
    }

    pub(crate) fn changed<'basis>(&'basis self, current: &'basis Self) -> impl Iterator<Item = &'basis Address> { differing(&self.parts, &current.parts) }

    pub(crate) fn require(&self, state: &Snapshot, environment: &Name) -> Result<(), StateFailure> {
        let current = Self::of(state, self.scope.clone())?;
        let changed = state.unreviewed_move(&self.moves).or_else(|| self.changed(&current).next());
        changed.map_or(Ok(()), |address| Err(StateFailure::Changed { environment: environment.to_string(), address: address.to_string() }))
    }
}

// --- [SNAPSHOTS]

#[serde_as]
#[serde_with::apply(BTreeMap => #[serde(skip_serializing_if = "BTreeMap::is_empty")])]
#[skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Snapshot {
    pub records: BTreeMap<Address, Record<Address>>,
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    pub hosts: BTreeMap<Name, String>,
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    #[schemars(skip)]
    pub(crate) ssh_keys: BTreeMap<Name, crate::machines::connections::ManagedKey>,
    #[serde(skip_serializing_if = "record::Volumes::is_empty")]
    pub volumes: record::Volumes,
    pub(crate) archive_owners: BTreeMap<Address, Address>,
    #[schemars(skip)]
    pub(crate) grants: BTreeMap<Address, Granted>,
    #[schemars(skip)]
    pub(crate) announced: BTreeMap<Address, BTreeSet<RecordedAddress>>,
    #[serde(skip_serializing_if = "record::Record::is_empty")]
    pub services: record::Record,
    pub declared: Option<Box<Environment>>,
    pub checkout: Option<Checkout>,
    pub copy: Option<copies::DataCopy>,
    pub(crate) rollback_hold: Option<Uuid>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    stopped: bool,
    pending: BTreeMap<Address, DeploymentIdentity>,
    releases: BTreeMap<Address, Arc<[Committed]>>,
    changed_by: BTreeMap<Address, Fingerprint>,
    pub(crate) last_runs: BTreeMap<Address, TaskRun>,
    #[schemars(skip)]
    pub(crate) rotation: Option<Box<crate::rotation::Rotation>>,
    #[schemars(skip)]
    pub(crate) upkeep: Option<Box<crate::controller::upkeep::Progress>>,
    #[schemars(skip)]
    workload_renames: Option<claims::WorkloadRenames>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[schemars(with = "Option<String>")]
    release_key: Option<SecretString>,
    #[serde(skip)]
    released: BTreeMap<Address, Vec<Arc<Self>>>,
    #[serde(skip)]
    pub(crate) moving: BTreeMap<Address, Address>,
    #[serde(skip)]
    pub(crate) journal: Vec<zirbana::project::Renames>,
}

impl Disclose for Snapshot {
    fn disclosed(self) -> Self {
        let instances =
            self.services.instances.into_iter().map(|(name, held)| (name, record::Instance { secrets: BTreeMap::new(), shares: BTreeMap::new(), credentials: record::Credentials::default(), ..held }));
        let (services, records) = (record::Record { instances: instances.collect() }, self.records.disclosed());
        let releases = self.releases.into_iter().map(|(holder, held)| (holder, held.iter().map(Committed::without_basis).collect())).collect();
        Self {
            records,
            ssh_keys: BTreeMap::new(),
            announced: BTreeMap::new(),
            services,
            declared: self.declared.disclosed(),
            releases,
            rotation: None,
            upkeep: None,
            workload_renames: None,
            release_key: None,
            ..self
        }
    }
}

impl Snapshot {
    // --- [RECORDS]

    pub(crate) fn from_storage(services: record::Record, volumes: record::Volumes) -> Self { Self { volumes, services, ..Self::default() } }

    #[must_use]
    pub fn record(&self, address: &Address) -> Option<&Record<Address>> { self.records.get(address) }

    pub(crate) fn container_id(&self, address: &Address, machine: &Name, name: &str) -> Option<&str> {
        self.record(address)?.outputs()?.values.get(CONTAINERS)?.get(machine.as_ref())?.get(name)?.as_str()
    }

    pub(crate) fn service_volume(&self, instance: &Name) -> Option<(&record::MountPoint, &record::Retained)> {
        let named = self.services.instances.get(instance)?.volume.as_deref();
        match named {
            Some(name) => self.volumes.0.iter().find(|(point, held)| point.replica.owner.kind() == Kind::Volume && held.volume == name),
            None => self.volumes.of(&self.services.address(instance)).next(),
        }
    }

    pub(crate) fn home(&self, instance: &Name) -> Option<&Name> { self.service_volume(instance)?.0.replica.machine.as_ref() }

    pub(crate) fn stored(&self) -> impl Iterator<Item = (&Name, &Name)> { self.services.instances.keys().filter_map(|name| Some((name, self.home(name)?))) }

    pub(crate) fn forget_machine(&mut self, name: &Name) {
        self.hosts.remove(name);
        self.ssh_keys.remove(name);
        self.upkeep.iter_mut().for_each(|progress| progress.forget(name));
        self.volumes.0.retain(|record::MountPoint { replica, .. }, _| replica.machine.as_ref() != Some(name) || replica.owner.kind() == Kind::Volume || self.services.server(&replica.owner).is_some());
    }

    pub(crate) fn forget_gone(&mut self, observed: &projects::Observation, is_forgotten: impl Fn(&record::Replica) -> bool) -> Vec<String> {
        let gone = self.volumes.0.extract_if(.., |point, held| point.replica.owner.kind() != Kind::Volume && is_forgotten(&point.replica) && observed.lacks_volume(&held.volume)).collect::<Vec<_>>();
        let emptied = self.services.instances.iter_mut().filter(|(name, server)| gone.iter().any(|(point, _)| point.replica.owner == server.address(name)));
        emptied.for_each(|(_, server)| *server = record::Instance { ports: core::mem::take(&mut server.ports), ..record::Instance::default() });
        gone.into_iter().filter(|(_, held)| held.created.is_some()).map(|(_, held)| held.volume).collect()
    }

    pub(crate) fn standing(&self) -> impl Iterator<Item = &Address> { self.records.iter().filter(|(_, record)| record.current.is_some()).map(|(address, _)| address) }

    pub(crate) fn output<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, DeploymentError> {
        Ok(self.record(address).and_then(Record::outputs).map_or(Ok(None), |outputs| outputs.read(name))?)
    }

    pub fn held(&self, address: &Address) -> Result<Option<ObjectReference>, DeploymentError> { self.output(address, OBJECT) }

    pub(crate) fn removable(&self, address: &Address) -> Result<Option<ObjectReference>, DeploymentError> {
        match self.held(address)? {
            None => Ok(self.record(address).and_then(|record| record.current.as_ref()).map(Request::object).transpose()?.flatten()),
            held => Ok(held),
        }
    }

    pub(crate) fn is_adopted(&self, address: &Address) -> Result<bool, DeploymentError> { Ok(matches!(self.output(address, ORIGIN)?, Some(Origin::Adopt(_)))) }

    pub(crate) fn is_default(&self, address: &Address) -> Result<bool, DeploymentError> { Ok(self.output(address, DEFAULT)?.unwrap_or_default()) }

    pub(crate) fn origin(&self, address: &Address, stated: &Origin) -> Result<Origin, DeploymentError> { Ok(sustained(self.output(address, ORIGIN)?, stated)) }

    pub(crate) fn is_borrowed(&self, address: &Address) -> bool { self.held(address).is_ok_and(|held| held.is_some_and(|held| held.owner.is_none())) }

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<ObjectReference>, DeploymentError> {
        let Some(held) = self.held(address)? else { return Ok(None) };
        let matches_provider = held.scope.as_ref().zip(provider).is_none_or(|(scope, provider)| scope.provider == provider.to_string());
        let matches_id = |id: &str| [&held.identity.id, &held.identity.immutable].into_iter().any(|native| provider.map_or(native == id, |provider| is_same(provider, native, id)));
        let stated = self.output::<Origin>(address, ORIGIN)?.unwrap_or_default();
        match (matches_provider, origin.id(), held.owner) {
            (false, _, Some(_)) => Err(refused(address, format!("holds {}, which this environment manages at another provider. Remove the recorded object first", held.identity.id))),
            (false, _, None) => Ok(None),
            _ if *origin == stated => Ok(Some(held)),
            (_, None, owner) => Ok(owner.map(|_| held)),
            (_, _, None) => Ok(None),
            (_, Some(id), Some(_)) if matches_id(id) => Ok(matches!(origin, Origin::Adopt(_)).then_some(held)),
            (_, Some(id), Some(_)) => Err(refused(address, format!("holds {}, which this environment manages, where the declaration states {id}. Remove the recorded object first", held.identity.id))),
        }
    }

    pub(crate) fn native(&self) -> NativeNames {
        let mut names = self.services.native();
        let standing = self.records.iter().filter_map(|(address, record)| Some((address, &record.current.as_ref()?.work)));
        names.resources.extend(standing.clone().filter_map(|(address, work)| work.get("name")?.as_str().map(|name| (address.clone(), name.to_owned()))));
        let messages = standing.filter(|(address, _)| matches!(address.kind(), Kind::Database | Kind::Queue | Kind::Stream));
        let deliveries = messages.flat_map(|(_, work)| {
            let bindings = ["queues", "streams"].into_iter().filter_map(move |key| work.get(key)?.as_array()).flatten();
            let nested = bindings.filter_map(|value| MessageBinding::deserialize(value).ok().map(|binding| binding.delivery));
            nested.chain(work.get("delivery").and_then(|value| DeliveryMode::deserialize(value).ok()))
        });
        for delivery in deliveries {
            names.resources.extend(delivery.senders().into_iter().flatten().map(|(address, sender)| (address.clone(), sender.role.clone())));
        }
        names
    }

    pub(crate) fn declaration(&self, current: &Environment) -> Environment {
        let unrecorded = Environment { id: current.id.clone(), .. };
        let prior = self.declared.as_deref().unwrap_or(&unrecorded);
        let live = |address: &Address| self.record(address).is_some_and(|record| !record.is_vacant());
        let sources = prior.assets().filter(|asset| live(&asset.address())).filter_map(Asset::dependency).collect::<BTreeSet<_>>();
        let declared = current.assets().map(Asset::address).collect::<BTreeSet<_>>();
        let held = |asset: Asset<'_>| {
            let address = asset.address();
            !declared.contains(&address) && (live(&address) || sources.contains(&address))
        };
        let hosts = prior.assets().filter(|asset| held(*asset)).filter_map(Asset::machine).collect::<BTreeSet<_>>();
        let is_needed = |id: &Id<{ Kind::Machine }>| live(&id.into()) || self.hosts.contains_key(id.name()) || hosts.contains(id);
        let continued = current.networks.iter().map(|network| {
            let segment = |cidr| Address::from(&network.id).child(Segment::Subnet(cidr));
            let earlier = prior.networks.iter().filter(|before| before.id == network.id).flat_map(|before| &before.subnets).collect::<Vec<_>>();
            let kept = network.subnets.iter().map(|subnet| {
                let is_free = subnet.routes.iter().all(|route| route.to != INTERNET[0]) && live(&segment(subnet.cidr).child(Segment::Gateway));
                let gateway = earlier.iter().find(|before| is_free && before.cidr == subnet.cidr).and_then(|before| before.nat.clone());
                Subnet { nat: subnet.nat.clone().or(gateway), ..subnet.clone() }
            });
            let left = earlier.iter().filter(|before| live(&segment(before.cidr)) && network.subnets.iter().all(|subnet| subnet.cidr != before.cidr));
            let left = left.map(|before| Subnet { machines: Vec::new(), routes: Vec::new(), ..Subnet::clone(before) });
            Vpc { subnets: kept.chain(left).collect(), ..network.clone() }
        });
        let networks = continued.collect::<Vec<_>>();
        let is_published = self.records.iter().any(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel]));
        let routes = current.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| current.zone.clone()), ..route.clone() }).collect::<Vec<_>>();
        Environment {
            networks: with_kept(&networks, &prior.networks, |network| live(&(&network.id).into()) && networks.iter().all(|stated| stated.id != network.id)),
            machines: with_kept(&current.machines, &prior.machines, |machine| is_needed(&machine.id) && current.machines.iter().all(|stated| stated.id != machine.id)),
            disks: with_kept(&current.disks, &prior.disks, |disk| held(Asset::Disk(disk))),
            volumes: with_kept(&current.volumes, &prior.volumes, |volume| live(&(&volume.id).into()) && current.volumes.iter().all(|stated| stated.id != volume.id)),
            snapshots: with_kept(&current.snapshots, &prior.snapshots, |snapshot| held(Asset::Snapshot(snapshot))),
            addresses: with_kept(&current.addresses, &prior.addresses, |address| held(Asset::Address(address))),
            images: with_kept(&current.images, &prior.images, |image| held(Asset::Image(image))),
            routes: with_kept(&routes, &prior.routes, |route| is_published && routes.iter().all(|stated| (&stated.zone, &stated.edge) != (&route.zone, &route.edge))),
            zone: current.zone.clone().or_else(|| prior.zone.clone().filter(|zone| live(&zone.id().into()))),
            preview: false,
            preview_routes: BTreeMap::new(),
            ..release::without_apps(current, |_| true)
        }
    }

    // --- [PROTECTION]

    pub(crate) fn protections<'state>(&'state self, address: &Address) -> impl Iterator<Item = &'state Address> {
        let server = self.services.home(address).map(|(instance, _)| self.services.address(instance));
        let holds = move |held: &Address| {
            iter::once(address).chain(&server).any(|covering| covering.contains(held)) || self.services.home(held).is_some_and(|(instance, _)| self.services.address(instance).contains(address))
        };
        self.records.iter().filter(|(_, record)| record.is_protected()).map(|(held, _)| held).filter(move |held| holds(held))
    }

    pub(crate) fn protection(&self, address: &Address) -> Option<&Address> { self.protections(address).next() }

    pub(crate) fn guard(&mut self, stated: &Protections, is_written: impl Fn(&Address) -> bool) {
        let written = self.records.iter_mut().filter(|(address, _)| address.kind() != Kind::Backup && is_written(address));
        written.filter_map(|(address, record)| Some((stated.of(address)?, record))).for_each(|(is_protected, record)| record.protect(is_protected));
    }

    pub(crate) fn proxies(&self, is_kept: impl Fn(&Address) -> bool) -> BTreeSet<Name> {
        let fronted = self.services.proxied().filter(|name| is_kept(&self.services.address(name)));
        fronted.map(|name| reverse_proxy(self.home(name), |engine| engine).name).collect()
    }

    pub(crate) fn kept_units(&self, project: &Project, awaited: &BTreeSet<Name>, is_declared: impl Fn(&Address) -> bool) -> BTreeSet<String> {
        let is_kept = |address: &Address| !is_declared(address) && self.protection(address).is_some();
        let containers = self.records.keys().filter(|address| is_kept(address)).filter_map(|address| if let [Segment::Container(name)] = address.segments() { Some(name.clone()) } else { None });
        let proxies = self.proxies(is_kept).into_iter().filter(|proxy| !is_declared(&Segment::Instance(proxy.clone()).into()));
        let instances = self.services.instances.iter().filter(|(name, _)| awaited.contains(*name) || is_kept(&self.services.address(name)));
        let units = instances.flat_map(|(name, instance)| {
            let roles = instance.ownership.as_ref().map_or(ServiceRole::VARIANTS, |ownership| ServiceRole::of(ownership.engine));
            roles.iter().map(move |role| role.container_name(project, name))
        });
        containers.chain(proxies).map(|name| project.container_name(name)).chain(units).collect()
    }

    pub(crate) fn vacate(&mut self, address: &Address, record: Record<Address>) {
        if let [.., Segment::Order(order)] = address.segments()
            && let Some(parent) = address.parent()
        {
            self.forget_order(&parent, *order);
            self.records.insert(address.clone(), record);
            return;
        }
        let data = self.volumes.selected(address).flat_map(|(_, held)| self.services.occupants(&held.volume)).collect::<BTreeSet<_>>();
        if let [Segment::Machine(name)] = address.segments() {
            self.forget_machine(name);
        }
        let share = self.services.home(address).map(|(instance, share)| (instance.clone(), share.to_owned()));
        share.into_iter().for_each(|(instance, share)| self.services.instances.get_mut(&instance).into_iter().for_each(|held| held.release(&share)));
        let volume = record.removed().and_then(|request| request.outputs()?.values.get(VOLUME)?.as_str());
        let is_gone = |name: &Name, held: &record::Instance| {
            data.contains(&held.address(name))
                || match self.home(name) {
                    Some(_) => held.volume.is_none() && volume == Some(name.as_ref()) && !held.is_shared(),
                    None => *address == held.address(name).child(Segment::Runtime),
                }
        };
        let gone = self.services.instances.iter().filter(|(name, held)| is_gone(name, held)).map(|(name, held)| (name.clone(), held.address(name))).collect::<BTreeMap<_, _>>();
        let owners = iter::once(address).chain(&data).chain(gone.values());
        self.records.retain(|held, part| !part.abandoned.is_empty() || matches!(held.kind(), Kind::Backup | Kind::Order) || !owners.clone().any(|owner| owner.contains(held)));
        self.volumes.0.retain(|point, _| !point.replica.selected(address) && gone.values().all(|instance| *instance != point.replica.owner));
        self.grants.retain(|object, _| !owners.clone().any(|owner| owner.contains(object)));
        self.services.instances.retain(|name, _| !gone.contains_key(name));
        self.records.insert(address.clone(), record);
    }

    pub(crate) fn forget_order(&mut self, address: &Address, order: Uuid) { self.records.get_mut(address).into_iter().for_each(|record| record.abandoned.retain(|request| request.id != order)); }

    pub(crate) fn forget(&mut self, is_declared: impl Fn(&Address) -> bool) {
        let proxies = self.proxies(|address| self.protection(address).is_some());
        let is_kept = |(name, held): &(&Name, &record::Instance)| {
            let address = held.address(name);
            held.keeps_data() || proxies.contains(*name) || is_declared(&address) || self.protection(&address).is_some()
        };
        let kept = self.services.instances.iter().filter(is_kept).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
        self.services.instances.retain(|name, _| kept.contains(name));
        let is_workload = |address: &Address| matches!(Kind::from(address.root()), Kind::App | Kind::Bucket | Kind::Container | Kind::Daemon | Kind::Queue | Kind::Stream);
        let services = &self.services;
        self.records.retain(|address, record| {
            record.open().is_some() || !record.abandoned.is_empty() || record.is_protected() || !is_workload(address) || is_declared(address) || services.stored_in(address).is_some()
        });
    }

    pub(crate) fn former<'state>(&'state self, named: &'state Environment) -> impl Iterator<Item = &'state Machine> {
        let server = |machine: &'state Machine| match machine.reach() {
            Reach::Direct(host, login) => Some((host, login.port)),
            Reach::Created(_) | Reach::Found(_) | Reach::Priced => None,
        };
        let recorded = self.declared.iter().flat_map(|declared| &declared.machines);
        recorded.filter(move |held| server(held).is_some() && self.hosts.contains_key(held.id.name()) && named.machines.iter().all(|stated| stated.id != held.id && server(stated) != server(held)))
    }

    pub(crate) fn departed(&self, named: &Environment) -> impl Iterator<Item = Address> {
        let stated = named.machines.iter().map(|machine| &machine.id).chain(named.retire_machines.iter().map(|request| &request.machine)).map(Address::from);
        let direct = self.declared.iter().flat_map(|held| &held.machines).filter(|machine| matches!(machine.reach(), Reach::Direct(..))).map(|machine| machine.id.name()).collect::<BTreeSet<_>>();
        let storage = self.volumes.0.keys().filter_map(|point| {
            let (on, owner) = (point.replica.machine.as_ref()?, &point.replica.owner);
            let retained = !direct.contains(on) || owner.kind() == Kind::Volume || self.services.server(owner).is_some() || self.protection(owner).is_some();
            retained.then(|| machine_address(on, None))
        });
        let needed = stated.chain(self.former(named).map(|held| Address::from(&held.id))).chain(storage).collect::<BTreeSet<_>>();
        let recorded = self.records.keys().filter(|address| address.kind() == Kind::Machine && self.is_borrowed(address)).cloned();
        let known = self.hosts.keys().map(|name| machine_address(name, None)).chain(recorded).unique();
        known.filter(move |address| !needed.contains(address) && (self.is_borrowed(address) || self.record(address).is_none_or(Record::is_vacant)))
    }

    pub(crate) fn prune(&mut self, is_settled: impl Fn(&Address) -> bool) {
        let retiring = self.declared.iter().flat_map(|declared| &declared.retire_machines).map(|request| Address::from(&request.machine)).collect::<BTreeSet<_>>();
        self.records.retain(|address, record| !record.is_vacant() || retiring.contains(address) || !is_settled(address));
    }

    // --- [FINGERPRINTS]

    pub fn fingerprint(&self) -> Result<Fingerprint, StateFailure> { Ok(Fingerprint::of(self)?) }

    pub(crate) fn unreviewed_move(&self, moves: &BTreeMap<Address, Address>) -> Option<&Address> {
        self.moving.iter().find(|(former, current)| moves.get(*former) != Some(*current)).map(|(former, _)| former)
    }

    pub(crate) const fn renaming(&self) -> bool { !self.moving.is_empty() || !self.journal.is_empty() }

    pub(crate) fn changed_by(&self, address: &Address) -> Option<Fingerprint> { self.changed_by.get(address).copied() }

    pub(crate) fn key(&self) -> Option<SecretString> { self.release_key.clone() }

    pub(crate) fn fresh_key() -> SecretString { format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into() }

    pub(crate) fn keep_key(&mut self, key: &SecretString) { _ = self.release_key.get_or_insert_with(|| key.clone()); }

    // --- [RELEASES]

    #[must_use]
    pub fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.values().max_by_key(|pending| pending.revision) }

    pub(crate) fn returning(&self) -> Option<(Uuid, BTreeSet<Address>)> {
        let (restores, newest) = self.pending.values().filter_map(|held| Some((held.restores?, held))).max_by_key(|(_, held)| held.revision)?;
        Some((restores, self.pending.iter().filter(|(_, held)| *held == newest).map(|(holder, _)| holder.clone()).collect()))
    }

    pub(crate) fn unsettled(&self, scope: &Scope) -> Option<&DeploymentIdentity> { self.pending.iter().find(|(address, _)| scope.covers(address)).map(|(_, release)| release) }

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.committed().map(|committed| &committed.release) }

    pub(crate) fn committed(&self) -> Option<&Committed> { self.releases.values().filter_map(|held| held.last()).max_by_key(|committed| committed.at) }

    #[must_use]
    pub fn is_operated(&self) -> bool { !self.stopped && self.whole_release().is_some() }

    pub(crate) const fn is_stopped(&self) -> bool { self.stopped }

    pub(crate) fn whole_release(&self) -> Option<&DeploymentIdentity> { self.releases.get(&environment_address())?.last().map(|committed| &committed.release) }

    pub(crate) fn published(&self, source: Commit, publication: Uuid) -> bool {
        self.releases.get(&environment_address()).is_some_and(|held| held.iter().any(|committed| committed.release.source == Some(source) && committed.release.publication == Some(publication)))
    }

    pub(crate) fn deployment(&self, id: Uuid) -> Option<&DeploymentIdentity> {
        let committed = self.releases.values().flat_map(|held| held.iter()).map(|committed| &committed.release);
        self.pending.values().chain(committed).find(|held| held.revision.id == id)
    }

    pub(crate) fn release(&self, revision: Revision) -> Option<&DeploymentIdentity> { self.deployment(revision.id).filter(|held| held.revision == revision) }

    pub(crate) fn progress(&self, revision: Revision) -> Progress<'_> {
        if self.pending.values().any(|held| held.revision == revision) {
            Progress::Pending
        } else {
            self.releases.values().filter_map(|held| held.last()).find(|last| last.release.revision == revision).map_or(Progress::Unstarted, Progress::Applied)
        }
    }

    pub(crate) fn resumed(&self, covered: &BTreeSet<Address>) -> Option<&DeploymentIdentity> {
        let root = environment_address();
        let whole = covered.contains(&root);
        let overlaps = |holder: &Address| whole || *holder == root || covered.contains(holder);
        match self.pending.iter().find(|(holder, _)| overlaps(holder)) {
            Some((_, release)) => self.pending.iter().filter(|(_, held)| *held == release).map(|(holder, _)| holder).eq(covered).then_some(release),
            None => {
                let last = self.releases.iter().filter(|(holder, _)| overlaps(holder)).filter_map(|(_, held)| held.last()).max_by_key(|held| held.at)?;
                let owners = self
                    .releases
                    .iter()
                    .filter(|(_, held)| held.binary_search_by_key(&last.at, |entry| entry.at).ok().and_then(|index| held.get(index)).is_some_and(|entry| entry.release == last.release));
                owners.map(|(holder, _)| holder).eq(covered).then_some(&last.release)
            }
        }
    }

    pub(crate) fn released(&self) -> impl Iterator<Item = (&Address, &Request<Address>)> {
        self.released.iter().flat_map(|(app, parts)| parts.iter().flat_map(|part| part.records.values()).filter_map(|record| record.current.as_ref()).map(move |request| (app, request)))
    }

    pub(crate) fn apps(&self) -> impl Iterator<Item = (&Name, &Record<Address>)> {
        self.records.iter().filter(|(address, _)| address.kind() == Kind::Release).filter_map(|(address, record)| Some((address.root().try_as_app_ref()?, record)))
    }

    pub(crate) fn releasing(&self) -> impl Iterator<Item = &Request<Address>> { self.apps().flat_map(|(_, record)| record.live()) }

    pub(crate) fn running(&self) -> BTreeMap<Name, Uuid> { self.apps().filter_map(|(name, record)| Some((name.clone(), record.basis()?))).collect() }

    pub(crate) fn runs_of(&self, app: &Name) -> BTreeMap<Address, String> {
        let owner = Address::from(Segment::App(app.clone()));
        self.last_runs.iter().filter(|(task, _)| owner.contains(task)).map(|(task, run)| (task.clone(), run.container.clone())).collect()
    }

    fn timeline(&self) -> Vec<(&Address, &Committed, BTreeMap<&Name, &Uuid>)> {
        let committed = self.releases.iter().flat_map(|(holder, held)| held.iter().map(move |committed| (holder, committed)));
        let running = committed.sorted_by_key(|(holder, committed)| (committed.at, **holder != environment_address())).scan(BTreeMap::<&Name, &Uuid>::new(), |running, (holder, committed)| {
            match holder.segments() {
                [Segment::Release] => running.clear(),
                [Segment::App(app)] => {
                    _ = running.remove(app);
                }
                _ => (),
            }
            running.extend(committed.apps.iter());
            Some((holder, committed, running.clone()))
        });
        running.collect()
    }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = Committed> {
        self.timeline().into_iter().rev().unique_by(|(_, held, _)| held.release.revision).collect::<Vec<_>>().into_iter().map(|(_, Committed { release, at, covers, .. }, apps)| Committed {
            release: release.clone(),
            at: *at,
            covers: covers.clone(),
            apps: apps.into_iter().map(|(app, request)| (app.clone(), *request)).collect(),
            basis: BTreeMap::new(),
        })
    }

    pub(crate) fn earlier(&self) -> Option<Committed> {
        let running = self.running();
        self.history().find(|committed| committed.apps != running)
    }

    pub(crate) fn forget_releases(&mut self, needed: &BTreeSet<Uuid>, is_written: impl Fn(&Address) -> bool) {
        let is_needed = |part: &Arc<Self>| part.records.values().any(|record| record.basis().is_some_and(|id| needed.contains(&id)));
        self.released.iter_mut().filter(|(app, _)| is_written(&app.child(Segment::Release))).for_each(|(_, held)| held.retain(is_needed));
        let is_lost = |running: &BTreeMap<&Name, &Uuid>, app: &Name| running.get(app).is_some_and(|id| !needed.contains(*id));
        let timeline = self.timeline();
        let forgotten = timeline.iter().enumerate().rev().scan(false, |is_replaced, (index, (holder, committed, apps))| {
            let earlier = timeline.iter().take(index).rev().find(|(_, other, _)| other.at < committed.at);
            let is_repeated = matches!(holder.segments(), [Segment::App(app)] if is_lost(apps, app) && earlier.is_some_and(|(.., before)| is_lost(before, app)));
            let is_forgotten = is_written(holder) && (is_repeated || *is_replaced && apps.keys().any(|app| is_lost(apps, app)));
            *is_replaced = if is_forgotten { *is_replaced } else { **holder == environment_address() };
            Some(is_forgotten.then(|| (Address::clone(holder), committed.at)))
        });
        let forgotten = forgotten.flatten().into_group_map();
        self.releases.retain(|holder, held| {
            let ends = forgotten.get(holder).map_or_default(Vec::as_slice);
            *held = held.iter().filter(|committed| !ends.contains(&committed.at)).cloned().collect();
            !held.is_empty()
        });
    }

    pub(crate) fn holders(&self) -> impl Iterator<Item = &Address> { self.pending.keys() }

    pub(crate) fn abandon_release(&mut self) {
        self.pending.clear();
        self.stopped = true;
    }

    pub fn begin_release(&mut self, identity: &DeploymentIdentity, covered: &BTreeSet<Address>) -> Result<(), StateFailure> {
        let id = identity.revision.id;
        self.deployment(id).is_none_or(|held| held == identity).ok_or_else(|| StateFailure::conflict(&format_args!("release {id}"), "belongs to another deployment"))?;
        if covered.contains(&environment_address()) {
            self.pending.clear();
        }
        self.pending.extend(covered.iter().map(|holder| (holder.clone(), identity.clone())));
        Ok(())
    }

    pub fn commit_release(&mut self, covered: &BTreeSet<Address>) -> Result<DeploymentIdentity, StateFailure> {
        let identity =
            covered.iter().map(|holder| self.pending.get(holder)).all_equal_value().ok().flatten().cloned().ok_or_else(|| StateFailure::conflict(&"the release", "requires a pending deployment"))?;
        self.pending.retain(|holder, _| !covered.contains(holder));
        self.stopped = self.stopped && !covered.contains(&environment_address());
        let apps = self.running().into_iter().filter(|(app, _)| covers(covered, &Segment::App(app.clone()).into())).collect::<BTreeMap<_, _>>();
        let is_known = |holder: &Address| self.releases.get(holder).and_then(|held| held.last()).is_some_and(|last| last.release == identity && last.apps == apps);
        if !covered.iter().all(is_known) {
            let (now, following) = (Timestamp::now(), self.committed().and_then(|last| last.at.checked_add(SignedDuration::from_nanos(1)).ok()));
            let basis = identity.reviewed.as_ref().map(|reviewed| Ok::<_, StateFailure>(Basis::of(self, reviewed.scope.clone())?.parts)).transpose()?.unwrap_or_default();
            let committed = Committed { release: identity.clone(), at: following.map_or(now, |following| following.max(now)), covers: apps.keys().cloned().collect(), apps, basis };
            covered.iter().for_each(|holder| {
                let held = self.releases.entry(holder.clone()).or_default();
                let earlier = held.split_last().filter(|(latest, _)| latest.release == committed.release).map_or(&**held, |(_, earlier)| earlier);
                *held = earlier.iter().map(Committed::without_basis).chain([committed.clone()]).collect();
            });
        }
        Ok(identity)
    }

    // --- [PARTS]

    fn changed(&self, base: &Self) -> BTreeSet<Address> {
        let [before, after] = [base, self].map(|state| state.services.instances.iter().map(|(name, instance)| (name, serde_json::to_vec(instance).ok())).collect::<BTreeMap<_, _>>());
        let instances = differing(&before, &after).flat_map(|name| [base, self].map(|state| state.services.address(name)));
        let services = instances.chain(differing(&base.volumes.0, &self.volumes.0).map(|point| point.replica.owner.clone()));
        let hosts = differing(&base.hosts, &self.hosts).map(|name| Address::from(Segment::Machine(name.clone())));
        let keys = differing(&base.ssh_keys, &self.ssh_keys).map(|name| Segment::Machine(name.clone()).into());
        let releases = differing(&base.pending, &self.pending).chain(differing(&base.releases, &self.releases));
        let [held, next] = [base, self].map(|held| {
            let rotation = held.rotation.as_deref().map(crate::rotation::Rotation::progress);
            (&held.declared, &held.checkout, &held.copy, held.release_key.as_ref().map(ExposeSecret::expose_secret), held.rollback_hold, held.stopped, rotation, &held.upkeep)
        });
        let records = differing(&base.records, &self.records).chain(differing(&base.last_runs, &self.last_runs));
        let records = records
            .chain(releases)
            .chain(differing(&base.archive_owners, &self.archive_owners))
            .chain(differing(&base.grants, &self.grants))
            .chain(differing(&base.announced, &self.announced))
            .cloned();
        records.chain(hosts).chain(keys).chain(services).chain((held != next).then(environment_address)).collect()
    }

    fn objects(&self, is_included: impl Fn(&Address) -> bool) -> BTreeMap<Address, Self> {
        let records = entries(&self.records, &is_included, |address, _| address.clone(), |records| Self { records, ..Self::default() });
        let hosts = entries(&self.hosts, &is_included, |name, _| Segment::Machine(name.clone()).into(), |hosts| Self { hosts, ..Self::default() });
        let keys = entries(&self.ssh_keys, &is_included, |name, _| Segment::Machine(name.clone()).into(), |ssh_keys| Self { ssh_keys, ..Self::default() });
        let volumes = entries(&self.volumes.0, &is_included, |point, _| point.replica.owner.clone(), |volumes| Self { volumes: record::Volumes(volumes), ..Self::default() });
        let archives = entries(&self.archive_owners, &is_included, |owner, _| owner.clone(), |archive_owners| Self { archive_owners, ..Self::default() });
        let grants = entries(&self.grants, &is_included, |object, _| object.clone(), |grants| Self { grants, ..Self::default() });
        let services = entries(&self.services.instances, &is_included, |name, held| held.address(name), |instances| Self { services: record::Record { instances }, ..Self::default() });
        let last_runs = entries(&self.last_runs, &is_included, |task, _| task.clone(), |last_runs| Self { last_runs, ..Self::default() });
        let hold = ((self.rollback_hold.is_some() || self.stopped || self.release_key.is_some()) && is_included(&environment_address()))
            .then(|| (environment_address(), Self { rollback_hold: self.rollback_hold, stopped: self.stopped, release_key: self.key(), ..Self::default() }));
        records.chain(hosts).chain(keys).chain(volumes).chain(archives).chain(grants).chain(services).chain(last_runs).chain(hold).fold(BTreeMap::new(), placed)
    }

    fn split(&self, is_included: impl Fn(&Address) -> bool) -> BTreeMap<Address, Self> {
        let pending = entries(&self.pending, &is_included, |holder, _| holder.clone(), |pending| Self { pending, ..Self::default() });
        let releases = entries(&self.releases, &is_included, |holder, _| holder.clone(), |releases| Self { releases, ..Self::default() });
        let announced = entries(&self.announced, &is_included, |owner, _| owner.clone(), |announced| Self { announced, ..Self::default() });
        let is_stated = self.declared.is_some() || self.checkout.is_some() || self.copy.is_some() || self.rotation.is_some() || self.upkeep.is_some();
        let own = (is_stated && is_included(&environment_address())).then(|| {
            let (declared, checkout, copy, rotation, upkeep) = (self.declared.clone(), self.checkout.clone(), self.copy.clone(), self.rotation.clone(), self.upkeep.clone());
            (environment_address(), Self { declared, checkout, copy, rotation, upkeep, ..Self::default() })
        });
        pending.chain(releases).chain(announced).chain(own).fold(self.objects(&is_included), placed)
    }

    fn join(
        &mut self,
        Self {
            records,
            hosts,
            ssh_keys,
            volumes,
            archive_owners,
            grants,
            announced,
            services,
            declared,
            checkout,
            copy,
            rollback_hold,
            stopped,
            pending,
            releases,
            changed_by,
            last_runs,
            release_key,
            rotation,
            upkeep,
            ..
        }: Self,
    ) {
        self.records.extend(records);
        self.hosts.extend(hosts);
        self.ssh_keys.extend(ssh_keys);
        self.volumes.0.extend(volumes.0);
        self.archive_owners.extend(archive_owners);
        self.grants.extend(grants);
        self.announced.extend(announced);
        self.services.instances.extend(services.instances);
        self.declared = declared.or_else(|| self.declared.take());
        self.checkout = checkout.or_else(|| self.checkout.take());
        self.copy = copy.or_else(|| self.copy.take());
        self.rollback_hold = rollback_hold.or(self.rollback_hold);
        self.stopped |= stopped;
        self.pending.extend(pending);
        self.releases.extend(releases);
        self.changed_by.extend(changed_by);
        self.last_runs.extend(last_runs);
        self.release_key = release_key.or_else(|| self.release_key.take());
        self.rotation = rotation.or_else(|| self.rotation.take());
        self.upkeep = upkeep.or_else(|| self.upkeep.take());
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn entries<K: Clone + Ord, V: Clone>(
    held: &BTreeMap<K, V>,
    is_included: impl Fn(&Address) -> bool,
    address: impl Fn(&K, &V) -> Address,
    part: impl Fn(BTreeMap<K, V>) -> Snapshot,
) -> impl Iterator<Item = (Address, Snapshot)> {
    let addressed = held.iter().map(move |(key, value)| (address(key, value), key, value)).filter(move |(at, ..)| is_included(at));
    addressed.map(move |(at, key, value)| (at, part([(key.clone(), value.clone())].into())))
}

fn placed(mut parts: BTreeMap<Address, Snapshot>, (address, part): (Address, Snapshot)) -> BTreeMap<Address, Snapshot> {
    parts.entry(address).or_default().join(part);
    parts
}

pub(crate) fn differing<'map, K: Ord, V: PartialEq>(base: &'map BTreeMap<K, V>, next: &'map BTreeMap<K, V>) -> impl Iterator<Item = &'map K> {
    base.iter().merge_join_by(next, |(one, _), (other, _)| one.cmp(other)).filter_map(|pair| match pair {
        EitherOrBoth::Both((_, before), (_, after)) if before == after => None,
        EitherOrBoth::Both((key, _), _) | EitherOrBoth::Left((key, _)) | EitherOrBoth::Right((key, _)) => Some(key),
    })
}

fn with_kept<T: Clone>(current: &[T], prior: &[T], is_kept: impl Fn(&T) -> bool) -> Vec<T> { current.iter().chain(prior.iter().filter(|held| is_kept(held))).cloned().collect() }

pub(crate) fn sealed(key: &SecretString, inputs: &impl Serialize) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(key.expose_secret(), inputs)) }

pub(crate) fn environment_address() -> Address { Segment::Release.into() }

pub(crate) fn covered(apps: &BTreeSet<Id<{ Kind::App }>>) -> BTreeSet<Address> { if apps.is_empty() { BTreeSet::from([environment_address()]) } else { apps.iter().map(Address::from).collect() } }

pub(crate) fn covers(covered: &BTreeSet<Address>, address: &Address) -> bool { covered.contains(&environment_address()) || covered.iter().any(|holder| holder.contains(address)) }

pub(crate) fn claimed(address: &Address) -> Address {
    match address.root() {
        Segment::Machine(_) | Segment::Network(_) | Segment::Zone(_) => address.clone(),
        root => root.clone().into(),
    }
}

pub(crate) fn is_released(address: &Address) -> bool { matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress]) }

pub(crate) fn earlier<T: DeserializeOwned, E>(step: &Step<'_, Address, E>, name: &str) -> Result<Option<T>, DeploymentError> { Ok(step.current().map_or(Ok(None), |outputs| outputs.read(name))?) }

pub(crate) fn object<E>(step: &Step<'_, Address, E>, held: &ObjectReference, stated: &Origin) -> Result<Outputs, DeploymentError> {
    Ok(Outputs::default().with(OBJECT, held)?.with(ORIGIN, &sustained(earlier(step, ORIGIN)?, stated))?)
}

fn sustained(recorded: Option<Origin>, stated: &Origin) -> Origin { recorded.filter(|origin| *stated == Origin::Create && matches!(origin, Origin::Adopt(_))).unwrap_or_else(|| stated.clone()) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use claims::{Claim, ClaimStore, Observation};
pub(crate) use claims::{Review, state_key, stored};
