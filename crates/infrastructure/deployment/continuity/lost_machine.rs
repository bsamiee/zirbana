use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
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
use zirbana_accounts::ObjectReference;
use zirbana_backup::{Archive, Repository};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;

use super::data::{self, Contents, Data, Database, declared};
use super::refused;
use crate::DeploymentError;
use crate::definition::target::placement;
use crate::host::progress::{Phase, Progress};
use crate::host::{Host, Run};
use crate::machines::servers;
use crate::operator::Operator;
use crate::services::valkey;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Lost {
    previous: ObjectReference,
    store: Option<Store>,
    #[serde_as(as = "Vec<(_, _)>")]
    data: BTreeMap<Data, PinnedArchive>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PinnedArchive {
    pub(super) archive: Archive,
    pub(super) owners: BTreeSet<Address>,
}

#[derive(Default)]
pub(super) struct Pins(BTreeMap<Data, (Uuid, PinnedArchive)>);

impl Pins {
    pub(super) const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(super) fn of(&self, data: &Data) -> Option<&(Uuid, PinnedArchive)> { self.0.get(data) }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&Data, &PinnedArchive)> { self.0.iter().map(|(data, (_, pin))| (data, pin)) }

    pub(super) fn into_owners(self) -> impl Iterator<Item = Address> { self.0.into_values().flat_map(|(_, pin)| pin.owners) }

    fn homes<'held>(&'held self, state: &'held Snapshot) -> impl Iterator<Item = (&'held Address, (&'held Name, &'held str))> {
        self.0.values().flat_map(|(_, pin)| &pin.owners).filter_map(|owner| Some((owner, state.services.home(owner)?)))
    }

    pub(super) fn awaits(&self, data: &Data) -> bool {
        let is_same_bucket = |pinned: &Data| match (pinned, data) {
            (Data::Bucket { instance, name, .. }, Data::Bucket { instance: server, name: object, writable: false, .. }) => (instance, name) == (server, object),
            _ => false,
        };
        self.0.contains_key(data) || self.0.keys().any(is_same_bucket)
    }
}

struct Sources<'state> {
    services: BTreeSet<&'state Name>,
    data: BTreeMap<Data, BTreeSet<Address>>,
}

impl Rename for PinnedArchive {
    fn renamed(self, renames: &Renames) -> Self { Self { owners: self.owners.renamed(renames), ..self } }
}

