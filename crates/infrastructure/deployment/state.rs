use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::{EitherOrBoth, Itertools};
use jiff::{SignedDuration, Timestamp};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as, skip_serializing_none};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::assets::Asset;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::network::{INTERNET, Subnet, Vpc};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Route;
use zirbana_accounts::Recorded;
use zirbana_code_hosts::Commit;
use zirbana_docker::Project;
use zirbana_docker::projects::Observation;
use zirbana_placement::services::{NativeNames, reverse_proxy};
use zirbana_provisioning::execution::{ChangeError, Exposed, Outputs, Step};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use crate::application::task::TaskRun;
use crate::changes::{Protections, machine};
use crate::development::checkouts::Checkout;
use crate::disclosure::Disclose;
use crate::ownership::units;
use crate::storage::refused;
use crate::{DeploymentError, record};

// --- [MODULES] -------------------------------------------------------------------------

mod claims;

pub(crate) use claims::state_key;
pub use claims::{Claim, ClaimStore};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OBJECT: &str = "object";

const ORIGIN: &str = "origin";

pub(crate) const DEFAULT: &str = "default";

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
    pub restores: Option<Uuid>,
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
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::App }>>, _>")]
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
#[serde_with::apply(BTreeMap => #[serde(skip_serializing_if = "BTreeMap::is_empty")])]
#[skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Snapshot {
    pub records: BTreeMap<Address, Record<Address>>,
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    pub hosts: BTreeMap<Name, String>,
    #[serde(skip_serializing_if = "record::Volumes::is_empty")]
    pub volumes: record::Volumes,
    #[serde(skip_serializing_if = "record::Record::is_empty")]
    pub services: record::Record,
    pub declared: Option<Box<Environment>>,
    pub checkout: Option<Checkout>,
    pending: BTreeMap<Address, DeploymentIdentity>,
    releases: BTreeMap<Address, Arc<[Committed]>>,
    pub(crate) last_runs: BTreeMap<Address, TaskRun>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    release_key: Option<SecretString>,
    #[serde(skip)]
    released: BTreeMap<Address, Vec<Arc<Self>>>,
    #[serde(skip)]
    pub(crate) moving: BTreeMap<Address, Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Committed {
    fn without_basis(&self) -> Self { Self { basis: BTreeMap::new(), ..self.clone() } }
}

impl Disclose for Snapshot {
    fn disclosed(self) -> Self {
        let instances = self.services.instances.into_iter().map(|(name, held)| (name, record::Instance { secrets: BTreeMap::new(), shares: BTreeMap::new(), ..held }));
        let (services, records) = (record::Record { instances: instances.collect() }, self.records.disclosed());
        let releases = self.releases.into_iter().map(|(holder, held)| (holder, held.iter().map(Committed::without_basis).collect())).collect();
        Self { records, services, declared: self.declared.disclosed(), releases, release_key: None, ..self }
    }
}

impl Snapshot {
    // --- [RECORDS]

    #[must_use]
    pub fn record(&self, address: &Address) -> Option<&Record<Address>> { self.records.get(address) }

    pub(crate) fn home(&self, instance: &Name) -> Option<&Name> { self.volumes.home(&self.services.address(instance)) }

    pub(crate) fn stored(&self) -> impl Iterator<Item = (&Name, &Name)> { self.services.instances.keys().filter_map(|name| Some((name, self.home(name)?))) }

    pub(crate) fn owners(&self, volume: &str) -> Option<BTreeSet<Address>> {
        let owner = self.volumes.owner(volume)?;
        let server = self.services.instances.iter().find(|(name, held)| held.address(name) == *owner);
        let owners = server.iter().flat_map(|(_, held)| held.ownership.iter().flat_map(|held| held.shares.values())).cloned().collect::<BTreeSet<_>>();
        let whole = owners.is_empty().then(|| server.map_or_else(|| owner.clone(), |_| owner.child(Segment::Runtime)));
        Some(whole.into_iter().chain(owners).collect())
    }

