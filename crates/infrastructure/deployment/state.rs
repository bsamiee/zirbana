use core::iter;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, FormerAddress, Id, Kind, Origin, RecordedName, Renames, Segment};
use zirbana::values::View;
use zirbana_accounts::{ObjectReference, Provider};
use zirbana_certificates::Trust;
use zirbana_docker::projects;
use zirbana_placement::PlanError;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Delivery, Hosting, Instance, NativeNames, reverse_proxy};
use zirbana_provisioning::outputs::Secret;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::exchange::Grant;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Scope, StateFailure};

use self::archives::FormerStore;
use self::availability::Condition;
use self::checkouts::Checkout;
use self::grants::Backends;
use self::partitions::{Partitioned, partitioned};
use self::plans::SavedPlan;
use self::record::MemberRecord;
use self::replicas::Replicas;
use self::replication::Replication;
use self::volumes::{VolumeEntry, VolumeKey, Volumes};
use self::work::certificates::RenewalSchedule;
use self::work::databases::{Maintenance, Message, Share};
use self::work::machines::InstalledRules;
use self::work::routes::{Entrance, Publication};
use self::work::servers::Disposal;
use self::work::steps::StepKind;
use self::work::workloads::TaskRun;
use self::work::{Infrastructure, Receipt, Work, sustained};
use crate::DeploymentError;
use crate::changes::Protections;
use crate::errors::refused;
use crate::machines::connections::ManagedKey;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod archives;
pub mod availability;
pub mod checkouts;
mod claims;
mod consumers;
pub(crate) mod controllers;
pub mod copies;
pub(crate) mod generations;
pub(crate) mod grants;
mod identities;
pub(crate) mod invocations;
pub mod logins;
mod partitions;
pub(crate) mod paths;
pub mod plans;
pub mod record;
pub mod release;
mod releases;
pub(crate) mod renames;
pub mod replicas;
pub mod replication;
pub mod retention;
pub mod volumes;
pub mod work;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEWS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Basis {
    pub(crate) scope: Scope,
    pub(crate) parts: BTreeMap<Address, Fingerprint>,
    pub(crate) moves: BTreeMap<Address, Address>,
}

impl Basis {
    pub(crate) fn of(state: &Snapshot, scope: Scope) -> Result<Self, StateFailure> {
        let mut reviewed = state.reviewed();
        for open in reviewed.records.values_mut().filter_map(Record::open_mut).filter(|open| matches!(open.work, Work::Release(_))) {
            open.receipt = None;
            open.state.try_as_open_mut().into_iter().for_each(|open| open.waiting = None);
        }
        let parts = reviewed.split(|address| scope.covers(address)).into_iter().map(|(address, part)| Ok((address, Fingerprint::of(&part)?)));
        let parts = parts.collect::<Result<_, serde_json::Error>>()?;
        Ok(Self { scope, parts, moves: state.moving.clone() })
    }

    pub(crate) fn changed<'basis>(&'basis self, current: &'basis Self) -> impl Iterator<Item = &'basis Address> { differing(&self.parts, &current.parts) }

    pub(crate) fn require(&self, state: &Snapshot, environment: &Name) -> Result<(), StateFailure> {
        let current = Self::of(state, self.scope.clone())?;
        let changed = state.unreviewed_move(&self.moves).or_else(|| self.changed(&current).next());
        changed.map_or(Ok(()), |address| Err(StateFailure::Changed { partition: environment.to_string(), address: address.to_string() }))
    }
}

// --- [SNAPSHOTS]