impl Lost {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let data = crate::state::renames::remap(self.data, |data, pin| Ok((data.renamed(renames), pin.renamed(renames))))?;
        Ok(Self { data, ..self })
    }

    fn archives(&self) -> impl Iterator<Item = &Archive> { self.data.values().map(|pin| &pin.archive) }

    fn require_store(&self, named: &Environment) -> Result<(), DeploymentError> {
        (self.data.is_empty() || self.store.as_ref() == named.backup.as_ref().map(|policy| &policy.store))
            .ok_or_else(|| refused(&named.id, "restore from the archive store used to replace its machine"))
    }

    async fn select(&mut self, run: &Run, repository: &Repository, state: &Snapshot, data: BTreeMap<Data, BTreeSet<Address>>) -> Result<(), DeploymentError> {
        let reading = stream::iter(data).map(async |(data, owners)| {
            let subject = data.subject(state);
            let archive = super::latest(repository, &subject).await?.ok_or_else(|| refused(&subject, "has no retained archive for replacement of its lost machine"))?;
            let engine = data.instance().map(|instance| Ok::<_, DeploymentError>(state.services.stored(instance)?.ownership()?.engine)).transpose()?;
            let contents = archive.read_description::<Contents>()?;
            contents.require(&data)?;
            engine.is_none_or(|engine| contents.is_from(engine)).ok_or_else(|| refused(&data, "its latest archive was made by another engine"))?;
            contents.image().transpose()?;
            Ok::<_, DeploymentError>((data, PinnedArchive { archive, owners }))
        });
        self.data.extend(reading.buffered(run.parallel.get()).try_collect::<Vec<_>>().await?);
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
    let pending = prior.data.keys().filter_map(Data::instance).collect::<BTreeSet<_>>();
    let volumes = state
        .services
        .instances
        .keys()
        .filter_map(|name| match state.service_volume(name) {
            Some((point, volume)) => ((lost_here(point.replica.machine.as_ref()) || pending.contains(name)) && volume.disk().is_none()).then(|| (name, point.replica.owner.clone())),
            None if pending.contains(name) => {
                let server = state.services.address(name);
                let runtime = state.record(&server.child(Segment::Runtime)).and_then(|record| record.current.as_ref());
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
                    && (valkey::software(held.engine).is_none() || instance.shares.iter().all(|share| share.is_read() || held.shares.get(share.object()) == Some(&share.owner)))
            });
            let server = server.ok_or_else(|| refused(volume, "its lost service needs the same engine, storage and writable sources"))?;
            let individual = services.contains(name) && valkey::software(held.engine).is_none();
            let unsupported = server.shares.iter().filter(|share| individual && share.is_read() && !held.shares.contains_key(share.object()));
            DeploymentError::all(unsupported.map(|share| refused(&share.owner, format_args!("its existing object {} on {name} has no writable archive source", share.object()))))?;
            (!held.shares.is_empty()).then_some((name, &held.shares)).ok_or_else(|| refused(volume, "its lost service has no writable archive source"))
        })
        .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let owns = |instance: &Name, native: &str, owner: &Address| shares.get(instance).and_then(|shares| shares.get(native)) == Some(owner);
    let covered = volumes.values().collect::<BTreeSet<_>>();
    let unassigned = state
        .volumes
        .0
        .iter()
        .filter_map(|(point, held)| {
            let replica = &point.replica;
            (lost_here(replica.machine.as_ref()) && held.disk().is_none() && !covered.contains(&replica.owner)).then_some(&replica.owner)
        })
        .collect::<BTreeSet<_>>();
    let writable = declared(instances, local).filter(|source| {
        source.data.covered(state)
            && match source.share {
                Some((instance, share)) => !share.is_read() && owns(instance.name(), share.object(), &source.owner),
                None => unassigned.contains(&source.owner) || prior.data.contains_key(&source.data),
            }
    });
    let groups = data::sources(writable);
    let represented = groups.values().flatten().collect::<BTreeSet<_>>();
    let lost_shares = shares.iter().filter(|(name, _)| services.contains(*name)).flat_map(|(_, shares)| shares.values());
    let required = unassigned.into_iter().chain(lost_shares).chain(prior.data.keys().filter_map(Data::owner));
    let uncovered = required.filter(|owner| !represented.contains(owner)).map(|owner| refused(owner, "its data on the lost machine has no current, writable archive subject"));
    let changed = prior.data.iter().filter(|(data, pin)| groups.get(*data) != Some(&pin.owners)).map(|(data, _)| refused(data, "its lost ownership changed"));
    let moved = prior.data.iter().filter(|(data, pin)| data.subject(state) != pin.archive.subject).map(|(data, _)| refused(data, "its archive history changed"));
    DeploymentError::all(uncovered.chain(changed).chain(moved))?;
    let data = groups.into_iter().filter(|(data, _)| !prior.data.contains_key(data) && data.instance().is_none_or(|instance| services.contains(instance))).collect();
    Ok(Sources { services, data })
}

// --- [REPLACEMENT]

