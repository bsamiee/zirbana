use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::{Repository, Selection};
use zirbana_placement::services::{Instance, ServicePlacement};

use super::data::{self, Contents, Declared, declared};
use super::recovery::server::LastReturn;
use super::refused;
use crate::DeploymentError;
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::{AwaitedArchive, AwaitedSource, Condition, Evidence, Fenced};
use crate::state::record::{Engine, Location, Member};
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{Data, Database, Selector};
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::lifecycle::{MachineOperation, OpenOperation, Successor};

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
        self.0.keys().any(|awaited| Selector::from(*awaited) == Selector::from(data) || is_same_bucket(awaited))
    }

    pub(super) fn require_store(&self, environment: &Id<{ Kind::Environment }>, store: Option<&Store>) -> Result<(), DeploymentError> {
        let store = store.map(|store| Withheld::from(store.clone()));
        self.0.values().all(|awaited| Some(&awaited.store) == store.as_ref()).ok_or_else(|| refused(environment, "restore from the archive store used to replace its machine"))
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

fn storage(state: &Snapshot, server: &Name) -> Address {
    let address = state.services.address(server);
    let mounted = || state.record(&address.child(Segment::Runtime))?.current.as_ref()?.dependencies.iter().find(|dependency| dependency.kind() == Kind::Volume).cloned();
    state.service_volumes(server).next().map(VolumeEntry::owner).or_else(mounted).unwrap_or(address)
}

// --- [RESERVATIONS]

pub(super) fn reservations(state: &Snapshot) -> BTreeSet<Uuid> {
    let reserving = state.operations.values().filter_map(OpenOperation::of).filter(|open| matches!(open.operation, MachineOperation::Loss(_))).map(|open| open.request.id);
    Awaited::of(state).iter().map(|(_, awaited)| awaited.reservation).chain(reserving).collect()
}

impl Operator<'_> {
    pub(crate) fn require_archives(&self, state: &Snapshot, instances: &[Instance<impl ServicePlacement>]) -> Result<(), DeploymentError> {
        let awaited = Awaited::of(state);
        if awaited.is_empty() {
            return Ok(());
        }
        awaited.require_store(&self.environment.id, self.environment.backup.as_ref().map(|policy| &policy.store))?;
        self.held_data(state, instances, []).map(drop)
    }

    fn held_data<'state>(
        &self,
        state: &'state Snapshot,
        instances: &[Instance<impl ServicePlacement>],
        lost: impl IntoIterator<Item = &'state Name>,
    ) -> Result<BTreeMap<Data, BTreeSet<Address>>, DeploymentError> {
        let awaited = Awaited::of(state);
        let local = self.environment.volumes.iter().filter(|volume| volume.storage.is_none()).map(|volume| Address::from(&volume.id)).collect::<BTreeSet<_>>();
        let is_same = |server: &Name| {
            let (stored, held) = (storage(state, server), state.services.instances.get(server).and_then(|held| held.ownership.as_deref()));
            let mut declared = instances.iter().filter(|instance| instance.name() == server);
            let is_placed = declared.any(|instance| {
                let volume = instance.volume.as_ref().map_or_else(|| instance.address(), Address::from);
                volume == stored && held.is_some_and(|held| held.is_of(instance, instance.hosting.engine()))
            });
            is_placed && (stored.kind() != Kind::Volume || local.contains(&stored))
        };
        let servers = awaited.0.keys().filter_map(|data| data.instance()).chain(lost).collect::<BTreeSet<_>>();
        let changed = servers.into_iter().filter(|server| !is_same(server)).map(|server| refused(state.services.address(server), "its lost data needs the same engine and storage as before"));
        let is_held = |source: &Declared<'_, _>| match (&source.data, source.share) {
            (Data::KeyValue(_), _) | (_, None) => true,
            (_, Some((instance, share))) => state.services.home(&source.owner) == Some((instance.name(), share.object())),
        };
        let sources = data::sources(declared(instances, local.iter().cloned()).filter(|source| !source.is_read() && source.data.covered(state) && is_held(source)));
        let is_kept = |(data, archive): &(&Data, &AwaitedArchive)| sources.get(*data) == Some(&archive.owners) && archive.source.archive().is_none_or(|archive| data.subject(state) == archive.subject);
        let moved = awaited.iter().filter(|awaited| !is_kept(awaited)).map(|(data, _)| refused(data, "its owners or its archive history changed after its machine was lost"));
        DeploymentError::all(changed.chain(moved))?;
        Ok(sources)
    }

    fn lost_data(&self, state: &Snapshot, machine: &Name, abandoned: &BTreeSet<Address>) -> Result<BTreeMap<Data, BTreeSet<Address>>, DeploymentError> {
        let instances = placement(self.document, self.environment, &state.native())?.resources.instances;
        let is_here = |volume: VolumeEntry<'_>| volume.local_machine() == Some(machine);
        let servers = state.services.instances.iter().filter(|(name, _)| state.loses_data(name, is_here)).map(|(name, held)| (&name.0, held)).collect::<BTreeMap<_, _>>();
        let served = state.services.instances.keys().map(|server| storage(state, server)).collect::<BTreeSet<_>>();
        let volumes = state.volumes.local_to(machine).map(VolumeEntry::owner).filter(|owner| !served.contains(owner)).collect::<BTreeSet<_>>();
        let sources = self.held_data(state, &instances, servers.keys().copied())?;

        // --- [UNCOVERED]

        let is_abandoned = |owner: &Address| abandoned.iter().any(|abandoned| abandoned.contains(owner));
        let archived = sources.values().flatten().collect::<BTreeSet<_>>();
        let read = instances.iter().filter_map(|instance| Some((instance, servers.get(instance.name())?.ownership.as_deref()?))).filter(|(_, held)| !matches!(held.engine, Engine::KeyValue(_)));
        let read = read.flat_map(|(instance, held)| instance.shares.iter().filter(move |share| share.is_read() && !held.shares.contains_key(share.object())).map(|share| share.owner.clone()));
        let required = servers.iter().flat_map(|(name, held)| held.data(name)).chain(read).chain(volumes.iter().cloned());
        let uncovered = required.filter(|owner| !archived.contains(owner) && !is_abandoned(owner));
        DeploymentError::all(uncovered.map(|owner| refused(owner, "its data on the lost machine has no archive. Give it up with `--abandon`, or bring the machine back")))?;
        let awaited = Awaited::of(state);
        let is_lost = |data: &Data| data.instance().map_or_else(|| data.owner().is_some_and(|owner| volumes.contains(owner)), |server| servers.contains_key(server));
        Ok(sources.into_iter().filter(|(data, owners)| is_lost(data) && awaited.archive(data).is_none() && !owners.iter().any(is_abandoned)).collect())
    }

    pub(crate) async fn select_archives(
        &self,
        state: &Snapshot,
        machine: &Id<{ Kind::Machine }>,
        abandoned: &BTreeSet<Address>,
    ) -> Result<Option<(Repository, BTreeMap<Data, Selected>)>, DeploymentError> {
        let data = self.lost_data(state, machine.name(), abandoned)?;
        if data.is_empty() {
            return Ok(None);
        }
        let policy = self.environment.backup.as_ref().ok_or_else(|| refused(machine, "holds data that no archive has. Give it up with `--abandon`, or bring the machine back"))?;
        let repository = self.archive_folder(ArchiveFolder::Backups, &policy.store).await?;
        super::check_lock(&repository, policy).await?;
        let servers = data.keys().filter_map(Data::database).map(|database| database.instance.0.clone()).collect::<BTreeSet<_>>();
        let recoverable = self.newest_recoveries(state, |instance| servers.contains(instance)).await?;
        let selecting = stream::iter(data).map(async |(data, owners)| {
            let subject = data.subject(state);
            let archive = repository.select(&subject, &Selection::Latest).await?;
            let recovered = data.database().and_then(|database| {
                let (newest, until) = recoverable.get(&database.instance.0)?;
                let last = LastReturn::of(state, &database.instance).filter(|last| newest.timeline() < last.timeline);
                let is_passed = archive.as_ref().is_some_and(|archive| last.as_ref().map_or(archive.captured > *until, |last| last.ended.is_some_and(|ended| archive.captured > ended)));
                (!is_passed).then(|| last.map_or_else(|| (newest.clone(), *until), |last| (last.recovery, last.until)))
            });
            let source = match (recovered, archive) {
                (Some((recovery, until)), _) => AwaitedSource::Continuous { recovery, until },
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
        let selected = selecting.buffered(self.run.parallel.get()).try_collect().await?;
        Ok(Some((repository, selected)))
    }
}

impl Claimed<'_> {
    pub(crate) async fn reserve_archives(&self, machine: &Id<{ Kind::Machine }>, abandoned: &BTreeSet<Address>, reservation: Uuid) -> Result<(), DeploymentError> {
        let Some((repository, selected)) = self.select_archives(&self.state(), machine, abandoned).await? else { return Ok(()) };
        self.reserve(selected.values().filter_map(|selected| selected.source.archive()), &repository, reservation).await?;
        let awaited = selected.into_iter().map(|(data, Selected { store, source, owners })| (data, AwaitedArchive { reservation, store, source, owners }));
        let recording = self.claim.update(|draft| {
            draft.conditions.entry(machine.clone()).or_default().awaiting.extend(awaited);
            Ok(())
        });
        recording.await
    }

    pub(crate) async fn withdraw_archives(&self, reservation: Uuid) -> Result<(), DeploymentError> {
        let (state, policy) = (self.state(), self.environment.backup.as_ref());
        let is_here = |awaited: &AwaitedArchive| policy.is_some_and(|policy| awaited.store == Withheld::from(policy.store.clone()));
        let withdrawn = Awaited::of(&state);
        let (here, elsewhere): (BTreeMap<_, _>, BTreeMap<_, _>) = withdrawn.iter().filter(|(_, awaited)| awaited.reservation == reservation).partition(|(_, awaited)| is_here(awaited));
        if let Some(policy) = policy.filter(|_| !here.is_empty()) {
            self.settle_archives(&self.archive_folder(ArchiveFolder::Backups, &policy.store).await?, &here.into_keys().collect()).await?;
        }
        self.clear_awaited(&elsewhere.into_keys().collect()).await
    }

    pub(super) async fn settle_archives(&self, repository: &Repository, data: &BTreeSet<&Data>) -> Result<(), DeploymentError> {
        let state = self.state();
        let settled = Awaited::of(&state).iter().filter(|(source, _)| data.contains(source)).filter_map(|(_, awaited)| Some((awaited.reservation, awaited.source.archive()?))).into_group_map();
        stream::iter(&settled).map(Ok).try_for_each(async |(&reservation, archives)| self.release(archives.iter().copied(), repository, reservation).await).await?;
        self.clear_awaited(data).await
    }

    async fn clear_awaited(&self, data: &BTreeSet<&Data>) -> Result<(), DeploymentError> {
        let recording = self.claim.update(|draft| {
            draft.conditions.values_mut().for_each(|condition| condition.awaiting.retain(|source, _| !data.contains(source)));
            Ok(())
        });
        recording.await
    }

    // --- [SERVER]

    pub(crate) async fn forget_server(&self, machine: &Id<{ Kind::Machine }>, successor: Option<&Successor>) -> Result<(), DeploymentError> {
        let (state, name, address) = (self.state(), machine.name(), Address::from(machine));
        let gone = state.server(machine).map(|server| Fenced { evidence: Evidence::Gone { server: server.identity.id.clone() }, at: Timestamp::now() });
        let clusters = iter::chain(&self.environment.clusters, state.declared.iter().flat_map(|environment| &environment.clusters)).filter(|cluster| cluster.members().any(|member| member == machine));
        let fences = clusters.filter_map(|cluster| Some((Address::from(&cluster.id).child(Segment::Machine(name.clone())), gone.clone()?))).collect::<BTreeMap<_, _>>();
        let is_here = |volume: VolumeEntry<'_>| volume.local_machine() == Some(name);
        let services =
            state.services.instances.keys().filter(|instance| state.service_volumes(instance).any(is_here)).map(|instance| (instance, state.loses_data(instance, is_here))).collect::<BTreeMap<_, _>>();
        let forgetting = self.claim.update(|draft| {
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
}