#[partitioned]
#[serde_with::apply(BTreeMap => #[serde(skip_serializing_if = "BTreeMap::is_empty")])]
#[skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Snapshot {
    #[part(Reviewed, hidden)]
    pub records: BTreeMap<Address, Record<Infrastructure>>,
    #[part(Reviewed => shown)]
    pub hosts: BTreeMap<Id<{ Kind::Machine }>, String>,
    #[part(Reviewed, hidden)]
    pub(crate) ssh_keys: BTreeMap<Id<{ Kind::Machine }>, ManagedKey>,
    #[part(Reviewed => shown)]
    #[serde(skip_serializing_if = "Volumes::is_empty")]
    pub volumes: Volumes,
    #[part(Reviewed => shown)]
    pub(crate) archive_owners: BTreeMap<Address, FormerAddress>,
    #[part(Recorded => shown)]
    pub(crate) former_stores: BTreeMap<Fingerprint, FormerStore>,
    #[part(Recorded, hidden)]
    pub(crate) grants: BTreeMap<Address, Grant<Backends>>,
    #[part(Recorded, hidden)]
    pub waiting: BTreeMap<Address, release::WaitingVersion>,
    #[part(Recorded, hidden)]
    pub yielding: BTreeMap<Address, BTreeSet<Address>>,
    #[part(Recorded, hidden)]
    pub(crate) paths: BTreeMap<Address, paths::CallerPaths>,
    #[part(Recorded, hidden)]
    pub(crate) firewalls: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, InstalledRules>>,
    #[part(Reviewed => disclosed)]
    #[serde(skip_serializing_if = "record::Record::is_empty")]
    pub services: record::Record,
    #[part(Recorded => shown)]
    pub declared: Option<Box<Environment>>,
    #[part(Recorded => shown)]
    pub checkout: Option<Checkout>,
    #[part(Recorded => shown)]
    pub copy: Option<copies::DataCopy>,
    #[part(Recorded => shown)]
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub awaited: BTreeSet<Address>,
    #[part(Reviewed => shown)]
    pub(crate) rollback_hold: Option<Uuid>,
    #[part(Reviewed => shown)]
    #[schemars(with = "Option<String>")]
    stopped: Option<Timestamp>,
    #[part(Recorded => disclosed)]
    #[serde(skip_serializing_if = "Releases::is_empty")]
    pub releases: Releases,
    #[part(Recorded, hidden)]
    former: BTreeMap<Address, Arc<Request<Infrastructure>>>,
    #[part(Recorded, hidden)]
    without_jobs: BTreeMap<Address, BTreeSet<Uuid>>,
    #[part(Recorded => shown)]
    changed_by: BTreeMap<Address, Fingerprint>,
    #[part(Reviewed => shown)]
    pub(crate) last_runs: BTreeMap<Address, TaskRun>,
    #[part(Operating, hidden)]
    pub operations: BTreeMap<Address, Record<Infrastructure>>,
    #[part(Operating => shown)]
    pub writers: BTreeMap<Address, Replication>,
    #[part(Operating => shown)]
    pub conditions: BTreeMap<Id<{ Kind::Machine }>, Condition>,
    #[part(Operating, hidden)]
    pub renewals: BTreeMap<Address, RenewalSchedule>,
    #[part(Operating => shown)]
    pub maintenance: BTreeMap<Address, Maintenance>,
    #[part(Operating => shown)]
    pub replicas: BTreeMap<Address, Replicas>,
    #[part(Operating => disclosed)]
    pub entrances: BTreeMap<Address, Entrance>,
    #[part(Operating, hidden)]
    pub publications: BTreeMap<Address, Publication>,
    #[part(Operating => shown)]
    #[schemars(with = "BTreeMap<Address, String>")]
    pub draining: BTreeMap<Address, Timestamp>,
    #[part(Operating => shown)]
    pub plans: BTreeMap<Address, SavedPlan>,
    #[part(Recorded, hidden)]
    pub(crate) trust: Option<Trust>,
    #[part(Recorded, hidden)]
    workload_renames: Option<claims::WorkloadRenames>,
    #[part(Reviewed, hidden)]
    release_key: Option<Secret>,
    #[serde(skip)]
    pub(crate) moving: BTreeMap<Address, Address>,
    #[serde(skip)]
    pub(crate) journal: Vec<Renames>,
}

impl Snapshot {
    // --- [RECORDS]

    pub(crate) fn from_storage(services: record::Record) -> Self { Self { services, ..Self::default() } }

