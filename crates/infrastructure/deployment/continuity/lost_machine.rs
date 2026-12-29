use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join},
    stream,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::Recorded;
use zirbana_backup::{Archive, Repository, Subject};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;

use super::{
    Database, Source, data, databases,
    service_restore::{self, refused},
};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::machines::servers;
use crate::operator::Operator;
use crate::plan::placement;
use crate::requests::{Phase, Progress};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Lost {
    previous: Recorded,
    store: Option<Store>,
    #[serde_as(as = "Vec<(_, _)>")]
    databases: BTreeMap<Database, PinnedArchive>,
    resources: BTreeMap<Address, PinnedArchive>,
}

#[derive(Default)]
pub(super) struct Pins {
    pub(super) databases: BTreeMap<Database, (Uuid, PinnedArchive)>,
    pub(super) resources: BTreeMap<Address, (Uuid, PinnedArchive)>,
}

struct Sources<'state> {
    services: BTreeSet<&'state Name>,
    databases: BTreeMap<Database, BTreeSet<Address>>,
    resources: BTreeSet<Address>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PinnedArchive {
    pub(super) archive: Archive,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) owners: BTreeSet<Address>,
}

impl Rename for PinnedArchive {
    fn renamed(self, renames: &Renames) -> Self { Self { owners: self.owners.renamed(renames), ..self } }
}

impl Lost {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let resources = crate::state::renames::remap(self.resources, |owner, pin| Ok((owner.renamed(renames), pin.renamed(renames))))?;
        Ok(Self { databases: self.databases.renamed(renames), resources, ..self })
    }

    const fn empty(&self) -> bool { self.databases.is_empty() && self.resources.is_empty() }

    fn archives(&self) -> impl Iterator<Item = &Archive> { self.databases.values().chain(self.resources.values()).map(|pin| &pin.archive) }

    fn require_store(&self, named: &Environment) -> Result<(), DeploymentError> {
        (self.empty() || self.store.as_ref() == named.backup.as_ref().map(|policy| &policy.store)).ok_or_else(|| refused(&named.id, "restore from the archive store used to replace its machine"))
    }

    async fn select(&mut self, run: &Run, repository: &Repository, state: &Snapshot, databases: BTreeMap<Database, BTreeSet<Address>>, resources: BTreeSet<Address>) -> Result<(), DeploymentError> {
        let missing = |subject: &Subject| refused(subject, "has no retained archive for replacement of its lost machine");
        let reading = stream::iter(databases).map(async |(database, owners)| {
            let subject = database.subject();
            let found = repository.latest(&subject).await?.ok_or_else(|| missing(&subject))?;
            let source = found.read_description::<Source>()?;
            let engine = state.services.stored(&database.instance)?.ownership()?.engine;
            source.matches(&database, engine).ok_or_else(|| refused(&database, "its archive belongs to a different engine or database"))?;
            source.portable()?;
            Ok::<_, DeploymentError>((database, PinnedArchive { archive: found, owners }))
        });
        let copying = stream::iter(resources).map(async |owner| {
            let subject = data::subject(&data::archived_owner(state, &owner));
            let found = data::latest(repository, &subject).await?.ok_or_else(|| missing(&subject))?;
            data::contents(&owner, &found)?;
            Ok::<_, DeploymentError>((owner, PinnedArchive { archive: found, owners: BTreeSet::new() }))
        });
        let (selected, data) = join(reading.buffered(run.parallel.get()).try_collect::<Vec<_>>(), copying.buffered(run.parallel.get()).try_collect::<Vec<_>>()).await;
        let (selected, data) = crate::errors::both(selected, data)?;
        self.databases.extend(selected);
        self.resources.extend(data);
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COVERAGE]

pub(crate) fn require_placement(state: &Snapshot, named: &Environment, instances: &[Instance<impl ServicePlacement>]) -> Result<(), DeploymentError> {
    lost(state).try_for_each(|entry| {
        let (_, _, prior) = entry?;
        sources(state, named, instances, &prior, None).map(drop)
    })
}

