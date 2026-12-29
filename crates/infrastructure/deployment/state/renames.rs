use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, BACKUP_SANITIZED, COLLECTOR, OUTBOX_RELAY};
use zirbana::environment::ArchiveDeletion;
use zirbana::machine::assets::SnapshotSource;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Route;
use zirbana::telemetry::Collection;
use zirbana::volume::MountPath;
use zirbana_accounts::ObjectReference;
use zirbana_placement::services::{DeliveryMode, MessageBinding};
use zirbana_provisioning::record::Request;
use zirbana_state::{Scope, StateFailure};

use super::{CONTAINERS, Committed, DeploymentIdentity, ReviewedRelease, Snapshot};
use crate::application::task::{ATTEMPT, Attempt, TaskRun};
use crate::changes::takes_object;
use crate::continuity::copies::{self, Load};
use crate::continuity::lost_machine::Lost;
use crate::continuity::recovery::{Restoration, exchange::Progress};
use crate::development::checkouts::Checkout;
use crate::machines::storage::attachments::{ATTACHMENT, Attached, Departure};
use crate::network::ingress::{Publication, ROUTES, dns};
use crate::state::release::{Contents, RELEASE, Running};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SNAPSHOTS]

pub(crate) fn remap<K: Ord + Display, V>(map: BTreeMap<K, V>, entry: impl Fn(K, V) -> Result<(K, V), StateFailure>) -> Result<BTreeMap<K, V>, StateFailure> {
    map.into_iter().try_fold(BTreeMap::new(), |mut moved, (key, value)| {
        let (key, value) = entry(key, value)?;
        moved.try_insert(key, value).map_err(|taken| StateFailure::conflict(taken.entry.key(), "would hold two records after the rename"))?;
        Ok(moved)
    })
}

pub(crate) fn rekey<K: Ord + Display, V>(map: BTreeMap<K, V>, key: impl Fn(K) -> K) -> Result<BTreeMap<K, V>, StateFailure> { remap(map, |held, value| Ok((key(held), value))) }

pub(crate) fn archive_owners<'owner>(
    sources: impl Iterator<Item = &'owner Address>,
    recorded: BTreeMap<Address, Address>,
    renames: &Renames,
    reserved: impl Fn(&Address) -> bool,
) -> Result<BTreeMap<Address, Address>, StateFailure> {
    let data = sources.filter(|owner| matches!(owner.kind(), Kind::Bucket | Kind::Volume) && !reserved(owner));
    let originals = data.map(|owner| (owner.clone(), owner.clone())).chain(recorded).collect::<BTreeMap<_, _>>();
    let mut moved = rekey(originals, |address| address.renamed(renames))?;
    moved.retain(|current, original| current != original);
    Ok(moved)
}

impl Rename for DeploymentIdentity {
    fn renamed(self, renames: &Renames) -> Self {
        let addresses = |scope: BTreeSet<String>| scope.into_iter().map(|entry| entry.parse::<Address>().map_or(entry, |address| address.renamed(renames).to_string())).collect();
        let reviewed = self.reviewed.map(|ReviewedRelease { fingerprint, scope }| ReviewedRelease { fingerprint, scope: Scope { write: addresses(scope.write), read: addresses(scope.read) } });
        Self { reviewed, ..self }
    }
}

impl Committed {
    fn renamed(&self, renames: &Renames) -> Result<Self, StateFailure> {
        let app = |name| renames.name::<{ Kind::App }>(name);
        Ok(Self {
            release: self.release.clone().renamed(renames),
            at: self.at,
            covers: self.covers.iter().cloned().map(app).collect(),
            apps: rekey(self.apps.clone(), app)?,
            basis: rekey(self.basis.clone(), |address| address.renamed(renames))?,
        })
    }
}