    pub fn record(&self, address: &Address) -> Option<&Record<Infrastructure>> { if is_operating(address) { self.operations.get(&address.subject()) } else { self.records.get(address) } }

    pub(crate) fn all_records(&self) -> impl Iterator<Item = (Address, &Record<Infrastructure>)> {
        let operations = self.operations.iter().map(|(subject, record)| (subject.operation(), record));
        self.records.iter().map(|(address, record)| (address.clone(), record)).chain(operations)
    }

    pub(crate) fn live(&self) -> impl Iterator<Item = (&Address, &Request<Infrastructure>)> { self.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request))) }

    pub(crate) fn occupied(&self) -> impl Iterator<Item = &Address> { self.records.iter().filter(|(_, record)| !record.is_vacant()).map(|(address, _)| address) }

    pub(crate) fn is_vacant(&self, address: &Address) -> bool { self.record(address).is_none_or(Record::is_vacant) }

    pub(crate) fn current(&self, address: &Address) -> Option<&Request<Infrastructure>> { self.record(address)?.current.as_ref() }

    pub(crate) fn open(&self, address: &Address) -> Option<&Request<Infrastructure>> { self.record(address)?.open() }

    pub(crate) fn work(&self, address: &Address) -> Option<&Work> { self.current(address).map(|request| &request.work) }

    pub fn condition(&self, machine: &Name) -> &Condition {
        self.conditions.get(machine).unwrap_or(const { &Condition { fences: BTreeMap::new(), awaiting: BTreeMap::new(), updated: None, idle_since: None } })
    }

    pub(crate) fn native(&self) -> NativeNames {
        let mut names = self.services.native();
        let shares = self.works::<Share>().map(|(owner, share)| (owner, &share.native_name));
        let messages = self.works::<Message>().map(|(owner, message)| (owner, &message.name));
        let bound = self.works::<Share>().flat_map(|(_, share)| share.kind.messages()).map(|binding| &binding.delivery);
        let senders = bound.chain(self.works::<Message>().map(|(_, message)| &message.delivery)).flat_map(Delivery::senders).map(|(owner, sender)| (owner, &sender.role));
        names.resources.extend(shares.chain(messages).chain(senders).map(|(owner, name)| (owner.clone(), name.clone())));
        let lending = self.services.instances.iter().filter(|(name, _)| self.leases_on(name).next().is_some());
        names.retained.extend(lending.filter_map(|(name, held)| Some((name.0.clone(), held.ownership.as_deref()?.category))));
        names
    }

    pub(crate) fn intent(&self, view: &View<'_>) -> Result<Intent, DeploymentError> {
        Intent::named(view, &self.native()).map_err(|refusals| DeploymentError::from(refusals).within(Some(view.environment.id.name())))
    }

    pub(crate) fn service_volumes<'state>(&'state self, instance: &Name) -> impl Iterator<Item = VolumeEntry<'state>> + use<'state> {
        self.services.instances.get_key_value(instance).into_iter().flat_map(move |(name, held)| {
            let anonymous = self.volumes.mounted_by(held.address(name)).map(|(_, volume)| volume);
            held.volumes().filter_map(|volume| self.volumes.find(volume)).chain(anonymous)
        })
    }

    pub(crate) fn loses_data<'state>(&'state self, instance: &Name, is_lost: impl FnMut(VolumeEntry<'state>) -> bool) -> bool {
        let mut volumes = self.service_volumes(instance).peekable();
        volumes.peek().is_some() && volumes.all(is_lost)
    }

    pub(crate) fn stored(&self) -> impl Iterator<Item = (&Name, &Name)> {
        self.services.instances.keys().flat_map(|name| self.service_volumes(name).filter_map(VolumeEntry::machine).map(move |machine| (&name.0, machine)))
    }

    pub(crate) fn service_copies(&self) -> impl Iterator<Item = (Address, &Name, &Name)> {
        let replicated = self.services.instances.keys().filter(|name| self.service_volumes(name).nth(1).is_some());
        replicated.flat_map(move |name| self.service_volumes(name).filter_map(VolumeEntry::machine).map(move |on| (self.services.address(name).child(Segment::Machine(on.clone())), &name.0, on)))
    }

    // --- [SERVERS]

    pub(crate) fn replication(&self, instance: &Name) -> Option<&Replication> {
        let (name, held) = self.services.instances.get_key_value(instance)?;
        let system = held.cluster()?.system?;
        self.writers.get(&held.address(name)).filter(|replication| replication.system == system)
    }

    pub(crate) fn writer(&self, instance: &Name) -> Result<MemberRecord<'_>, PlanError> {
        self.replication(instance).map_or_else(|| self.services.only(instance), |held| self.services.member(instance, Some(held.writer.name())))
    }

    pub(crate) fn writing_machine(&self, instance: &Name) -> Option<&Id<{ Kind::Machine }>> { self.writer(instance).ok()?.machine }

    pub(crate) fn writes_on(&self, instance: &Name, machine: Option<&Name>) -> bool { self.writer(instance).is_ok_and(|server| server.machine.map(Id::name) == machine) }

    pub(crate) fn writer_of<'state>(&'state self, instance: &'state Instance<Hosting>) -> Option<&'state Id<{ Kind::Machine }>> {
        let is_placed = |machine: &&Id<{ Kind::Machine }>| instance.hosting.runs_on(machine.name());
        let mut placed = self.services.members(instance.name()).filter_map(|server| server.machine).filter(is_placed).peekable();
        match self.replication(instance.name()).filter(|_| placed.peek().is_some()) {
            Some(held) => Some(&held.writer).filter(is_placed),
            None => placed.exactly_one().ok().or_else(|| instance.hosting.machines().next()),
        }
    }

    pub(crate) fn member_volume(&self, server: MemberRecord<'_>) -> Option<VolumeEntry<'_>> {
        match &server.member.volume {
            Some(source) => self.volumes.find(&source.volume),
            None => self.volumes.mounted_by(server.instance.address(server.name)).map(|(_, volume)| volume).find(|volume| volume.machine() == server.machine.map(Id::name)),
        }
    }

    pub(crate) fn forget_memberships(&mut self, name: &Name, has_ended: impl Fn(Uuid) -> bool) {
        self.records.retain(|address, _| !matches!(StepKind::of(address), Some(StepKind::Membership(machine, mesh)) if machine == name && has_ended(*mesh)));
    }

    pub(crate) fn forget_mounts(&mut self, name: &Name) {
        let is_mount = |address: &Address| matches!(StepKind::of(address), Some(StepKind::Mount(_, on) | StepKind::MountRelease(_, on) | StepKind::VolumeMount(_, on)) if on == name);
        self.records.retain(|address, _| !is_mount(address));
    }

    pub(crate) fn files_on(&self, name: &Name) -> impl Iterator<Item = &Address> {
        let is_here = move |(address, record): &(&Address, &Record<Infrastructure>)| match StepKind::of(address) {
            Some(StepKind::Mount(_, on) | StepKind::MountRelease(_, on) | StepKind::VolumeMount(_, on)) => on == name,
            Some(StepKind::SharedFilesystem(_)) => record.current.as_ref().is_some_and(|request| matches!(&request.work, Work::Export(export) if export.on.name() == name)),
            _ => false,
        };
        self.records.iter().filter(is_here).map(|(address, _)| address)
    }

    pub(crate) fn forget_machine(&mut self, name: &Name) {
        self.services.instances.iter_mut().for_each(|(server, held)| {
            let holds_data = self.volumes.mounted_by(held.address(server)).any(|(point, _)| point.replica.machine() == Some(name));
            held.members.retain(|location, member| holds_data || member.volume.is_some() || location.machine().is_none_or(|machine| machine.name() != name));
            held.poolers.retain(|location, _| location.machine().is_none_or(|machine| machine.name() != name));
        });
        self.hosts.remove(name);
        self.ssh_keys.remove(name);
        self.firewalls.remove(&Address::from(StepKind::Runtime(name)));
        self.forget_memberships(name, |_| true);
        let files = self.files_on(name).cloned().collect::<BTreeSet<_>>();
        self.records.retain(|address, _| !files.contains(address));
        self.paths.retain(|caller, _| caller.root().try_as_machine_ref() != Some(name));
        self.volumes.retain(|volume| volume.id().is_some() || volume.machine() != Some(name) || self.services.server(&volume.owner()).is_some());
        self.volumes.leave(name);
    }

    pub(crate) fn forget_operated(&mut self, name: &Name) {
        let machine = Address::from(Segment::Machine(name.clone()));
        self.entrances.retain(|entrance, _| !machine.contains(entrance));
        let awaiting = self.conditions.remove_entry(name).map(|(held, condition)| (held, condition.awaiting)).filter(|(_, awaiting)| !awaiting.is_empty());
        self.conditions.extend(awaiting.map(|(held, awaiting)| (held, Condition { awaiting, ..Condition::default() })));
        self.operations.retain(|subject, _| !machine.contains(subject));
    }

    pub(crate) fn forget_gone(&mut self, observed: &projects::Observation, is_forgotten: impl Fn(&release::Replica) -> bool) -> Vec<String> {
        let is_gone = |key: &VolumeKey| key.try_as_image_ref().is_some_and(|point| is_forgotten(&point.replica));
        let gone = self.volumes.stored.extract_if(.., |key, held| is_gone(key) && observed.lacks_volume(&held.volume)).collect::<Vec<_>>();
        self.services.instances.iter_mut().for_each(|(name, server)| {
            let address = server.address(name);
            let emptied = gone.iter().filter(|(key, _)| Address::from(key) == address).map(|(key, stored)| VolumeEntry { key, stored }.machine()).collect::<BTreeSet<_>>();
            server.members.iter_mut().filter(|(location, _)| emptied.contains(&location.machine().map(Id::name))).for_each(|(_, member)| member.forget_data());
            if !emptied.is_empty() && self.volumes.mounted_by(&address).next().is_none() {
                server.poolers.values_mut().for_each(|pooler| pooler.container = None);
                *server = record::Instance { members: core::mem::take(&mut server.members), poolers: core::mem::take(&mut server.poolers), ..record::Instance::default() };
            }
        });
        gone.into_iter().filter(|(_, held)| held.created().is_some()).map(|(_, held)| held.volume).collect()
    }

    pub(crate) fn resources(&self) -> impl Iterator<Item = &Address> { self.records.iter().filter(|(_, record)| record.current.is_some()).map(|(address, _)| address) }

    // --- [OBJECTS]

    pub fn object(&self, address: &Address) -> Option<&ObjectReference> { self.supplied(address).map(|(object, _)| object) }

    pub(crate) fn removable(&self, address: &Address) -> Option<&ObjectReference> { self.object(address).or_else(|| self.lone_order(address)?.object()) }

    pub(crate) fn lone_order(&self, address: &Address) -> Option<&Request<Infrastructure>> {
        let record = self.record(address).filter(|record| record.current.is_none())?;
        if let [order] = record.abandoned.as_slice() { Some(order) } else { None }
    }

    pub(crate) fn origin(&self, address: &Address, stated: &Origin) -> Origin { sustained(self.supplied(address).map(|(_, origin)| origin), stated).clone() }

    pub(crate) fn is_new(&self, address: &Address, stated: &Origin) -> bool { *stated == Origin::Create && self.is_vacant(address) }

    pub(crate) fn is_adopted(&self, address: &Address) -> bool { matches!(self.supplied(address), Some((_, Origin::Adopt { .. }))) }

    pub(crate) fn is_borrowed(&self, address: &Address) -> bool { self.object(address).is_some_and(|object| object.owner.is_none()) }

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<ObjectReference>, DeploymentError> {
        let Some((object, recorded)) = self.supplied(address) else { return Ok(None) };
        let matches_provider = object.scope.as_ref().zip(provider).is_none_or(|(scope, provider)| scope.provider == provider.name());
        match (matches_provider, origin.id(), object.owner) {
            (false, _, Some(_)) => Err(refused(address, format!("holds {}, which this environment manages at another provider. Remove the recorded object first", object.identity.id))),
            (false, _, None) => Ok(None),
            _ if origin == recorded => Ok(Some(object.clone())),
            (_, None, owner) => Ok(owner.map(|_| object.clone())),
            (_, _, None) => Ok(None),
            (_, Some(id), Some(_)) if object.identity.has_id(id) => Ok(matches!(origin, Origin::Adopt { .. }).then(|| object.clone())),
            (_, Some(id), Some(_)) =>
                Err(refused(address, format!("holds {}, which this environment manages, where the declaration states {id}. Remove the recorded object first", object.identity.id))),
        }
    }

    fn supplied(&self, address: &Address) -> Option<(&ObjectReference, &Origin)> { self.record(address)?.outputs()?.values.supplied() }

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
        fronted.map(|name| reverse_proxy(self.writing_machine(name).map(Id::name), |engine| engine).name).collect()
    }

    pub(crate) fn require_idle(&self, environment: &Name, own: Option<&Address>) -> Result<(), DeploymentError> {
        let open = self.all_records().filter(|(address, _)| own != Some(address)).find_map(|(address, record)| {
            let (request, receipt) = record.open().and_then(|request| Some((request, request.receipt.as_ref()?)))?;
            Some((address, request.at, receipt.stage(), receipt.exclusion(environment)?))
        });
        open.map_or(Ok(()), |(address, since, stage, exclusion)| Err(refused(&address, format!("is open since {since}, in its stage `{stage}`, and nothing else starts before it ends. {exclusion}"))))
    }

    // --- [SETTLEMENT]

    pub(crate) fn settle(&mut self, address: &Address, record: Record<Infrastructure>) {
        if let Some(effect) = self.effect(address, &record) {
            effect(self);
        }
        *self.entry(address).or_default() = record;
    }

    fn effect<'record>(&self, address: &'record Address, record: &'record Record<Infrastructure>) -> Option<Box<dyn FnOnce(&mut Self) + 'record>> {
        let request = record.last()?;
        let position = |request: &Request<Infrastructure>| (request.id, request.receipt.as_ref().map(Receipt::stage), (!request.is_open()).then(|| request.outputs().is_some()));
        let is_entered = self.record(address).into_iter().flat_map(Record::requests).all(|known| position(known) != position(request));
        match record.removed() {
            _ if !is_entered => None,
            Some(removed) => Some(Box::new(move |state| state.vacate(address, removed))),
            None => request.receipt.as_ref()?.effect(address, request),
        }
    }

    fn vacate(&mut self, address: &Address, removed: &Request<Infrastructure>) {
        if let [.., Segment::Order(order)] = address.segments() {
            address.parent().into_iter().for_each(|parent| self.forget_order(&parent, *order));
            return;
        }
        let kind = StepKind::of(address);
        if let Some(StepKind::Member(server, on)) = kind {
            let instance = Address::from(StepKind::Server(server));
            self.volumes.retain(|volume| volume.owner() != instance || volume.machine() != Some(on));
            let server = self.services.instances.iter_mut().find(|(name, held)| held.address(name) == instance);
            server.into_iter().for_each(|(_, held)| held.members.retain(|location, _| location.machine().map(Id::name) != Some(on)));
            return;
        }
        let data = self.volumes.selected(address).flat_map(|volume| self.services.occupants(volume.name())).collect::<BTreeSet<_>>();
        if let Some(StepKind::Machine(name)) = kind {
            self.forget_machine(name);
        }
        if let Ok(cluster) = Id::try_from(address) {
            self.forget_cluster(&cluster);
        }
        let share = self.services.home(address).map(|(instance, share)| (instance.clone(), share.to_owned()));
        share.into_iter().for_each(|(instance, share)| self.services.instances.get_mut(&instance).into_iter().for_each(|held| held.release(&share)));
        let disposed = removed.outputs_of::<Disposal>();
        let is_gone = |name: &RecordedName, held: &record::Instance| {
            data.contains(&held.address(name))
                || match self.service_volumes(name).find_map(VolumeEntry::machine) {
                    Some(_) => held.volumes().next().is_none() && disposed == Some(name) && !held.is_shared(),
                    None => *address == held.address(name).child(Segment::Runtime),
                }
        };
        let gone = self.services.instances.iter().filter(|(name, held)| is_gone(name, held)).map(|(name, held)| (name.clone(), held.address(name))).collect::<BTreeMap<_, _>>();
        let owners = iter::once(address).chain(&data).chain(gone.values());
        self.records.retain(|held, part| !part.abandoned.is_empty() || matches!(held.kind(), Kind::Backup | Kind::Order) || !owners.clone().any(|owner| owner.contains(held)));
        self.volumes.retain(|volume| !volume.is_selected(address) && gone.values().all(|instance| *instance != volume.owner()));
        self.forget_grants(|object| owners.clone().any(|owner| owner.contains(object)), |instance| gone.contains_key(instance));
        self.services.instances.retain(|name, _| !gone.contains_key(name));
    }

    // --- [REMOVAL]

    pub(crate) fn forget_operations(&mut self) { *self = core::mem::take(self).only(|address| !is_operating(address)); }

    pub(crate) fn forget_order(&mut self, owner: &Address, order: Uuid) {
        let Entry::Occupied(mut held) = self.entry(owner) else { return };
        held.get_mut().abandoned.retain(|request| request.id != order);
        if held.get().requests().next().is_none() {
            held.remove();
        }
    }

    pub(crate) fn is_unanswered(&self, address: &Address) -> bool { matches!(StepKind::of(address), Some(StepKind::Route(host)) if !self.leads(host) && !self.names().any(|(named, _)| named == host)) }

    pub(crate) fn forget(&mut self, is_declared: impl Fn(&Address) -> bool) {
        let proxies = self.proxies(|address| self.protection(address).is_some());
        let is_kept = |(name, held): &(&RecordedName, &record::Instance)| {
            let address = held.address(name);
            held.keeps_data() || proxies.contains::<Name>(name) || is_declared(&address) || self.protection(&address).is_some()
        };
        let kept = self.services.instances.iter().filter(is_kept).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
        self.services.instances.retain(|name, _| kept.contains(name));
        let is_workload = |address: &Address| matches!(Kind::from(address.root()), Kind::App | Kind::Bucket | Kind::Container | Kind::Daemon | Kind::Queue | Kind::Stream);
        let unanswered = self.records.keys().filter(|address| self.is_unanswered(address)).cloned().collect::<BTreeSet<_>>();
        let (services, stays) = (&self.services, |address: &Address| !is_workload(address) && !unanswered.contains(address));
        self.records.retain(|address, record| {
            record.open().is_some() || !record.abandoned.is_empty() || record.is_protected() || stays(address) || is_declared(address) || services.stored_in(address).is_some()
        });
    }

    pub(crate) fn prune(&mut self, is_settled: impl Fn(&Address) -> bool) {
        let retiring = self.declared.iter().flat_map(|declared| &declared.retire_machines).map(|request| Address::from(&request.machine)).collect::<BTreeSet<_>>();
        self.records.retain(|address, record| !record.is_vacant() || retiring.contains(address) || !is_settled(address));
    }

    // --- [FINGERPRINTS]

    pub fn fingerprint(&self) -> Result<Fingerprint, StateFailure> {
        Ok(Fingerprint::of(&Self { grants: BTreeMap::new(), former: BTreeMap::new(), ..self.clone() }.only(|address| !is_operating(address)))?)
    }

    pub(crate) fn require_unchanged(&self, expected: Option<Fingerprint>, environment: &Name) -> Result<(), StateFailure> {
        let current = expected.map(|_| self.fingerprint()).transpose()?;
        (current == expected).ok_or_else(|| StateFailure::Changed { partition: environment.to_string(), address: environment_address().to_string() })
    }

    pub(crate) fn changing(&self, later: &Self) -> BTreeSet<Address> {
        let open = [self, later].into_iter().flat_map(Self::all_records).filter(|(_, record)| record.open().is_some()).map(|(address, _)| address);
        later.changed(self).chain(open).map(|address| claimed(&address.subject())).filter(|address| *address != environment_address()).collect()
    }

    pub(crate) fn unreviewed_move(&self, moves: &BTreeMap<Address, Address>) -> Option<&Address> {
        self.moving.iter().find(|(former, current)| moves.get(*former) != Some(*current)).map(|(former, _)| former)
    }

    pub(crate) const fn renaming(&self) -> bool { !self.moving.is_empty() || !self.journal.is_empty() }

    pub(crate) fn changed_by(&self, address: &Address) -> Option<Fingerprint> { self.changed_by.get(address).copied() }

    pub(crate) fn key(&self) -> Option<SecretString> { self.release_key.as_deref().cloned() }

    pub(crate) fn fresh_key() -> SecretString { format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into() }

    pub(crate) fn keep_key(&mut self, key: &SecretString) { _ = self.release_key.get_or_insert_with(|| key.clone().into()); }

    // --- [PARTS]

    fn split(self, is_included: impl Fn(&Address) -> bool) -> BTreeMap<Address, Self> { grouped(self.parts().filter(|(address, _)| is_included(address)).map(|(address, part)| (address, [part]))) }

    fn only(self, is_kept: impl Fn(&Address) -> bool) -> Self {
        let mut kept = Self::default();
        kept.extend(self.parts().filter(|(address, _)| is_kept(address)).map(|(_, part)| part));
        kept
    }
}