    pub(crate) fn forget_gone(&mut self, observed: &Observation, is_forgotten: impl Fn(&record::MountPoint) -> bool) -> Vec<String> {
        let gone = self.volumes.lost(observed, is_forgotten).filter(|(_, loss, _)| *loss == record::Loss::Gone).map(|(point, ..)| point.clone()).collect::<BTreeSet<_>>();
        let forgotten = self.volumes.0.extract_if(.., |point, _| gone.contains(point)).map(|(point, held)| {
            let emptied = self.services.instances.iter_mut().filter(|(name, server)| server.address(name) == point.owner);
            emptied.for_each(|(_, server)| *server = record::Instance { ports: core::mem::take(&mut server.ports), ..record::Instance::default() });
            held.volume
        });
        forgotten.collect()
    }

    pub(crate) fn standing(&self) -> impl Iterator<Item = &Address> { self.records.iter().filter(|(_, record)| record.standing.is_some()).map(|(address, _)| address) }

    pub(crate) fn output<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, DeploymentError> {
        Ok(self.record(address).and_then(|record| record.outputs()?.values.get(name)).map(serde_path_to_error::deserialize).transpose()?)
    }

    pub fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> { self.output(address, OBJECT) }

    pub(crate) fn removable(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> {
        let left = |order: &Request<Address>| order.object().map_err(|fault| DeploymentError::from(ChangeError { address: address.clone(), request: Some(order.id), fault }));
        match self.held(address)? {
            None => Ok(self.record(address).and_then(|record| record.standing.as_ref()).map(left).transpose()?.flatten()),
            held => Ok(held),
        }
    }

    pub(crate) fn is_adopted(&self, address: &Address) -> Result<bool, DeploymentError> { Ok(matches!(self.output(address, ORIGIN)?, Some(Origin::Adopt(_)))) }

    pub(crate) fn is_default(&self, address: &Address) -> Result<bool, DeploymentError> { Ok(self.output(address, DEFAULT)?.unwrap_or_default()) }

    pub(crate) fn origin(&self, address: &Address, stated: &Origin) -> Result<Origin, DeploymentError> { Ok(sustained(self.output(address, ORIGIN)?, stated)) }

    pub(crate) fn is_borrowed(&self, address: &Address) -> bool { self.held(address).is_ok_and(|held| held.is_some_and(|held| held.owner.is_none())) }

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin) -> Result<Option<Recorded>, DeploymentError> {
        let Some(held) = self.held(address)? else { return Ok(None) };
        let stated = self.output::<Origin>(address, ORIGIN)?.unwrap_or_default();
        match (origin.id(), held.owner) {
            _ if *origin == stated => Ok(Some(held)),
            (None, owner) => Ok(owner.map(|_| held)),
            (_, None) => Ok(None),
            (Some(id), Some(_)) if [&held.identity.id, &held.identity.immutable].into_iter().any(|native| native.eq_ignore_ascii_case(id)) => Ok(matches!(origin, Origin::Adopt(_)).then_some(held)),
            (Some(id), Some(_)) => Err(refused(address, format!("holds {}, which this environment manages, where the declaration states {id}. Remove the recorded object first", held.identity.id))),
        }
    }

    pub(crate) fn native(&self) -> NativeNames {
        let NativeNames { instances, resources } = self.services.native();
        let named = self.records.iter().filter_map(|(address, record)| Some((address.clone(), record.standing.as_ref()?.work.get("name")?.as_str()?.to_owned())));
        NativeNames { instances, resources: resources.into_iter().chain(named).collect() }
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
            snapshots: with_kept(&current.snapshots, &prior.snapshots, |snapshot| held(Asset::Snapshot(snapshot))),
            addresses: with_kept(&current.addresses, &prior.addresses, |address| held(Asset::Address(address))),
            images: with_kept(&current.images, &prior.images, |image| held(Asset::Image(image))),
            routes: with_kept(&routes, &prior.routes, |route| is_published && routes.iter().all(|stated| (&stated.zone, &stated.edge) != (&route.zone, &route.edge))),
            zone: current.zone.clone().or_else(|| prior.zone.clone().filter(|zone| live(&zone.id().into()))),
            retire_machines: current.retire_machines.clone(),
            id: current.id.clone(),
            ..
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
        let instances = self.services.instances.keys().filter(|&name| awaited.contains(name) || is_kept(&self.services.address(name)));
        let units = instances.flat_map(|name| units(project, name));
        containers.chain(proxies).map(|name| project.container_name(name)).chain(units).collect()
    }