impl Snapshot {
    pub(super) fn renamed(self, renames: &Renames, stored: &zirbana_state::Snapshot<Address, Self>) -> Result<Self, StateFailure> {
        let machine = |name| renames.name::<{ Kind::Machine }>(name);
        let volumes = self.volumes.0.keys().map(|point| &point.replica.owner);
        let retained = self.services.owners().filter(|owner| stored.get(owner).is_none());
        let sources = self.records.keys().chain(volumes).chain(retained);
        let archive_owners = archive_owners(sources, self.archive_owners, renames, |owner| {
            stored.get(owner).is_some_and(|part| part.volumes.archive_excluded(owner)) || stored.iter().any(|(_, part)| part.archive_owners.values().any(|original| original == owner))
        })?;
        let records = remap(self.records, |address, held| Ok((renames.current(&address), held.try_map(|order| request(&address, order, renames))?)))?;
        let releases = remap(self.releases, |address, history| {
            let moved = history.iter().map(|commit| commit.renamed(renames)).collect::<Result<_, _>>()?;
            Ok((address.renamed(renames), moved))
        })?;
        Ok(Self {
            records,
            hosts: rekey(self.hosts, machine)?,
            ssh_keys: rekey(self.ssh_keys, machine)?,
            volumes: self.volumes.renamed(renames)?,
            archive_owners,
            grants: rekey(self.grants, |object| object.renamed(renames))?,
            announced: rekey(self.announced, |owner| owner.renamed(renames))?,
            services: crate::state::record::Record { instances: self.services.instances.renamed(renames) },
            declared: self.declared.renamed(renames),
            checkout: self
                .checkout
                .map(|held| {
                    let [ports, container_ports] = [held.ports, held.container_ports].map(|ports| rekey(ports, |address| address.renamed(renames)));
                    Ok::<_, StateFailure>(Checkout { ports: ports?, container_ports: container_ports?, ..held })
                })
                .transpose()?,
            copy: self.copy.map(|copy| copy.renamed(renames)).transpose()?,
            pending: remap(self.pending, |address, release| Ok((address.renamed(renames), release.renamed(renames))))?,
            releases,
            changed_by: rekey(self.changed_by, |address| address.renamed(renames))?,
            last_runs: remap(self.last_runs, |address, task| Ok((address.renamed(renames), task.renamed(renames))))?,
            rotation: self.rotation.map(|held| (*held).renamed(renames).map(Box::new)).transpose()?,
            upkeep: self.upkeep.map(|held| (*held).renamed(renames).map(Box::new)).transpose()?,
            ..self
        })
    }
}

// --- [REQUESTS]

fn request(address: &Address, mut request: Request<Address>, renames: &Renames) -> Result<Request<Address>, StateFailure> {
    let objects = request
        .dependencies
        .iter()
        .filter(|from| takes_object(address, from))
        .filter_map(|from| {
            let key = from.to_string();
            ObjectReference::deserialize(request.inputs.values.get(&key)?).ok()?;
            Some((key, renames.current(from).to_string()))
        })
        .collect::<BTreeMap<_, _>>();
    request.inputs.values = rekey(request.inputs.values, |key| objects.get(&key).cloned().unwrap_or(key))?;
    request.dependencies = request.dependencies.renamed(renames);
    request.references = request.references.renamed(renames);
    request.scope = request.scope.map(|scope| match address.root() {
        Segment::Machine(machine) if machine.as_ref() == scope.as_str() => renames.name::<{ Kind::Machine }>(machine.clone()).to_string(),
        _ => scope,
    });
    let receipt = request.receipt.as_mut();
    let mut outputs = request.outcome.as_mut().and_then(|outcome| outcome.result.as_mut().ok());
    let placed = matches!(address.segments(), [Segment::Container(_)] | [Segment::Instance(_), Segment::Runtime] | [Segment::App(_), Segment::Process(_)]);
    let containers = outputs.as_mut().filter(|_| placed).and_then(|held| held.values.get_mut(CONTAINERS));
    translate(containers, |on: BTreeMap<Name, BTreeMap<String, String>>| rekey(on, |machine| renames.name::<{ Kind::Machine }>(machine)))?;
    outputs.as_deref_mut().map(|held| crate::application::workloads::rename_registrations(address, held, renames)).transpose()?;
    let output = |name: &str| outputs.and_then(|held| held.values.get_mut(name));
    match address.segments() {
        [Segment::App(_), Segment::Release] => {
            reference::<Contents>(Some(&mut request.work), renames)?;
            [receipt, output(RELEASE)].into_iter().try_for_each(|held| translate(held, |run: Running| run.renamed(renames)))?;
        }
        [Segment::App(_), Segment::Process(_)] => {
            reference::<Attempt>(receipt, renames)?;
            reference::<TaskRun>(output(ATTEMPT), renames)?;
            translate(request.work.get_mut("on"), |on: BTreeMap<Id<{ Kind::Machine }>, usize>| rekey(on, |machine| machine.renamed(renames)))?;
            mounts(&mut request.work, renames)?;
        }
        [Segment::App(_) | Segment::Container(_), Segment::Ingress] => {
            [receipt, output(ROUTES)].into_iter().try_for_each(|held| translate(held, |routes: Publication| routes.renamed(renames)))?;
            translate(request.work.get_mut("routes"), |routes: Vec<(String, Route)>| Ok(routes.into_iter().map(|(host, route)| (host, route.renamed(renames))).collect()))?;
        }
        [Segment::Route(_)] => {
            [receipt, output(dns::PUBLISHED)].into_iter().try_for_each(|held| reference::<dns::Published>(held, renames))?;
            reference::<Id<{ Kind::Machine }>>(request.work.get_mut("machine"), renames)?;
            reference::<Address>(request.work.get_mut("zone"), renames)?;
        }
        [.., Segment::Attachment] => {
            reference::<Id<{ Kind::Machine }>>(Some(&mut request.work), renames)?;
            reference::<Attached>(output(ATTACHMENT), renames)?;
        }
        [.., Segment::Attachment, Segment::Release] => reference::<Departure>(Some(&mut request.work), renames)?,
        [Segment::Backup, Segment::Machine(_)] => translate(Some(&mut request.work), |lost: Lost| lost.renamed(renames))?,
        [Segment::Backup, Segment::Snapshot(_)] => {
            reference::<Restoration>(Some(&mut request.work), renames)?;
            translate(receipt, |progress: Progress| progress.renamed(renames))?;
        }
        [Segment::Backup, Segment::Order(_)] => {
            translate(Some(&mut request.work), |load: Load| load.renamed(renames))?;
            translate(receipt, |progress: copies::Progress| progress.renamed(renames))?;
        }
        _ => work(address, &mut request.work, renames)?,
    }
    Ok(request)
}