impl Extend<Self> for Snapshot {
    fn extend<T: IntoIterator<Item = Self>>(&mut self, parts: T) { parts.into_iter().for_each(|part| self.join(part)); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn differing<'map, K: Ord, V: PartialEq>(base: &'map BTreeMap<K, V>, next: &'map BTreeMap<K, V>) -> impl Iterator<Item = &'map K> {
    base.iter().merge_join_by(next, |(one, _), (other, _)| one.cmp(other)).filter_map(|pair| match pair {
        EitherOrBoth::Both((_, before), (_, after)) if before == after => None,
        EitherOrBoth::Both((key, _), _) | EitherOrBoth::Left((key, _)) | EitherOrBoth::Right((key, _)) => Some(key),
    })
}

pub(crate) fn sealed(key: &SecretString, inputs: &impl Serialize) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(key.expose_secret(), inputs)) }

pub(crate) fn environment_address() -> Address { Segment::Release.into() }

pub(crate) fn is_operating(address: &Address) -> bool { matches!(address.segments(), [Segment::Operation, ..]) }

pub(crate) fn environment_scope() -> Scope { Scope::everything().except([Segment::Operation]) }

pub(crate) fn covered(apps: &BTreeSet<Id<{ Kind::App }>>) -> BTreeSet<Address> { if apps.is_empty() { BTreeSet::from([environment_address()]) } else { apps.iter().map(Address::from).collect() } }

pub(crate) fn covers<'covered>(covered: impl IntoIterator<Item = &'covered Address>, address: &Address) -> bool {
    covered.into_iter().any(|holder| matches!(holder.segments(), [Segment::Release]) || holder.contains(address))
}

pub(crate) fn claimed(address: &Address) -> Address {
    match address.segments() {
        [Segment::Operation | Segment::Machine(_) | Segment::Network(_) | Segment::Zone(_), ..] => address.clone(),
        [filesystem @ Segment::SharedFilesystem(_), machine @ Segment::Machine(_), ..] => Address::from(filesystem.clone()).child(machine.clone()),
        _ => address.owner(),
    }
}

pub(crate) fn is_released(address: &Address) -> bool { matches!(StepKind::of(address), Some(StepKind::Release(_) | StepKind::Publication(Segment::Container(_)))) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use claims::{Claim, ClaimStore, Observation};
pub(crate) use claims::{Review, state_key, stored};
pub(crate) use identities::Identities;
pub(crate) use releases::Progress;
pub use releases::{Committed, DeploymentIdentity, Releases, ReviewedRelease};