fn sources<'state>(state: &'state Snapshot, named: &Environment, instances: &[Instance<impl ServicePlacement>], prior: &Lost, machine: Option<&Name>) -> Result<Sources<'state>, DeploymentError> {
    let lost_here = |on: Option<&Name>| machine.is_some_and(|name| on == Some(name));
    let pending = prior.databases.keys().map(|database| &database.instance).chain(prior.resources.keys().filter_map(|owner| state.services.stored_in(owner))).collect::<BTreeSet<_>>();
    let volumes = state
        .services
        .instances
        .keys()
        .filter_map(|name| match state.service_volume(name) {
            Some((point, volume)) => ((lost_here(point.replica.machine.as_ref()) || pending.contains(name)) && volume.backing.is_none()).then(|| (name, point.replica.owner.clone())),
            None if pending.contains(name) => {
                let server = state.services.address(name);
                let runtime = state.record(&server.child(Segment::Runtime)).and_then(|record| record.standing.as_ref());
                let mounted = runtime.and_then(|request| request.dependencies.iter().find(|dependency| dependency.kind() == Kind::Volume));
                Some((name, mounted.cloned().unwrap_or(server)))
            }
            None => None,
        })
        .collect::<BTreeMap<_, _>>();
    let local = named.volumes.iter().filter(|volume| volume.disk.is_none()).map(|volume| Address::from(&volume.id)).collect::<BTreeSet<_>>();
    let services = volumes.keys().copied().filter(|name| lost_here(state.home(name))).collect::<BTreeSet<_>>();
    let shares = volumes
        .iter()
        .map(|(&name, volume)| {
            let held = state.services.stored(name)?.ownership()?;
            let server = instances.iter().find(|instance| {
                instance.name() == name
                    && instance.placed.engine() == Some(held.engine)
                    && instance.category == held.category
                    && instance.address() == state.services.address(name)
                    && (volume.kind() != Kind::Volume || local.contains(volume))
                    && instance.volume.as_ref().map_or_else(|| instance.address(), Address::from) == *volume
                    && (super::key_value(held.engine).is_none() || instance.shares.iter().all(|share| share.is_read() || held.shares.get(share.object()) == Some(&share.owner)))
            });
            let server = server.ok_or_else(|| refused(volume, "its lost service needs the same engine, storage and writable sources"))?;
            let individual = services.contains(name) && super::key_value(held.engine).is_none();
            let unsupported = server.shares.iter().filter(|share| individual && share.is_read() && !held.shares.contains_key(share.object()));
            DeploymentError::all(unsupported.map(|share| refused(&share.owner, format_args!("its existing object {} on {name} has no writable archive source", share.object()))))?;
            (!held.shares.is_empty()).then_some((name, &held.shares)).ok_or_else(|| refused(volume, "its lost service has no writable archive source"))
        })
        .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let owns = |instance: &Name, native: &str, owner: &Address| shares.get(instance).and_then(|shares| shares.get(native)) == Some(owner);
    let declared = databases(instances).filter(|(database, share)| !share.is_read() && owns(&database.instance, share.object(), &share.owner));
    let groups = zirbana::errors::grouped::<_, _, BTreeSet<_>>(declared.map(|(database, share)| (database, [share.owner.clone()])));
    let covered = volumes.values().collect::<BTreeSet<_>>();
    let unassigned = state
        .volumes
        .0
        .iter()
        .filter_map(|(point, held)| {
            let replica = &point.replica;
            (lost_here(replica.machine.as_ref()) && held.backing.is_none() && !covered.contains(&replica.owner)).then_some(&replica.owner)
        })
        .collect::<BTreeSet<_>>();
    let subjects = data::subjects(instances, local).filter(|data| data.covered(state));
    let resources = subjects
        .filter(|data| match data {
            data::Data::Volume(owner) => unassigned.contains(owner) || prior.resources.contains_key(owner),
            data::Data::Bucket { owner, instance, name, writable } => *writable && owns(instance, name, owner),
        })
        .map(|data| data.owner().clone())
        .collect::<BTreeSet<_>>();
    let represented = groups.values().flatten().chain(&resources).collect::<BTreeSet<_>>();
    let lost_shares = shares.iter().filter(|(name, _)| services.contains(*name)).flat_map(|(_, shares)| shares.values());
    let required = unassigned.into_iter().chain(lost_shares).chain(prior.resources.keys());
    let uncovered = required.filter(|owner| !represented.contains(owner)).map(|owner| refused(owner, "its data on the lost machine has no current, writable archive subject"));
    let changed = prior.databases.iter().filter(|(database, pin)| groups.get(*database) != Some(&pin.owners)).map(|(database, _)| refused(database, "its lost database ownership changed"));
    let moved = prior.resources.iter().filter(|(owner, pin)| data::subject(&data::archived_owner(state, owner)) != pin.archive.subject).map(|(owner, _)| refused(owner, "its archive history changed"));
    DeploymentError::all(uncovered.chain(changed).chain(moved))?;
    let databases = groups.into_iter().filter(|(database, _)| services.contains(&database.instance) && !prior.databases.contains_key(database)).collect();
    let resources = resources
        .into_iter()
        .filter(|owner| !prior.resources.contains_key(owner) && (owner.kind() == Kind::Volume || state.services.stored_in(owner).is_some_and(|name| services.contains(name))))
        .collect();
    Ok(Sources { services, databases, resources })
}

