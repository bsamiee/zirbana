use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, TryFromInto, serde_as, skip_serializing_none};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::assets::Asset;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Route;
use zirbana_accounts::Recorded;
use zirbana_code_hosts::Commit;
use zirbana_docker::Project;
use zirbana_placement::services::{NativeNames, reverse_proxy};
use zirbana_postgres::pgbouncer;
use zirbana_provisioning::execution::{Exposed, Outputs};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use crate::application::task::Attempt;
use crate::development::checkouts::Checkout;
use crate::disclosure::Disclose;
use crate::ownership::unit;
use crate::storage::refused;
use crate::{DeploymentError, record};

// --- [MODULES] -------------------------------------------------------------------------

mod claims;

pub use claims::{Claim, ClaimStore};
pub(crate) use claims::{local, state_key};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OBJECT: &str = "object";

pub(crate) const ORIGIN: &str = "origin";

pub(crate) const VOLUME: &str = "volume";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RELEASES]

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: Fingerprint,
    pub source: Option<Commit>,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{}, covering {}", release.revision, covers.iter().format_with(", ", |app, out| out(&format_args!("app:{app}"))))]
pub struct Committed {
    pub release: DeploymentIdentity,
    pub at: Timestamp,
    #[serde_as(as = "BTreeSet<TryFromInto<Id<{ Kind::App }>>>")]
    pub covers: BTreeSet<Name>,
    #[serde_as(as = "MapPreventDuplicates<TryFromInto<Id<{ Kind::App }>>, _>")]
    pub apps: BTreeMap<Name, Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) basis: BTreeMap<Address, Fingerprint>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Progress<'state> {
    Unstarted,
    Pending,
    Applied(&'state Committed),
}

// --- [SNAPSHOTS]

#[serde_as]
#[skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Snapshot {
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub records: BTreeMap<Address, Record<Address>>,
    #[serde_as(as = "MapPreventDuplicates<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<Name, String>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, TryFromInto<Id<{ Kind::Machine }>>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub volumes: BTreeMap<Name, Name>,
    #[serde(skip_serializing_if = "record::Record::is_empty")]
    pub services: record::Record,
    pub declared: Option<Box<Environment>>,
    pub checkout: Option<Checkout>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pending: BTreeMap<Address, DeploymentIdentity>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    releases: BTreeMap<Address, Vec<Committed>>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) last_runs: BTreeMap<Address, Attempt>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    release_key: Option<SecretString>,
    #[serde(skip)]
    released: BTreeMap<Address, Vec<Request<Address>>>,
    #[serde(skip)]
    pub(crate) moving: BTreeMap<Address, Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Disclose for Snapshot {
    fn disclosed(self) -> Self {
        let instances = self.services.instances.into_iter().map(|(name, held)| (name, record::Instance { secrets: BTreeMap::new(), shares: BTreeMap::new(), ..held }));
        let (services, records) = (record::Record { instances: instances.collect() }, self.records.disclosed());
        let without = |held: Vec<Committed>| held.into_iter().map(|committed| Committed { basis: BTreeMap::new(), ..committed }).collect();
        let releases = self.releases.into_iter().map(|(holder, held)| (holder, without(held))).collect();
        Self { records, services, declared: self.declared.disclosed(), releases, release_key: None, ..self }
    }
}

impl Snapshot {
    // --- [RECORDS]

    #[must_use]
    pub fn record(&self, address: &Address) -> Option<&Record<Address>> { self.records.get(address) }

    pub(crate) fn standing(&self) -> impl Iterator<Item = &Address> { self.records.iter().filter(|(_, record)| record.standing.is_some()).map(|(address, _)| address) }

    pub(crate) fn output<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, DeploymentError> {
        Ok(self.record(address).and_then(|record| record.outputs()?.values.get(name)).map(serde_path_to_error::deserialize).transpose()?)
    }

    pub fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> { self.output(address, OBJECT) }