pub(crate) async fn prepare(run: &Run, document: &Document, environment: &Name, host: &Host, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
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
            super::ensure_idle(&state)?;
            let machine_address = Address::from(machine);
            let recorded = address(machine.name());
            let record = state.record(&recorded);
            let underway = record.and_then(|record| record.current.as_ref());
            let pending = record.and_then(|record| record.open());
            let prior = pending.or(underway).map(|request| serde_path_to_error::deserialize::<_, Lost>(&request.work)).transpose()?;
            let held = match state.held(&machine_address)? {
                Some(held) if held.owner.is_some() => held,
                None if prior.is_some() => return ready(&state, named),
                _ => return Err(refused(machine, "has no recorded supplier machine that the environment owns")),
            };
            let mut losses = prior.unwrap_or_else(|| Lost { previous: held.clone(), store: None, data: BTreeMap::new() });
            losses.require_store(named)?;
            (pending.is_none() || held == losses.previous).ok_or_else(|| refused(machine, "its supplier identity changed during recovery"))?;
            let account = operator.accounts.compute(&declared.capacity, None).await?;
            if servers::current(account.machines(), &held).await?.is_some() {
                return (underway.is_some() && pending.is_none() && losses.previous != held).ok_or_else(|| refused(machine, "its recorded server still exists at the supplier"));
            }
            state
                .record(&machine_address)
                .is_none_or(|allocation| allocation.open().is_none() && allocation.abandoned.is_empty())
                .ok_or_else(|| refused(machine, "resolve its unfinished supplier operations before replacing it"))?;
            losses.previous = held;
            let instances = placement(document, named, &state.native())?.resources.instances;
            let Sources { services, data } = sources(&state, named, &instances, &losses, Some(machine.name()))?;
            let select = !data.is_empty();
            (!select || pending.is_none()).ok_or_else(|| refused(machine, "the data requiring recovery changed while its archive reservations were pending"))?;
            lost(&state).try_for_each(|entry| {
                let (address, _, other) = entry?;
                other.require_store(named)?;
                let claimed = address != &recorded && other.data.keys().any(|held| data.contains_key(held));
                (!claimed).ok_or_else(|| refused(machine, format_args!("its lost data is already reserved by {address}")))
            })?;
            let selecting = (select || !losses.data.is_empty()).then_some(async {
                let policy = named.backup.as_ref().ok_or_else(|| refused(machine, "its lost data needs an archive destination"))?;
                let repository = super::repository(&document.backend, environment, &policy.store, &operator.accounts).await?;
                super::check_lock(&repository, policy).await?;
                losses.store = Some(policy.store.clone());
                losses.select(run, &repository, &state, data).await?;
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
                    next.volumes.0.retain(|point, volume| point.replica.machine.as_ref() != Some(machine.name()) || volume.disk().is_some());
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
        let active = held.open().or(held.current.as_ref())?;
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
        let replaced = losses.data.is_empty() && state.held(&machine.clone().into())?.is_some_and(|current| current != losses.previous);
        Ok::<_, DeploymentError>(replaced.then(|| address.clone()))
    });
    let completed = completed.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    completed.iter().for_each(|address| drop(state.records.remove(address)));
    Ok(())
}

pub(super) fn pins(state: &Snapshot) -> Result<Pins, DeploymentError> {
    let losses = lost(state).map(|entry| entry.map(|(_, request, losses)| losses.data.into_iter().map(move |(data, pin)| (data, (request, pin)))));
    Ok(Pins(losses.process_results(|losses| losses.flatten().collect())?))
}

pub(super) fn reservations(state: &Snapshot) -> Result<BTreeSet<Uuid>, DeploymentError> { lost(state).map(|entry| entry.map(|(_, request, _)| request)).collect() }

pub(crate) fn databases_awaiting(state: &Snapshot) -> Result<BTreeSet<Database>, DeploymentError> {
    let pins = pins(state)?;
    let current = pins.homes(state).filter(|(owner, _)| owner.kind() == Kind::Database).map(|(_, (instance, name))| Database { instance: instance.clone(), name: name.to_owned() });
    Ok(pins.0.keys().filter_map(Data::database).cloned().chain(current).collect())
}

pub(crate) fn awaiting(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    let pins = pins(state)?;
    let lost = pins.0.keys().filter_map(|data| match data {
        Data::Database(Database { instance, name }) | Data::Keys { instance, namespace: name } | Data::Bucket { instance, name, .. } => Some((instance, name.as_str())),
        Data::Volume(_) => None,
    });
    let objects = lost.chain(pins.homes(state).map(|(_, object)| object));
    let readers = objects.flat_map(|(instance, name)| super::readers(state, instance, name)).cloned().collect::<BTreeSet<_>>();
    Ok(pins.into_owners().chain(readers).collect())
}

// --- [RESTORED_SOURCES]

pub(super) async fn recovered(claim: &Claim, repository: &Repository, data: &BTreeSet<&Data>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let remaining = stream::iter(lost(&state)).and_then(async |(address, request, mut held)| {
        state.record(address).is_none_or(|record| record.open().is_none()).ok_or_else(|| refused(address, "finish replacing the lost machine before restoring its data"))?;
        let archives = held.data.extract_if(.., |source, _| data.contains(source)).map(|(_, pin)| pin.archive).collect::<Vec<_>>();
        if archives.is_empty() {
            return Ok(None);
        }
        let work = (!held.data.is_empty()).then(|| serde_json::to_value(held)).transpose()?;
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
                let current = next.records.get_mut(address).and_then(|record| record.current.as_mut()).filter(|current| current.id == request);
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