// --- [REPLACEMENT]

pub(crate) async fn prepare(run: &Run, document: &Document, environment: &Name, host: &Host, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
    let declared = named
        .machines
        .iter()
        .find(|held| held.id == *machine)
        .filter(|held| matches!((&held.origin, held.reach()), (Origin::Create, Reach::Created(_))))
        .ok_or_else(|| refused(machine, "can replace a supplier machine only when its definition can order a replacement"))?;
    let scope = zirbana_state::Scope::everything();
    operator
        .claimed(run, scope, format_args!("recover {environment} {machine}"), async |claim| {
            let state = claim.state();
            crate::rotation::ensure_idle(&state, environment)?;
            service_restore::ensure_idle(&state)?;
            data::ensure_idle(&state)?;
            let machine_address = Address::from(machine);
            let recorded = address(machine.name());
            let record = state.record(&recorded);
            let underway = record.and_then(|record| record.standing.as_ref());
            let pending = record.and_then(|record| record.open());
            let prior = pending.or(underway).map(|request| serde_path_to_error::deserialize::<_, Lost>(&request.work)).transpose()?;
            let held = match state.held(&machine_address)? {
                Some(held) if held.owner.is_some() => held,
                None if prior.is_some() => return ready(&state, named),
                _ => return Err(refused(machine, "has no recorded supplier machine that the environment owns")),
            };
            let mut losses = prior.unwrap_or_else(|| Lost { previous: held.clone(), store: None, databases: BTreeMap::new(), resources: BTreeMap::new() });
            losses.require_store(named)?;
            (pending.is_none() || held == losses.previous).ok_or_else(|| refused(machine, "its supplier identity changed during recovery"))?;
            let account = operator.accounts.compute(&declared.capacity, None).await?;
            if servers::standing(account.machines(), &held).await?.is_some() {
                return (underway.is_some() && pending.is_none() && losses.previous != held).ok_or_else(|| refused(machine, "its recorded server still exists at the supplier"));
            }
            state
                .record(&machine_address)
                .is_none_or(|allocation| allocation.open().is_none() && allocation.left.is_empty())
                .ok_or_else(|| refused(machine, "resolve its unfinished supplier operations before replacing it"))?;
            losses.previous = held;
            let instances = placement(document, named, &state.native())?.resources.instances;
            let Sources { services, databases, resources } = sources(&state, named, &instances, &losses, Some(machine.name()))?;
            let select = !databases.is_empty() || !resources.is_empty();
            (!select || pending.is_none()).ok_or_else(|| refused(machine, "the data requiring recovery changed while its archive reservations were pending"))?;
            lost(&state).try_for_each(|entry| {
                let (address, _, other) = entry?;
                other.require_store(named)?;
                let claimed = address != &recorded && (other.databases.keys().any(|database| databases.contains_key(database)) || other.resources.keys().any(|owner| resources.contains(owner)));
                (!claimed).ok_or_else(|| refused(machine, format_args!("its lost data is already reserved by {address}")))
            })?;
            let selecting = (select || !losses.empty()).then_some(async {
                let policy = named.backup.as_ref().ok_or_else(|| refused(machine, "its lost data needs an archive destination"))?;
                let repository = super::repository(&document.backend, environment, &policy.store, &operator.accounts).await?;
                super::check_lock(&repository, policy).await?;
                losses.store = Some(policy.store.clone());
                losses.select(run, &repository, &state, databases, resources).await?;
                Ok::<_, DeploymentError>(repository)
            });
            let repository = OptionFuture::from(selecting).await.transpose()?;
            let mut recovery = record.cloned().unwrap_or_default();
            let request = recovery.intend(&recorded, Action::Run, serde_json::to_value(&losses)?, Value::Null, None)?;
            if let Some(repository) = &repository
                && let Err(error) = super::reserve(losses.archives(), claim, repository, request, run.parallel).await
            {
                let release = pending.is_none().then(|| super::release(losses.archives(), claim, repository, request, run.parallel));
                return DeploymentError::cleaned(Err(error), OptionFuture::from(release).await.transpose().map(drop));
            }
            claim.record(&recorded, |entry| *entry = recovery).await?;
            let retiring = repository.as_ref().zip(underway).map(async |(storage, previous)| {
                let earlier = serde_path_to_error::deserialize::<_, Lost>(&previous.work)?;
                super::release(earlier.archives(), claim, storage, previous.id, run.parallel).await
            });
            OptionFuture::from(retiring).await.transpose()?;
            claim
                .update(|next| {
                    next.volumes.0.retain(|point, volume| point.replica.machine.as_ref() != Some(machine.name()) || volume.backing.is_some());
                    next.hosts.remove(machine.name());
                    next.upkeep.iter_mut().for_each(|progress| progress.forget(machine.name()));
                    next.records.retain(|address, _| !machine_address.contains(address));
                    next.services.instances.iter_mut().filter(|(name, _)| services.contains(*name)).for_each(|(_, instance)| {
                        instance.system_identifier = None;
                        instance.postgres = None;
                        instance.volume = None;
                    });
                    next.records.entry(recorded).or_default().complete(Outputs::default());
                    Ok::<_, DeploymentError>(())
                })
                .await?;
            run.progressed(Progress::Change { address: machine_address, phase: Phase::Completed });
            Ok(())
        })
        .await
}