    pub(crate) fn vacate(&mut self, address: &Address, record: Record<Address>) {
        self.records.retain(|held, _| !address.contains(held));
        self.hosts.retain(|machine, _| *address != Segment::Machine(machine.clone()).into());
        let share = self.services.home(address).map(|(instance, share)| (instance.clone(), share.to_owned()));
        share.into_iter().for_each(|(instance, share)| self.services.instances.get_mut(&instance).into_iter().for_each(|held| held.release(&share)));
        let volume = record.removed().and_then(|outputs| outputs.values.get(VOLUME)?.as_str());
        let is_gone = |name: &Name, held: &record::Instance| match self.home(name) {
            Some(_) => volume == Some(name.as_ref()) && !held.is_shared(),
            None => *address == held.address(name).child(Segment::Runtime),
        };
        let gone = self.services.instances.iter().filter(|(name, held)| is_gone(name, held)).map(|(name, held)| (name.clone(), held.address(name))).collect::<BTreeMap<_, _>>();
        self.records.retain(|held, _| !gone.values().any(|instance| instance.contains(held)));
        self.volumes.0.retain(|point, _| gone.values().all(|instance| *instance != point.owner));
        self.services.instances.retain(|name, _| !gone.contains_key(name));
        self.records.insert(address.clone(), record);
    }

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
        self.records.retain(|address, record| record.open().is_some() || record.is_protected() || !is_workload(address) || is_declared(address) || services.stored_in(address).is_some());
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
        let needed = stated.chain(self.former(named).map(|held| Address::from(&held.id))).chain(self.volumes.0.keys().filter_map(|point| Some(machine(point.machine.as_ref()?, None)))).collect::<BTreeSet<_>>();
        let recorded = self.records.keys().filter(|address| address.kind() == Kind::Machine && self.is_borrowed(address)).cloned();
        let known = self.hosts.keys().map(|name| machine(name, None)).chain(recorded).unique();
        known.filter(move |address| !needed.contains(address) && (self.is_borrowed(address) || self.record(address).is_none_or(Record::is_vacant)))
    }

    pub(crate) fn prune(&mut self, is_settled: impl Fn(&Address) -> bool) {
        let retiring = self.declared.iter().flat_map(|declared| &declared.retire_machines).map(|request| Address::from(&request.machine)).collect::<BTreeSet<_>>();
        self.records.retain(|address, record| !record.is_vacant() || retiring.contains(address) || !is_settled(address));
    }

    // --- [FINGERPRINTS]

    pub fn basis(&self) -> Result<Fingerprint, StateFailure> { Ok(Fingerprint::of(self)?) }

    pub(crate) fn parts(&self, scope: &Scope) -> Result<BTreeMap<Address, Fingerprint>, StateFailure> {
        let parts = self.objects(|address| scope.covers(address)).into_iter().map(|(address, part)| Ok((address, Fingerprint::of(&part)?)));
        Ok(parts.collect::<Result<_, serde_json::Error>>()?)
    }

    pub(crate) fn parts_of(&self, covered: &BTreeSet<Address>) -> Result<BTreeMap<Address, Fingerprint>, StateFailure> {
        let parts = self.parts(&if covered.contains(&environment()) { Scope::everything() } else { Scope::write(covered) })?;
        Ok(parts.into_iter().filter(|(address, _)| address.kind() != Kind::Backup).collect())
    }

    pub(crate) fn key(&self) -> Option<SecretString> { self.release_key.clone() }

    pub(crate) fn fresh_key() -> SecretString { format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into() }

    pub(crate) fn keep_key(&mut self, key: &SecretString) { _ = self.release_key.get_or_insert_with(|| key.clone()); }

    pub fn fingerprint(&mut self, inputs: &impl Serialize) -> Result<Fingerprint, StateFailure> { Ok(sealed(self.release_key.get_or_insert_with(Self::fresh_key), inputs)?) }

    // --- [RELEASES]

    #[must_use]
    pub fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.values().max_by_key(|pending| pending.revision) }

    pub(crate) fn returning(&self) -> Option<(Uuid, BTreeSet<Address>)> {
        let (restores, newest) = self.pending.values().filter_map(|held| Some((held.restores?, held))).max_by_key(|(_, held)| held.revision)?;
        Some((restores, self.pending.iter().filter(|(_, held)| *held == newest).map(|(holder, _)| holder.clone()).collect()))
    }

    pub(crate) fn unsettled(&self, scope: &Scope) -> Option<&DeploymentIdentity> { self.pending.iter().find(|(address, _)| scope.covers(address)).map(|(_, release)| release) }

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.releases.values().filter_map(|held| held.last()).max_by_key(|committed| committed.at).map(|committed| &committed.release) }

    pub(crate) fn release(&self, revision: Revision) -> Option<&DeploymentIdentity> {
        self.pending.values().chain(self.releases.values().flat_map(|held| held.iter()).map(|committed| &committed.release)).find(|held| held.revision == revision)
    }

    pub(crate) fn progress(&self, revision: Revision) -> Progress<'_> {
        let last = self.releases.values().filter_map(|held| held.last()).find(|last| last.release.revision == revision);
        let is_pending = || self.pending.values().any(|held| held.revision == revision);
        last.map_or_else(|| if is_pending() { Progress::Pending } else { Progress::Unstarted }, Progress::Applied)
    }

    pub(crate) fn resumed(&self, covered: &BTreeSet<Address>) -> Option<&DeploymentIdentity> {
        covered.iter().map(|holder| self.pending.get(holder)).all_equal_value().ok().flatten().or_else(|| self.applied())
    }

    pub(crate) fn released(&self) -> impl Iterator<Item = (&Address, &Request<Address>)> {
        self.released.iter().flat_map(|(app, parts)| parts.iter().flat_map(|part| part.records.values()).filter_map(|record| record.standing.as_ref()).map(move |request| (app, request)))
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
        let running = committed.sorted_by_key(|(holder, committed)| (committed.at, **holder != environment())).scan(BTreeMap::<&Name, &Uuid>::new(), |running, (holder, committed)| {
            running.retain(|_, _| *holder != environment());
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
            *is_replaced = if is_forgotten { *is_replaced } else { **holder == environment() };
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

    pub(crate) fn abandon_release(&mut self) { self.pending.clear(); }

    pub fn begin_release(&mut self, identity: &DeploymentIdentity, covered: &BTreeSet<Address>) -> Result<(), StateFailure> {
        let revision = identity.revision;
        let taken = self.pending.values().chain(self.releases.values().flat_map(|held| held.iter()).map(|committed| &committed.release)).any(|held| held.revision == revision && held != identity);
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
        let last = self.history().next();
        if !last.as_ref().is_some_and(is_known) {
            let (now, following) = (Timestamp::now(), last.and_then(|last| last.at.checked_add(SignedDuration::from_nanos(1)).ok()));
            let committed =
                Committed { release: identity.clone(), at: following.map_or(now, |following| following.max(now)), covers: apps.keys().cloned().collect(), apps, basis: self.parts_of(covered)? };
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
        let instances = differing(&base.services.instances, &self.services.instances, |one, other| serde_json::to_vec(one).is_ok_and(|one| serde_json::to_vec(other).is_ok_and(|other| one == other)));
        let services = instances.flat_map(|name| [base, self].map(|held| held.services.address(name))).chain(differing(&base.volumes.0, &self.volumes.0, PartialEq::eq).map(|point| point.owner.clone()));
        let hosts = differing(&base.hosts, &self.hosts, PartialEq::eq).map(|name| Address::from(Segment::Machine(name.clone())));
        let releases = differing(&base.pending, &self.pending, PartialEq::eq).chain(differing(&base.releases, &self.releases, PartialEq::eq));
        let [held, next] = [base, self].map(|held| (&held.declared, &held.checkout, held.release_key.as_ref().map(ExposeSecret::expose_secret)));
        let records = differing(&base.records, &self.records, PartialEq::eq).chain(differing(&base.last_runs, &self.last_runs, PartialEq::eq));
        let records = records.chain(releases).cloned();
        records.chain(hosts).chain(services).chain((held != next).then(environment)).collect()
    }

    fn objects(&self, is_included: impl Fn(&Address) -> bool) -> BTreeMap<Address, Self> {
        let records = entries(&self.records, &is_included, |address, _| address.clone(), |records| Self { records, ..Self::default() });
        let hosts = entries(&self.hosts, &is_included, |name, _| Segment::Machine(name.clone()).into(), |hosts| Self { hosts, ..Self::default() });
        let volumes = entries(&self.volumes.0, &is_included, |point, _| point.owner.clone(), |volumes| Self { volumes: record::Volumes(volumes), ..Self::default() });
        let services = entries(&self.services.instances, &is_included, |name, held| held.address(name), |instances| Self { services: record::Record { instances }, ..Self::default() });
        let last_runs = entries(&self.last_runs, &is_included, |task, _| task.clone(), |last_runs| Self { last_runs, ..Self::default() });
        records.chain(hosts).chain(volumes).chain(services).chain(last_runs).fold(BTreeMap::new(), placed)
    }

    fn split(&self, is_included: impl Fn(&Address) -> bool) -> BTreeMap<Address, Self> {
        let pending = entries(&self.pending, &is_included, |holder, _| holder.clone(), |pending| Self { pending, ..Self::default() });
        let releases = entries(&self.releases, &is_included, |holder, _| holder.clone(), |releases| Self { releases, ..Self::default() });
        let is_stated = self.declared.is_some() || self.checkout.is_some() || self.release_key.is_some();
        let own = is_stated.then(|| (environment(), Self { declared: self.declared.clone(), checkout: self.checkout.clone(), release_key: self.release_key.clone(), ..Self::default() }));
        pending.chain(releases).chain(own.filter(|(address, _)| is_included(address))).fold(self.objects(&is_included), placed)
    }

    fn join(&mut self, Self { records, hosts, volumes, services, declared, checkout, pending, releases, last_runs, release_key, released: _, moving: _ }: Self) {
        self.records.extend(records);
        self.hosts.extend(hosts);
        self.volumes.0.extend(volumes.0);
        self.services.instances.extend(services.instances);
        self.declared = declared.or_else(|| self.declared.take());
        self.checkout = checkout.or_else(|| self.checkout.take());
        self.pending.extend(pending);
        self.releases.extend(releases);
        self.last_runs.extend(last_runs);
        self.release_key = release_key.or_else(|| self.release_key.take());
    }
}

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

pub(crate) fn differing<'held, K: Ord, V>(base: &'held BTreeMap<K, V>, next: &'held BTreeMap<K, V>, is_same: impl Fn(&V, &V) -> bool) -> impl Iterator<Item = &'held K> {
    base.iter().merge_join_by(next, |(one, _), (other, _)| one.cmp(other)).filter_map(move |pair| match pair {
        EitherOrBoth::Both((_, held), (_, stated)) if is_same(held, stated) => None,
        EitherOrBoth::Both((key, _), _) | EitherOrBoth::Left((key, _)) | EitherOrBoth::Right((key, _)) => Some(key),
    })
}

fn with_kept<T: Clone>(current: &[T], prior: &[T], is_kept: impl Fn(&T) -> bool) -> Vec<T> { current.iter().chain(prior.iter().filter(|held| is_kept(held))).cloned().collect() }

pub(crate) fn sealed(key: &SecretString, inputs: &impl Serialize) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(key.expose_secret(), inputs)) }

pub(crate) fn environment() -> Address { Segment::Release.into() }

pub(crate) fn covered(apps: &BTreeSet<Id<{ Kind::App }>>) -> BTreeSet<Address> { if apps.is_empty() { BTreeSet::from([environment()]) } else { apps.iter().map(Address::from).collect() } }

pub(crate) fn covers(covered: &BTreeSet<Address>, address: &Address) -> bool { covered.contains(&environment()) || covered.iter().any(|holder| holder.contains(address)) }

pub(crate) fn claimed(address: &Address) -> Address {
    match address.root() {
        Segment::Machine(_) | Segment::Network(_) | Segment::Zone(_) => address.clone(),
        root => root.clone().into(),
    }
}

pub(crate) fn is_released(address: &Address) -> bool { matches!(address.segments(), [Segment::App(_), Segment::Release] | [Segment::Container(_), Segment::Ingress]) }

pub(crate) fn earlier<T: DeserializeOwned, E>(step: &Step<'_, Address, E>, name: &str) -> Result<Option<T>, DeploymentError> {
    Ok(step.standing().and_then(|outputs| outputs.values.get(name)).map(serde_path_to_error::deserialize).transpose()?)
}

pub(crate) fn object<E>(step: &Step<'_, Address, E>, held: &Recorded, stated: &Origin) -> Result<Outputs, DeploymentError> {
    Ok(Outputs::default().with(OBJECT, held)?.with(ORIGIN, &sustained(earlier(step, ORIGIN)?, stated))?)
}

fn sustained(recorded: Option<Origin>, stated: &Origin) -> Origin { recorded.filter(|origin| *stated == Origin::Create && matches!(origin, Origin::Adopt(_))).unwrap_or_else(|| stated.clone()) }