fn work(address: &Address, work: &mut Value, renames: &Renames) -> Result<(), StateFailure> {
    match address.segments() {
        [Segment::Container(_)] => mounts(work, renames)?,
        [Segment::Daemon(_)] => reference::<BTreeSet<Id<{ Kind::Daemon }>>>(work.get_mut("after"), renames)?,
        [Segment::Disk(_)] => reference::<Id<{ Kind::Snapshot }>>(work.get_mut("snapshot"), renames)?,
        [Segment::Volume(_)] => reference::<Id<{ Kind::Disk }>>(work.get_mut("disk"), renames)?,
        [Segment::Instance(_), Segment::Runtime] => reference::<Id<{ Kind::Volume }>>(work.get_mut("volume"), renames)?,
        [Segment::Address(_)] | [Segment::Disk(_), Segment::Filesystem] => {}
        [Segment::Image(_) | Segment::Machine(_)] | [Segment::Machine(_), Segment::Ingress] => return reference::<Id<{ Kind::Machine }>>(work.get_mut("machine"), renames),
        [Segment::Snapshot(_)] => return reference::<SnapshotSource>(work.get_mut("source"), renames),
        [Segment::Machine(_), Segment::Daemon(duty)] => {
            let Some(stated) = work.get_mut("for") else { return Ok(()) };
            return match duty.as_ref() {
                OUTBOX_RELAY => reference::<Vec<Address>>(Some(stated), renames),
                BACKUP => translate(stated.get_mut("resources"), |resources: Vec<Address>| {
                    Ok(resources
                        .into_iter()
                        .map(|owner| match owner.kind() {
                            Kind::Bucket | Kind::Volume => owner,
                            _ => owner.renamed(renames),
                        })
                        .collect())
                }),
                BACKUP_PRUNE => reference::<ArchiveDeletion>(stated.get_mut("deletion"), renames),
                BACKUP_SANITIZED => reference::<Vec<Address>>(stated.get_mut("resources"), renames),
                COLLECTOR => reference::<Collection>(stated.get_mut("collection"), renames),
                _ => Ok(()),
            };
        }
        [.., Segment::Database(_) | Segment::Queue(_) | Segment::Stream(_)] => {
            let occupied = |owner: Address| StateFailure::conflict(&owner, "would hold two message bindings after the rename");
            ["queues", "streams"].into_iter().try_for_each(|key| {
                translate(work.get_mut(key), |bindings: Vec<MessageBinding>| {
                    let mut moved = BTreeMap::new();
                    for binding in bindings {
                        let binding = binding.renamed(renames).map_err(occupied)?;
                        moved.try_insert(binding.name.clone(), binding).map_err(|taken| occupied(taken.entry.key().clone()))?;
                    }
                    Ok(moved.into_values().collect())
                })
            })?;
            reference::<Address>(work.get_mut("in"), renames)?;
            return translate(work.get_mut("delivery"), |mode: DeliveryMode| mode.renamed(renames).map_err(occupied));
        }
        _ => return Ok(()),
    }
    reference::<Id<{ Kind::Machine }>>(work.get_mut("on"), renames)
}

fn mounts(work: &mut Value, renames: &Renames) -> Result<(), StateFailure> { reference::<BTreeMap<MountPath, Id<{ Kind::Volume }>>>(work.get_mut("mounts"), renames) }

fn reference<T: Rename + Serialize + DeserializeOwned>(value: Option<&mut Value>, renames: &Renames) -> Result<(), StateFailure> { translate(value, |held: T| Ok(held.renamed(renames))) }

fn translate<T: Serialize + DeserializeOwned>(value: Option<&mut Value>, change: impl FnOnce(T) -> Result<T, StateFailure>) -> Result<(), StateFailure> {
    let Some(value) = value else { return Ok(()) };
    let Ok(held) = T::deserialize(&*value) else { return Ok(()) };
    *value = serde_json::to_value(change(held)?)?;
    Ok(())
}