// --- [RESERVATIONS]

fn address(machine: &Name) -> Address { Address::from(Segment::Backup).child(Segment::Machine(machine.clone())) }

fn lost(state: &Snapshot) -> impl Iterator<Item = Result<(&Address, Uuid, Lost), DeploymentError>> {
    state.records.iter().filter_map(|(address, held)| {
        let [Segment::Backup, Segment::Machine(_)] = address.segments() else { return None };
        let active = held.open().or(held.standing.as_ref())?;
        Some(serde_path_to_error::deserialize(&active.work).map(|losses| (address, active.id, losses)).map_err(DeploymentError::from))
    })
}

pub(crate) fn ready(state: &Snapshot, named: &Environment) -> Result<(), DeploymentError> {
    lost(state).try_for_each(|entry| {
        let (address, _, losses) = entry?;
        match address.segments() {
            [_, machine] if state.record(address).is_some_and(|record| record.open().is_some()) =>
                Err(refused(address, format_args!("finish reserving its archives with `apply {} --recover-machine {machine}`", named.id.name()))),
            _ => losses.require_store(named),
        }
    })
}

pub(crate) fn completed(state: &mut Snapshot) -> Result<(), DeploymentError> {
    let completed = lost(state).map(|entry| {
        let (address, _, losses) = entry?;
        let [_, machine] = address.segments() else { return Ok(None) };
        let replaced = losses.empty() && state.held(&machine.clone().into())?.is_some_and(|current| current != losses.previous);
        Ok::<_, DeploymentError>(replaced.then(|| address.clone()))
    });
    let completed = completed.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    completed.iter().for_each(|address| drop(state.records.remove(address)));
    Ok(())
}