    pub(crate) fn is_borrowed(&self, address: &Address) -> bool { self.held(address).is_ok_and(|held| held.is_some_and(|held| held.owner.is_none())) }

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin) -> Result<Option<Recorded>, DeploymentError> {
        let Some(held) = self.held(address)? else { return Ok(None) };
        let stated = self.output::<Origin>(address, ORIGIN)?.unwrap_or_default();
        match (origin, held.owner) {
            _ if *origin == stated => Ok(Some(held)),
            (Origin::Create, owner) => Ok(owner.map(|_| held)),
            (_, None) => Ok(None),
            (Origin::Existing(id) | Origin::Adopt(id), Some(_)) if [&held.identity.id, &held.identity.immutable].into_iter().any(|native| native.eq_ignore_ascii_case(id)) =>
                Ok(matches!(origin, Origin::Adopt(_)).then_some(held)),
            (Origin::Existing(id) | Origin::Adopt(id), Some(_)) =>
                Err(refused(address, format!("holds {}, which this environment manages, where the declaration states {id}. Remove the recorded object first", held.identity.id))),
        }
    }

    pub(crate) fn native(&self) -> NativeNames {
        let NativeNames { instances, resources } = self.services.native();
        let named = self.records.iter().filter_map(|(address, record)| Some((address.clone(), record.standing.as_ref()?.work.get("name")?.as_str()?.to_owned())));
        NativeNames { instances, resources: resources.into_iter().chain(named).collect() }
    }

    pub(crate) fn declaration(&self, current: &Environment) -> Environment {
        let live = |address: &Address| self.record(address).is_some_and(|record| !record.is_vacant());
        let prior = self.declared.as_deref().cloned().unwrap_or_else(|| Environment::new(current.id.clone()));
        let sources = prior.assets().filter(|asset| live(&asset.address())).filter_map(Asset::dependency).collect::<Vec<_>>();
        let held = |asset: Asset<'_>| current.assets().all(|stated| stated.address() != asset.address()) && (live(&asset.address()) || sources.contains(&asset.address()));
        let hosts = prior.assets().filter(|asset| held(*asset)).filter_map(|asset| asset.machine().cloned()).collect::<BTreeSet<_>>();
        let is_needed = |id: &Id<{ Kind::Machine }>| live(&id.into()) || self.hosts.contains_key(id.name()) || hosts.contains(id);
        let machines = prior.machines.iter().filter(|machine| is_needed(&machine.id) && current.machines.iter().all(|stated| stated.id != machine.id));
        let networks = prior.networks.iter().filter(|network| live(&(&network.id).into()) && current.networks.iter().all(|stated| stated.id != network.id));
        let is_published = self.records.iter().any(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel]));
        let zoned = current.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| current.zone.clone()), ..route.clone() }).collect::<Vec<_>>();
        let routes = prior.routes.iter().filter(|route| is_published && zoned.iter().all(|stated| (&stated.zone, &stated.edge) != (&route.zone, &route.edge))).cloned().collect::<Vec<_>>();
        Environment {
            networks: current.networks.iter().chain(networks).cloned().collect(),
            machines: current.machines.iter().chain(machines).cloned().collect(),
            disks: current.disks.iter().chain(prior.disks.iter().filter(|disk| held(Asset::Disk(disk)))).cloned().collect(),
            snapshots: current.snapshots.iter().chain(prior.snapshots.iter().filter(|snapshot| held(Asset::Snapshot(snapshot)))).cloned().collect(),
            addresses: current.addresses.iter().chain(prior.addresses.iter().filter(|address| held(Asset::Address(address)))).cloned().collect(),
            images: current.images.iter().chain(prior.images.iter().filter(|image| held(Asset::Image(image)))).cloned().collect(),
            routes: zoned.into_iter().chain(routes).collect(),
            retire_machines: current.retire_machines.clone(),
            zone: current.zone.clone().or_else(|| prior.zone.clone().filter(|zone| live(&zone.id().into()))),
            ..Environment::new(current.id.clone())
        }
    }

    // --- [PROTECTION]

    pub(crate) fn protection(&self, address: &Address) -> Option<&Address> {
        let holds = |held: &Address| address.contains(held) || self.services.home(held).is_some_and(|(instance, _)| self.services.address(instance).contains(address));
        self.records.iter().filter(|(_, record)| record.is_protected()).map(|(held, _)| held).find(|held| holds(held))
    }

    pub(crate) fn guard(&mut self, protected: &BTreeSet<Address>, is_written: impl Fn(&Address) -> bool) {
        let guarded = self.records.iter_mut().filter(|(address, _)| address.kind() != Kind::Backup && is_written(address) && protected.iter().any(|held| held.contains(address)));
        guarded.for_each(|(_, record)| record.protect(true));
    }

    pub(crate) fn proxies(&self, is_kept: impl Fn(&Address) -> bool) -> BTreeSet<Name> {
        let fronted = self.services.proxied().filter(|name| is_kept(&self.services.address(name)));
        fronted.filter_map(|name| Some(reverse_proxy(self.volumes.get(name), |engine| engine).ok()?.name().clone())).collect()
    }

    pub(crate) fn kept_units(&self, project: &Project, is_declared: impl Fn(&Address) -> bool) -> BTreeSet<String> {
        let is_kept = |address: &Address| !is_declared(address) && self.protection(address).is_some();
        let containers = self.records.keys().filter(|address| is_kept(address)).filter_map(|address| if let [Segment::Container(name)] = address.segments() { Some(name.clone()) } else { None });
        let proxies = self.proxies(is_kept).into_iter().filter(|proxy| !is_declared(&Segment::Instance(proxy.clone()).into()));
        let instances = self.services.instances.keys().filter(|name| is_kept(&self.services.address(name)));
        let units = instances.flat_map(|name| [None, Some(pgbouncer::NAME)].into_iter().filter_map(|part| unit(project, name, part).ok()));
        containers.chain(proxies).map(|name| project.container_name(name)).chain(units).collect()
    }

    pub(crate) fn vacate(&mut self, address: &Address, record: Record<Address>) {
        self.records.retain(|held, _| !address.contains(held));
        self.hosts.retain(|machine, _| *address != Segment::Machine(machine.clone()).into());
        let share = self.services.home(address).map(|(instance, share)| (instance.clone(), share.to_owned()));
        share.into_iter().for_each(|(instance, share)| self.services.instances.get_mut(&instance).into_iter().for_each(|held| held.release(&share)));
        let volume = record.removed().and_then(|outputs| outputs.values.get(VOLUME)?.as_str());
        let is_gone = |name: &Name, held: &record::Instance| match self.volumes.get(name) {
            Some(_) => volume == Some(name.as_ref()) && !held.is_shared(),
            None => *address == held.address(name).child(Segment::Runtime),
        };
        let gone = self.services.instances.iter().filter(|(name, held)| is_gone(name, held)).map(|(name, held)| (name.clone(), held.address(name))).collect::<BTreeMap<_, _>>();
        self.records.retain(|held, _| !gone.values().any(|instance| instance.contains(held)));
        self.volumes.retain(|name, _| !gone.contains_key(name));
        self.services.instances.retain(|name, _| !gone.contains_key(name));
        self.records.insert(address.clone(), record);
    }

    pub(crate) fn forget(&mut self, is_declared: impl Fn(&Address) -> bool) {
        let is_workload =
            |address: &Address| matches!(address.segments(), [Segment::App(_) | Segment::Bucket(_) | Segment::Container(_) | Segment::Daemon(_) | Segment::Queue(_) | Segment::Stream(_), ..]);
        let services = &self.services;
        self.records.retain(|address, record| record.open().is_some() || record.is_protected() || !is_workload(address) || is_declared(address) || services.home(address).is_some());
    }

    pub(crate) fn prune(&mut self, is_settled: impl Fn(&Address) -> bool) {
        let retiring = self.declared.iter().flat_map(|declared| &declared.retire_machines).map(|request| Address::from(&request.machine)).collect::<BTreeSet<_>>();
        self.records.retain(|address, record| !record.is_vacant() || retiring.contains(address) || !is_settled(address));
    }

    // --- [FINGERPRINTS]

    pub fn basis(&self) -> Result<Fingerprint, StateFailure> { Ok(Fingerprint::of(self)?) }

    pub(crate) fn parts(&self, scope: &Scope) -> Result<BTreeMap<Address, Fingerprint>, StateFailure> {
        let unreleased = Self { pending: BTreeMap::new(), releases: BTreeMap::new(), ..self.clone() };
        let parts = unreleased.split().into_iter().filter(|(address, _)| *address != environment() && scope.covers(address));
        Ok(parts.map(|(address, part)| Ok((address, Fingerprint::of(&part)?))).collect::<Result<_, serde_json::Error>>()?)
    }

    pub(crate) fn parts_of(&self, covered: &BTreeSet<Address>) -> Result<BTreeMap<Address, Fingerprint>, StateFailure> {
        let parts = self.parts(&if covered.contains(&environment()) { Scope::everything() } else { Scope::write(covered) })?;
        Ok(parts.into_iter().filter(|(address, _)| address.kind() != Kind::Backup).collect())
    }

    pub(crate) fn key(&self) -> Option<SecretString> { self.release_key.clone() }

    pub(crate) fn fresh_key() -> SecretString { format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into() }

    pub(crate) fn keep_key(&mut self, key: &SecretString) { _ = self.release_key.get_or_insert_with(|| key.clone()); }

    pub fn fingerprint(&mut self, inputs: &impl Serialize) -> Result<Fingerprint, StateFailure> {
        Ok(sealed(self.release_key.get_or_insert_with(Self::fresh_key), inputs)?)
    }

    // --- [RELEASES]

    #[must_use]
    pub fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.values().max_by_key(|pending| pending.revision) }

    pub(crate) fn unsettled(&self, scope: &Scope) -> Option<&DeploymentIdentity> { self.pending.iter().find(|(address, _)| scope.covers(address)).map(|(_, release)| release) }

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.releases.values().filter_map(|held| held.last()).max_by_key(|committed| committed.at).map(|committed| &committed.release) }

    pub(crate) fn release(&self, revision: Revision) -> Option<&DeploymentIdentity> {
        self.pending.values().chain(self.releases.values().flatten().map(|committed| &committed.release)).find(|held| held.revision == revision)
    }

    pub(crate) fn progress(&self, revision: Revision) -> Progress<'_> {
        let last = self.releases.values().filter_map(|held| held.last()).find(|last| last.release.revision == revision);
        let is_pending = || self.pending.values().any(|held| held.revision == revision);
        last.map_or_else(|| if is_pending() { Progress::Pending } else { Progress::Unstarted }, Progress::Applied)
    }

    pub(crate) fn resumed(&self, covered: &BTreeSet<Address>) -> Option<&DeploymentIdentity> {
        covered.iter().map(|holder| self.pending.get(holder)).all_equal_value().ok().flatten().or_else(|| self.applied())
    }

    pub(crate) fn released(&self) -> impl Iterator<Item = (&Address, &Request<Address>)> { self.released.iter().flat_map(|(app, released)| released.iter().map(move |request| (app, request))) }

    pub(crate) fn releasing(&self) -> impl Iterator<Item = &Request<Address>> {
        self.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::App(_), Segment::Release])).flat_map(|(_, record)| record.live())
    }

    pub(crate) fn running(&self) -> BTreeMap<Name, Uuid> {
        self.records.iter().filter_map(|(address, record)| if let [Segment::App(name), Segment::Release] = address.segments() { Some((name.clone(), record.basis()?)) } else { None }).collect()
    }

    pub(crate) fn runs_of(&self, app: &Name) -> BTreeMap<Address, String> {
        let owner = Address::from(Segment::App(app.clone()));
        self.last_runs.iter().filter(|(task, _)| owner.contains(task)).filter_map(|(task, run)| Some((task.clone(), run.container.clone()?))).collect()
    }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = Committed> + use<> {
        let committed = self.releases.iter().flat_map(|(holder, held)| held.iter().map(move |committed| (*holder == environment(), committed)));
        let committed =
            committed.sorted_by_key(|(is_whole, committed)| (committed.at, !is_whole)).dedup_by(|(_, one), (_, other)| (one.release.revision, one.at) == (other.release.revision, other.at));
        let running = committed.scan(BTreeMap::new(), |running, (is_whole, committed)| {
            let earlier = core::mem::take(running).into_iter().filter(|_| !is_whole);
            *running = earlier.chain(committed.apps.clone()).collect();
            Some(Committed { apps: running.clone(), basis: BTreeMap::new(), ..committed.clone() })
        });
        running.collect::<Vec<_>>().into_iter().rev().unique_by(|held| held.release.revision).collect::<Vec<_>>().into_iter()
    }

    pub(crate) fn earlier(&self) -> Option<Committed> {
        let running = self.running();
        self.history().find(|committed| committed.apps != running)
    }

    pub(crate) fn holders(&self) -> impl Iterator<Item = &Address> { self.pending.keys() }

    pub(crate) fn abandon_release(&mut self) { self.pending.clear(); }

    pub fn begin_release(&mut self, identity: &DeploymentIdentity, covered: &BTreeSet<Address>) -> Result<(), StateFailure> {
        let revision = identity.revision;
        let taken = self.pending.values().chain(self.releases.values().flatten().map(|committed| &committed.release)).any(|held| held.revision == revision && held != identity);
        (!taken).ok_or_else(|| StateFailure::conflict(&format_args!("release {revision}"), "belongs to another deployment"))?;
        self.pending.retain(|holder, _| !covered.contains(&environment()) && !covered.contains(holder));
        self.pending.extend(covered.iter().map(|holder| (holder.clone(), identity.clone())));
        Ok(())
    }

    pub fn commit_release(&mut self, covered: &BTreeSet<Address>) -> Result<DeploymentIdentity, StateFailure> {
        let pending = covered.iter().map(|holder| self.pending.remove(holder)).collect::<Option<Vec<_>>>();
        let identity = pending.and_then(|pending| pending.into_iter().all_equal_value().ok()).ok_or_else(|| StateFailure::conflict(&"the release", "requires a pending deployment"))?;
        let apps = self.running().into_iter().filter(|(app, _)| covers(covered, &Segment::App(app.clone()).into())).collect::<BTreeMap<_, _>>();
        let is_known = |last: &Committed| {
            last.release == identity && apps.iter().all(|(app, request)| last.apps.get(app) == Some(request)) && (!covered.contains(&environment()) || last.apps.len() == apps.len())
        };
        if self.history().next().is_none_or(|last| !is_known(&last)) {
            let committed = Committed { release: identity.clone(), at: Timestamp::now(), covers: apps.keys().cloned().collect(), apps, basis: self.parts_of(covered)? };
            covered.iter().for_each(|holder| {
                let held = self.releases.entry(holder.clone()).or_default();
                held.pop_if(|last| last.release == committed.release);
                held.iter_mut().for_each(|earlier| earlier.basis.clear());
                held.push(committed.clone());
            });
        }
        Ok(identity)
    }

    // --- [PARTS]

    fn split(self) -> BTreeMap<Address, Self> {
        let Self { records, hosts, volumes, services, declared, checkout, pending, releases, last_runs, release_key, released: _, moving: _ } = self;
        let volumes = volumes.into_iter().map(|(name, on)| (services.address(&name), Self { volumes: BTreeMap::from([(name, on)]), ..Self::default() })).collect::<Vec<_>>();
        let records = records.into_iter().map(|(address, held)| (address.clone(), Self { records: BTreeMap::from([(address, held)]), ..Self::default() }));
        let hosts = hosts.into_iter().map(|(name, key)| (Segment::Machine(name.clone()).into(), Self { hosts: BTreeMap::from([(name, key)]), ..Self::default() }));
        let services = services.instances.into_iter().map(|(name, held)| (held.address(&name), Self { services: record::Record { instances: BTreeMap::from([(name, held)]) }, ..Self::default() }));
        let pending = pending.into_iter().map(|(holder, held)| (holder.clone(), Self { pending: BTreeMap::from([(holder, held)]), ..Self::default() }));
        let releases = releases.into_iter().map(|(holder, held)| (holder.clone(), Self { releases: BTreeMap::from([(holder, held)]), ..Self::default() }));
        let last_runs = last_runs.into_iter().map(|(task, run)| (task.clone(), Self { last_runs: BTreeMap::from([(task, run)]), ..Self::default() }));
        let own = [(environment(), Self { declared, checkout, release_key, ..Self::default() })];
        records.chain(hosts).chain(volumes).chain(services).chain(pending).chain(releases).chain(last_runs).chain(own).fold(BTreeMap::new(), |mut parts, (address, part)| {
            parts.entry(address).or_insert_with(Self::default).join(part);
            parts
        })
    }

    fn join(&mut self, Self { records, hosts, volumes, services, declared, checkout, pending, releases, last_runs, release_key, released, moving }: Self) {
        self.records.extend(records);
        self.hosts.extend(hosts);
        self.volumes.extend(volumes);
        self.services.instances.extend(services.instances);
        self.declared = declared.or_else(|| self.declared.take());
        self.checkout = checkout.or_else(|| self.checkout.take());
        self.pending.extend(pending);
        self.releases.extend(releases);
        self.last_runs.extend(last_runs);
        self.release_key = release_key.or_else(|| self.release_key.take());
        self.released.extend(released);
        self.moving.extend(moving);
    }
}

