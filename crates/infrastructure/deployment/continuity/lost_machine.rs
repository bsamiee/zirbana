use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::{Repository, Selection};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_provisioning::record::Record;

use super::data::{self, Contents, declared};
use super::{archiving, refused};
use crate::DeploymentError;
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::availability::{AwaitedArchive, AwaitedSource, Condition, Evidence, Fenced};
use crate::state::record::{Engine, Location, Member};
use crate::state::volumes::VolumeEntry;
use crate::state::work::Work;
use crate::state::work::continuity::{Data, Database};
use crate::state::work::lifecycle::Successor;
use crate::state::work::machines::MachineOrder;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Awaited<'state>(BTreeMap<&'state Data, &'state AwaitedArchive>);

impl<'state> Awaited<'state> {
    pub(crate) fn of(state: &'state Snapshot) -> Self { Self(state.conditions.values().flat_map(|condition| &condition.awaiting).collect()) }

    pub(crate) const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(super) fn archive(&self, data: &Data) -> Option<&'state AwaitedArchive> { self.0.get(data).copied() }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&'state Data, &'state AwaitedArchive)> { self.0.iter().map(|(&data, &archive)| (data, archive)) }

    pub(super) fn owners(&self) -> impl Iterator<Item = &'state Address> { self.0.values().flat_map(|awaited| &awaited.owners) }

    fn homes(&self, state: &'state Snapshot) -> impl Iterator<Item = (&'state Address, (&'state Name, &'state str))> { self.owners().filter_map(|owner| Some((owner, state.services.home(owner)?))) }

    pub(super) fn includes(&self, data: &Data) -> bool {
        let is_same_bucket = |awaited: &Data| match (awaited, data) {
            (Data::Bucket { instance, name, .. }, Data::Bucket { instance: server, name: object, writable: false, .. }) => (instance, name) == (server, object),
            _ => false,
        };
        self.0.contains_key(data) || self.0.keys().any(|awaited| is_same_bucket(awaited))
    }

    pub(crate) fn require_store(&self, named: &Environment) -> Result<(), DeploymentError> {
        let is_declared = self.is_empty() || named.backup.as_ref().is_some_and(|policy| self.is_at(&policy.store));
        is_declared.ok_or_else(|| refused(&named.id, "restore from the archive store used to replace its machine"))
    }

    pub(super) fn is_at(&self, store: &Store) -> bool {
        let store = Withheld::from(store.clone());
        self.0.values().all(|awaited| awaited.store == store)
    }

    pub(crate) fn databases(&self, state: &Snapshot) -> BTreeSet<Database> {
        let current = self.homes(state).filter(|(owner, _)| owner.kind() == Kind::Database).map(|(_, (instance, name))| Database { instance: instance.clone().into(), name: name.to_owned() });
        self.0.keys().filter_map(|data| data.database()).cloned().chain(current).collect()
    }

    pub(crate) fn addresses(&self, state: &Snapshot) -> BTreeSet<Address> {
        let lost = self.0.keys().filter_map(|data| match data {
            Data::Database(Database { instance, name }) | Data::Keys { instance, namespace: name } | Data::Bucket { instance, name, .. } => Some((&instance.0, name.as_str())),
            Data::KeyValue(_) | Data::Volume(_) => None,
        });
        let objects = lost.chain(self.homes(state).map(|(_, object)| object));
        objects.flat_map(|(instance, name)| super::readers(state, instance, name)).chain(self.owners()).cloned().collect()
    }
}

pub(crate) struct Selected {
    store: Withheld<Store>,
    pub(crate) source: AwaitedSource,
    owners: BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COVERAGE]

pub(crate) fn require_placement(state: &Snapshot, named: &Environment, instances: &[Instance<impl ServicePlacement>]) -> Result<(), DeploymentError> {
    let awaited = Awaited::of(state);
    if awaited.is_empty() { Ok(()) } else { sources(state, named, instances, &awaited, None).map(drop) }
}

fn sources(
    state: &Snapshot,
    named: &Environment,
    instances: &[Instance<impl ServicePlacement>],
    awaited: &Awaited<'_>,
    machine: Option<(&Name, &BTreeSet<Address>)>,
) -> Result<BTreeMap<Data, BTreeSet<Address>>, DeploymentError> {
    let is_abandoned = |owner: &Address| machine.is_some_and(|(_, abandoned)| abandoned.iter().any(|abandoned| abandoned.contains(owner)));
    let lost_here = |on: Option<&Name>| machine.is_some_and(|(name, _)| on == Some(name));
    let has_lost = |instance: &Name| state.loses_data(instance, |volume| lost_here(volume.local_machine()));
    let pending = awaited.0.keys().filter_map(|data| data.instance()).collect::<BTreeSet<_>>();
    let volumes = state
        .services
        .instances
        .keys()
        .map(|name| &name.0)
        .filter_map(|name| match state.service_volumes(name).next() {
            Some(volume) => (has_lost(name) || (pending.contains(name) && volume.local_machine().is_some())).then(|| (name, volume.owner())),
            None if pending.contains(name) => {
                let server = state.services.address(name);
                let runtime = state.record(&server.child(Segment::Runtime)).and_then(|record| record.current.as_ref());
                let mounted = runtime.and_then(|request| request.dependencies.iter().find(|dependency| dependency.kind() == Kind::Volume));
                Some((name, mounted.cloned().unwrap_or(server)))
            }
            None => None,
        })
        .collect::<BTreeMap<_, _>>();
    let local = named.volumes.iter().filter(|volume| volume.storage.is_none()).map(|volume| Address::from(&volume.id)).collect::<BTreeSet<_>>();
    let is_whole = |engine: &Engine| matches!(engine, Engine::KeyValue(_));
    let services = volumes.keys().copied().filter(|name| has_lost(name)).collect::<BTreeSet<_>>();
    let shares = volumes
        .iter()
        .map(|(&name, volume)| {
            let held = state.services.stored(name)?.ownership()?;
            let server = instances.iter().find(|instance| {
                instance.name() == name
                    && instance.hosting.engine() == Some(ServiceEngine::from(&held.engine))
                    && instance.category == held.category
                    && instance.address() == state.services.address(name)
                    && (volume.kind() != Kind::Volume || local.contains(volume))
                    && instance.volume.as_ref().map_or_else(|| instance.address(), Address::from) == *volume
                    && (!is_whole(&held.engine) || instance.shares.iter().all(|share| share.is_read() || held.shares.get(share.object()) == Some(&share.owner)))
            });
            let server = server.ok_or_else(|| refused(volume, "its lost service needs the same engine, storage and writable sources"))?;
            let individual = services.contains(name) && !is_whole(&held.engine);
            let unsupported = server.shares.iter().filter(|share| individual && share.is_read() && !held.shares.contains_key(share.object()));
            DeploymentError::all(unsupported.map(|share| refused(&share.owner, format_args!("its existing object {} on {name} has no writable archive source", share.object()))))?;
            (!held.shares.is_empty()).then_some((name, &held.shares)).ok_or_else(|| refused(volume, "its lost service has no writable archive source"))
        })
        .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let owns = |instance: &Name, native: &str, owner: &Address| shares.get(instance).and_then(|shares| shares.get(native)) == Some(owner);
    let covered = state.services.instances.keys().flat_map(|name| state.service_volumes(name)).map(VolumeEntry::owner).chain(volumes.values().cloned()).collect::<BTreeSet<_>>();
    let unassigned = machine.into_iter().flat_map(|(name, _)| state.volumes.local_to(name)).map(VolumeEntry::owner);
    let unassigned = unassigned.filter(|owner| !covered.contains(owner)).collect::<BTreeSet<_>>();
    let writable = declared(instances, local).filter(|source| {
        source.data.covered(state)
            && match source.share {
                Some((instance, share)) => !share.is_read() && owns(instance.name(), share.object(), &source.owner),
                None => unassigned.contains(&source.owner) || awaited.0.contains_key(&source.data),
            }
    });
    let groups = data::sources(writable);
    let represented = groups.values().flatten().collect::<BTreeSet<_>>();
    let lost_shares = shares.iter().filter(|(name, _)| services.contains(*name)).flat_map(|(_, shares)| shares.values());
    let required = unassigned.iter().chain(lost_shares).chain(awaited.0.keys().filter_map(|data| data.owner()));
    let uncovered = required
        .filter(|owner| !represented.contains(owner) && !is_abandoned(owner))
        .map(|owner| refused(owner, "its data on the lost machine has no archive. Give it up with `--abandon`, or bring the machine back"));
    let changed = awaited.iter().filter(|(data, archive)| groups.get(*data) != Some(&archive.owners)).map(|(data, _)| refused(data, "its lost ownership changed"));
    let moved =
        awaited.iter().filter(|(data, awaited)| awaited.source.archive().is_some_and(|archive| data.subject(state) != archive.subject)).map(|(data, _)| refused(data, "its archive history changed"));
    DeploymentError::all(uncovered.chain(changed).chain(moved))?;
    let is_lost = |data: &Data, owners: &BTreeSet<Address>| !awaited.0.contains_key(data) && data.instance().is_none_or(|instance| services.contains(instance)) && !owners.iter().any(is_abandoned);
    Ok(groups.into_iter().filter(|(data, owners)| is_lost(data, owners)).collect())
}

// --- [ARCHIVES]

pub(super) fn reservations(state: &Snapshot) -> BTreeSet<Uuid> {
    let reserving = state.operations.values().filter_map(Record::open).filter(|request| matches!(request.work, Work::MachineLoss(_))).map(|request| request.id);
    Awaited::of(state).iter().map(|(_, awaited)| awaited.reservation).chain(reserving).collect()
}

pub(crate) async fn select(
    run: &Run,
    operator: &Operator<'_>,
    state: &Snapshot,
    machine: &Id<{ Kind::Machine }>,
    abandoned: &BTreeSet<Address>,
) -> Result<Option<(Repository, BTreeMap<Data, Selected>)>, DeploymentError> {
    let named = operator.environment.ok_or_else(|| refused(machine, "belongs to no named environment"))?;
    let instances = placement(operator.document, named, &state.native())?.resources.instances;
    let data = sources(state, named, &instances, &Awaited::of(state), Some((machine.name(), abandoned)))?;
    if data.is_empty() {
        return Ok(None);
    }
    let policy = named.backup.as_ref().ok_or_else(|| refused(machine, "holds data that no archive has. Give it up with `--abandon`, or bring the machine back"))?;
    let repository = super::repository(&operator.document.backend, named.id.name(), &policy.store, &operator.accounts).await?;
    super::check_lock(&repository, policy).await?;
    let servers = data.keys().filter_map(Data::database).map(|database| database.instance.0.clone()).collect::<BTreeSet<_>>();
    let recoverable = archiving::newest(run, operator, named, state, |instance| servers.contains(instance)).await?;
    let selecting = stream::iter(data).map(async |(data, owners)| {
        let subject = data.subject(state);
        let archive = repository.select(&subject, &Selection::Latest).await?;
        let recovered = data.database().and_then(|database| recoverable.get(&database.instance.0)).filter(|(_, until)| archive.as_ref().is_none_or(|archive| archive.captured <= *until));
        let source = match (recovered, archive) {
            (Some((recovery, until)), _) => AwaitedSource::Continuous { recovery: recovery.clone(), until: *until },
            (None, Some(archive)) => {
                let engine = data.instance().map(|instance| Ok::<_, DeploymentError>(&state.services.stored(instance)?.ownership()?.engine)).transpose()?;
                let contents = archive.read_description::<Contents>()?;
                contents.require(&data)?;
                engine.is_none_or(|engine| contents.is_from(engine)).ok_or_else(|| refused(&data, "its latest archive was made by another engine"))?;
                contents.image().transpose()?;
                AwaitedSource::Archive(archive)
            }
            (None, None) => return Err(refused(&subject, "has no archive that is kept. Give it up with `--abandon`, or bring the machine back")),
        };
        Ok::<_, DeploymentError>((data, Selected { store: policy.store.clone().into(), source, owners }))
    });
    let selected = selecting.buffered(run.parallel.get()).try_collect().await?;
    Ok(Some((repository, selected)))
}

pub(crate) async fn reserve(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Id<{ Kind::Machine }>, abandoned: &BTreeSet<Address>, reservation: Uuid) -> Result<(), DeploymentError> {
    let Some((repository, selected)) = select(run, operator, &claim.state(), machine, abandoned).await? else { return Ok(()) };
    super::reserve(selected.values().filter_map(|selected| selected.source.archive()), claim, &repository, reservation, run.parallel).await?;
    let awaited = selected.into_iter().map(|(data, Selected { store, source, owners })| (data, AwaitedArchive { reservation, store, source, owners }));
    let recording = claim.update(|draft| {
        draft.conditions.entry(machine.clone()).or_default().awaiting.extend(awaited);
        Ok(())
    });
    recording.await
}

pub(crate) async fn withdraw(run: &Run, operator: &Operator<'_>, claim: &Claim, reservation: Uuid) -> Result<(), DeploymentError> {
    let state = claim.state();
    let withdrawn = Awaited::of(&state).iter().filter(|(_, awaited)| awaited.reservation == reservation).map(|(data, _)| data).collect::<BTreeSet<_>>();
    let policy = operator.environment.and_then(|named| Some((named.id.name(), named.backup.as_ref()?)));
    let is_here = |data: &&Data| policy.is_some_and(|(_, policy)| Awaited::of(&state).archive(data).is_some_and(|awaited| awaited.store == Withheld::from(policy.store.clone())));
    let (here, elsewhere): (BTreeSet<_>, BTreeSet<_>) = withdrawn.into_iter().partition(is_here);
    if let Some((environment, policy)) = policy.filter(|_| !here.is_empty()) {
        let repository = super::repository(&operator.document.backend, environment, &policy.store, &operator.accounts).await?;
        settle(claim, &repository, &here, run.parallel).await?;
    }
    clear(claim, &elsewhere).await
}

async fn clear(claim: &Claim, data: &BTreeSet<&Data>) -> Result<(), DeploymentError> {
    let recording = claim.update(|draft| {
        draft.conditions.values_mut().for_each(|condition| condition.awaiting.retain(|source, _| !data.contains(source)));
        Ok(())
    });
    recording.await
}

pub(super) async fn settle(claim: &Claim, repository: &Repository, data: &BTreeSet<&Data>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let settled = Awaited::of(&state).iter().filter(|(source, _)| data.contains(source)).filter_map(|(_, awaited)| Some((awaited.reservation, awaited.source.archive()?))).into_group_map();
    stream::iter(&settled).map(Ok).try_for_each(async |(&reservation, archives)| super::release(archives.iter().copied(), claim, repository, reservation, bound).await).await?;
    clear(claim, data).await
}

// --- [SERVER]

pub(crate) async fn forget(claim: &Claim, named: &Environment, machine: &Id<{ Kind::Machine }>, successor: Option<&Successor>) -> Result<(), DeploymentError> {
    let (state, name, address) = (claim.state(), machine.name(), Address::from(machine));
    let gone = state.outputs::<MachineOrder>(&address).map(|order| Fenced { evidence: Evidence::Gone { server: order.object.identity.id.clone() }, at: Timestamp::now() });
    let clusters = iter::chain(&named.clusters, state.declared.iter().flat_map(|environment| &environment.clusters)).filter(|cluster| cluster.members().any(|member| member == machine));
    let fences = clusters.filter_map(|cluster| Some((Address::from(&cluster.id).child(Segment::Machine(name.clone())), gone.clone()?))).collect::<BTreeMap<_, _>>();
    let is_here = |volume: VolumeEntry<'_>| volume.local_machine() == Some(name);
    let services =
        state.services.instances.keys().filter(|instance| state.service_volumes(instance).any(is_here)).map(|instance| (instance, state.loses_data(instance, is_here))).collect::<BTreeMap<_, _>>();
    let forgetting = claim.update(|draft| {
        draft.volumes.lose(name);
        draft.hosts.remove(name);
        let awaiting = draft.conditions.remove(name).map_or_default(|condition| condition.awaiting);
        let condition = Some(Condition { fences, awaiting, ..Condition::default() }).filter(|condition| *condition != Condition::default());
        draft.conditions.extend(condition.map(|condition| (machine.clone(), condition)));
        draft.records.retain(|recorded, _| !address.contains(recorded));
        draft.forget_mounts(name);
        draft.services.instances.values_mut().for_each(|held| _ = held.poolers.remove(&Location::from(Some(machine))));
        draft.services.instances.iter_mut().filter_map(|(instance, held)| Some((held, *services.get(instance)?))).for_each(|(instance, is_gone)| {
            if let Some(Engine::Postgres(cluster)) = instance.ownership.as_deref_mut().map(|held| &mut held.engine).filter(|_| is_gone) {
                *cluster = None;
            }
            instance.members.entry(Location::from(Some(machine))).and_modify(Member::forget_data);
        });
        successor.into_iter().for_each(|successor| successor.take_place(machine, draft));
        Ok(())
    });
    forgetting.await
}