pub(super) fn pins(state: &Snapshot) -> Result<Pins, DeploymentError> {
    let mut pins = Pins::default();
    for losses in lost(state) {
        let (_, request, losses) = losses?;
        pins.databases.extend(losses.databases.into_iter().map(|(database, pin)| (database, (request, pin))));
        pins.resources.extend(losses.resources.into_iter().map(|(owner, pin)| (owner, (request, pin))));
    }
    Ok(pins)
}

pub(super) fn reservations(state: &Snapshot) -> Result<BTreeSet<Uuid>, DeploymentError> { lost(state).map(|entry| entry.map(|(_, request, _)| request)).collect() }

pub(crate) fn databases_awaiting(state: &Snapshot) -> Result<BTreeSet<Database>, DeploymentError> {
    let databases = pins(state)?.databases;
    let logins = databases
        .values()
        .flat_map(|(_, pin)| &pin.owners)
        .filter(|owner| owner.kind() == Kind::Database)
        .filter_map(|owner| state.services.home(owner))
        .map(|(instance, name)| Database { instance: instance.clone(), name: name.to_owned() });
    Ok(databases.keys().cloned().chain(logins).collect())
}

pub(super) fn resource_archive(state: &Snapshot, resource: &Address) -> Result<Option<(Uuid, PinnedArchive)>, DeploymentError> { Ok(pins(state)?.resources.remove(resource)) }

pub(crate) fn awaiting(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    let Pins { databases, resources } = pins(state)?;
    let services = databases.keys().map(|database| (&database.instance, database.name.as_str())).chain(resources.keys().filter_map(|owner| state.services.home(owner)));
    let mut waiting = services.flat_map(|(instance, object)| super::readers(state, instance, object)).cloned().collect::<BTreeSet<_>>();
    waiting.extend(resources.into_keys().chain(databases.into_values().flat_map(|(_, pin)| pin.owners)));
    Ok(waiting)
}

// --- [RESTORED_SOURCES]

pub(super) async fn recovered(claim: &Claim, repository: &Repository, databases: &BTreeSet<Database>, resources: &BTreeSet<Address>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let remaining = stream::iter(lost(&state)).and_then(async |(address, request, mut held)| {
        state.record(address).is_none_or(|record| record.open().is_none()).ok_or_else(|| refused(address, "finish replacing the lost machine before restoring its data"))?;
        let restored = held.databases.extract_if(.., |database, _| databases.contains(database)).map(|(_, point)| point);
        let data = held.resources.extract_if(.., |owner, _| resources.contains(owner)).map(|(_, point)| point);
        let archives = restored.chain(data).map(|pin| pin.archive).collect::<Vec<_>>();
        if archives.is_empty() {
            return Ok(None);
        }
        let work = (!held.empty()).then(|| serde_json::to_value(held)).transpose()?;
        super::release(&archives, claim, repository, request, NonZero::<usize>::MIN).await?;
        Ok(Some((address, request, work)))
    });
    let remaining = remaining.filter_map(async |result| result.transpose()).try_collect::<Vec<_>>().await?;
    if remaining.is_empty() {
        return Ok(());
    }
    claim
        .update(|next| {
            remaining.into_iter().try_for_each(|(address, request, work)| {
                let current = next.records.get_mut(address).and_then(|record| record.standing.as_mut()).filter(|current| current.id == request);
                let current = current.ok_or_else(|| refused(address, "its machine recovery changed during restoration"))?;
                match work {
                    Some(work) => current.work = work,
                    None => drop(next.records.remove(address)),
                }
                Ok::<_, DeploymentError>(())
            })
        })
        .await
}