pub(crate) fn sealed(key: &SecretString, inputs: &impl Serialize) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(key.expose_secret(), inputs)) }

pub(crate) fn differing<'held, K: Ord, V: PartialEq>(left: &'held BTreeMap<K, V>, right: &'held BTreeMap<K, V>) -> impl Iterator<Item = &'held K> {
    left.keys().chain(right.keys()).filter(move |key| left.get(*key) != right.get(*key))
}

pub(crate) fn environment() -> Address { Segment::Release.into() }

pub(crate) fn covered(apps: &BTreeSet<Id<{ Kind::App }>>) -> BTreeSet<Address> { if apps.is_empty() { BTreeSet::from([environment()]) } else { apps.iter().map(Address::from).collect() } }

pub(crate) fn covers(covered: &BTreeSet<Address>, address: &Address) -> bool { covered.contains(&environment()) || covered.iter().any(|holder| holder.contains(address)) }

pub(crate) fn claimed(address: &Address) -> Address {
    match address.segments() {
        [Segment::Machine(_) | Segment::Network(_) | Segment::Zone(_), ..] | [] => address.clone(),
        [root, ..] => root.clone().into(),
    }
}

pub(crate) fn is_released(address: &Address) -> bool { matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress]) }

pub(crate) fn object(held: &Recorded, origin: &Origin) -> Result<Outputs, serde_json::Error> { Outputs::default().with(OBJECT, held)?.with(ORIGIN, origin) }
