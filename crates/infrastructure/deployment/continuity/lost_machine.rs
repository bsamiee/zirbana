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
use zirbana_compute::fencing;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Instance, ServicePlacement};

use super::Archives;
use super::data::{self, Contents, Declared, declared};
use crate::DeploymentError;
use crate::clusters::k3s::member_address;
use crate::definition::disclosure::Withheld;
use crate::operator::{Claimed, Operator};
use crate::state::availability::{AwaitedArchive, AwaitedSource, Condition, Evidence, Fenced};
use crate::state::record::{Location, Member};
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{Data, Database};
use crate::state::work::lifecycle::{MachineOperation, OpenOperation, Successor};
use crate::state::{Snapshot, is_mounted_on};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [AWAITED_DATA]

impl Snapshot {
    pub(crate) fn awaits_archives(&self) -> bool { self.awaited_archives().next().is_some() }

    pub(crate) fn awaited_databases(&self) -> BTreeSet<Database> {
        let current = self.awaited_shares().filter(|(owner, _)| owner.kind() == Kind::Database).map(|(_, (instance, name))| Database { instance: instance.clone().into(), name: name.to_owned() });
        self.awaited_archives().filter_map(|(data, _)| data.database()).cloned().chain(current).collect()
    }

    pub(crate) fn awaited_addresses(&self) -> BTreeSet<Address> {
        let objects = self.awaited_archives().filter_map(|(data, _)| data.object()).chain(self.awaited_shares().map(|(_, object)| object));
        objects.flat_map(|(instance, name)| super::readers(self, instance, name)).chain(self.awaited_archives().flat_map(|(_, awaited)| &awaited.owners)).cloned().collect()
    }

    pub(super) fn awaited_archives(&self) -> impl Iterator<Item = (&Data, &AwaitedArchive)> { self.conditions.values().flat_map(|condition| &condition.awaiting) }
    pub(super) fn awaited_archive(&self, data: &Data) -> Option<&AwaitedArchive> { self.conditions.values().find_map(|condition| condition.awaiting.get(data)) }

    fn awaited_shares(&self) -> impl Iterator<Item = (&Address, (&Name, &str))> {
        self.awaited_archives().flat_map(|(_, awaited)| &awaited.owners).filter_map(|owner| Some((owner, self.services.home(owner)?)))
    }
}

// --- [SELECTION]

impl Operator<'_> {
    pub(crate) fn require_archives(&self, state: &Snapshot, instances: &[Instance<impl ServicePlacement>]) -> Result<(), DeploymentError> {
        self.require_awaited(state, self.environment.backup.as_ref().map(|policy| &policy.store))?;
        self.held_data(state, instances, []).map(drop)
    }

    pub(super) fn require_awaited(&self, state: &Snapshot, store: Option<&Store>) -> Result<(), DeploymentError> {
        let store = store.map(|store| Withheld::from(store.clone()));
        let is_here = state.awaited_archives().all(|(_, awaited)| Some(&awaited.store) == store.as_ref());
        is_here.ok_or_else(|| DeploymentError::refused(&self.environment.id, "restore from the archive store used to replace its machine"))
    }

    pub(crate) async fn select_archives(
        &self,
        state: &Snapshot,
        machine: &Id<{ Kind::Machine }>,
        abandoned: &BTreeSet<Address>,
    ) -> Result<BTreeMap<Data, (AwaitedSource, BTreeSet<Address>)>, DeploymentError> {
        let data = self.lost_data(state, machine.name(), abandoned)?;
        if data.is_empty() {
            return Ok(BTreeMap::new());
        }
        let policy = self.environment.backup.as_ref().ok_or_else(|| DeploymentError::refused(machine, "holds data that no archive has. Give it up with `--abandon`, or bring the machine back"))?;
        let archives = Archives::new(self, policy);
        archives.require_lock().await?;
        let repository = archives.repository().await?;
        let servers = data.keys().filter_map(Data::database).map(|database| database.instance.0.clone()).collect::<BTreeSet<_>>();
        let recoverable = self.newest_recoveries(state, |instance| servers.contains(instance)).await?;
        let selecting = stream::iter(data).map(async |(data, owners)| {
            let subject = data.subject(state);
            let archive = repository.find(&subject, &Selection::Latest).await?;
            let recovered = data.database().and_then(|database| {
                let recovery = recoverable.get(&database.instance.0)?;
                let newest = || (AwaitedSource::Continuous { recovery: recovery.clone() }, Some(recovery.until()));
                let (source, ended) = state.last_return(&database.instance, recovery).unwrap_or_else(newest);
                let is_passed = ended.zip(archive.as_ref()).is_some_and(|(ended, archive)| archive.captured > ended);
                (!is_passed).then_some(source)
            });
            let source = match (recovered, archive) {
                (Some(source), _) => source,
                (None, Some(archive)) => {
                    let engine = data.instance().map(|instance| Ok::<_, DeploymentError>(state.services.stored(instance)?.ownership()?.engine)).transpose()?;
                    let contents = Contents::of(&archive, &data)?;
                    engine.is_none_or(|engine| contents.is_from(engine)).ok_or_else(|| DeploymentError::refused(&data, "its latest archive was made by another engine"))?;
                    contents.image().transpose()?;
                    AwaitedSource::Archive(archive)
                }
                (None, None) => return Err(DeploymentError::refused(&subject, "has no archive that is kept. Give it up with `--abandon`, or bring the machine back")),
            };
            Ok::<_, DeploymentError>((data, (source, owners)))
        });
        selecting.buffered(self.run.parallel.get()).try_collect().await
    }

    fn held_data<'state>(
        &self,
        state: &'state Snapshot,
        instances: &[Instance<impl ServicePlacement>],
        lost: impl IntoIterator<Item = &'state Name>,
    ) -> Result<BTreeMap<Data, BTreeSet<Address>>, DeploymentError> {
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
        let servers = state.awaited_archives().filter_map(|(data, _)| data.instance()).chain(lost).collect::<BTreeSet<_>>();
        let changed =
            servers.into_iter().filter(|server| !is_same(server)).map(|server| DeploymentError::refused(state.services.address(server), "its lost data needs the same engine and storage as before"));
        let is_held = |source: &Declared<'_, _>| match (&source.data, source.share) {
            (Data::KeyValue(_), _) | (_, None) => true,
            (_, Some((instance, share))) => state.services.home(&source.owner) == Some((instance.name(), share.object())),
        };
        let sources = data::sources(declared(instances, local.iter().cloned()).filter(|source| !source.is_read() && source.data.covered(state) && is_held(source)));
        let is_kept = |(data, archive): &(&Data, &AwaitedArchive)| {
            sources.get(*data) == Some(&archive.owners) && archive.source.try_as_archive_ref().is_none_or(|archive| data.subject(state) == archive.subject)
        };
        let moved =
            state.awaited_archives().filter(|awaited| !is_kept(awaited)).map(|(data, _)| DeploymentError::refused(data, "its owners or its archive history changed after its machine was lost"));
        DeploymentError::all(changed.chain(moved))?;
        Ok(sources)
    }

    fn lost_data(&self, state: &Snapshot, machine: &Name, abandoned: &BTreeSet<Address>) -> Result<BTreeMap<Data, BTreeSet<Address>>, DeploymentError> {
        let instances = state.intent(self)?.resources.instances;
        let is_here = |volume: VolumeEntry<'_>| volume.local_machine() == Some(machine);
        let servers = state.services.instances.iter().filter(|(name, _)| state.loses_data(name, is_here)).map(|(name, held)| (&name.0, held)).collect::<BTreeMap<_, _>>();
        let served = state.services.instances.keys().map(|server| storage(state, server)).collect::<BTreeSet<_>>();
        let volumes = state.volumes.local_to(machine).map(VolumeEntry::owner).filter(|owner| !served.contains(owner)).collect::<BTreeSet<_>>();
        let sources = self.held_data(state, &instances, servers.keys().copied())?;

        let is_abandoned = |owner: &Address| abandoned.iter().any(|abandoned| abandoned.contains(owner));
        let archived = sources.values().flatten().collect::<BTreeSet<_>>();
        let read = instances.iter().filter_map(|instance| Some((instance, servers.get(instance.name())?.ownership.as_deref()?))).filter(|(_, held)| !matches!(held.engine, ServiceEngine::KeyValue(_)));
        let read = read.flat_map(|(instance, held)| instance.shares.iter().filter(move |share| share.is_read() && !held.shares.contains_key(share.object())).map(|share| share.owner.clone()));
        let required = servers.iter().flat_map(|(name, held)| held.data(name)).chain(read).chain(volumes.iter().cloned());
        let uncovered = required.filter(|owner| !archived.contains(owner) && !is_abandoned(owner));
        DeploymentError::all(uncovered.map(|owner| DeploymentError::refused(owner, "its data on the lost machine has no archive. Give it up with `--abandon`, or bring the machine back")))?;
        let is_lost = |data: &Data| data.instance().map_or_else(|| data.owner().is_some_and(|owner| volumes.contains(owner)), |server| servers.contains_key(server));
        Ok(sources.into_iter().filter(|(data, owners)| is_lost(data) && state.awaited_archive(data).is_none() && !owners.iter().any(is_abandoned)).collect())
    }
}

fn storage(state: &Snapshot, server: &Name) -> Address {
    let address = state.services.address(server);
    let mounted = || state.current(&address.child(Segment::Runtime))?.dependencies.iter().find(|dependency| dependency.kind() == Kind::Volume).cloned();
    state.service_volumes(server).next().map(VolumeEntry::owner).or_else(mounted).unwrap_or(address)
}

// --- [RESERVATIONS]

pub(super) fn reservations(state: &Snapshot) -> BTreeSet<Uuid> {
    let reserving = state.operations.values().filter_map(OpenOperation::of).filter(|open| matches!(open.operation, MachineOperation::Loss(_))).map(|open| open.request.id);
    state.awaited_archives().map(|(_, awaited)| awaited.reservation).chain(reserving).collect()
}

impl Claimed<'_> {
    pub(crate) async fn reserve_archives(&self, machine: &Id<{ Kind::Machine }>, abandoned: &BTreeSet<Address>, reservation: Uuid) -> Result<(), DeploymentError> {
        let selected = self.select_archives(&self.state(), machine, abandoned).await?;
        if selected.is_empty() {
            return Ok(());
        }
        let archives = Archives::open(self)?;
        self.reserve(selected.values().filter_map(|(source, _)| source.try_as_archive_ref()), archives.repository().await?, reservation).await?;
        let store = Withheld::from(archives.policy.store);
        let awaited = selected.into_iter().map(|(data, (source, owners))| (data, AwaitedArchive { reservation, store: store.clone(), source, owners }));
        Ok(self.claim.update(|draft| draft.conditions.entry(machine.clone()).or_default().awaiting.extend(awaited)).await?)
    }

    pub(crate) async fn withdraw_archives(&self, reservation: Uuid) -> Result<(), DeploymentError> {
        let (state, policy) = (self.state(), self.environment.backup.as_ref());
        let is_here = |awaited: &AwaitedArchive| policy.is_some_and(|policy| awaited.store == Withheld::from(policy.store.clone()));
        let (here, elsewhere): (BTreeMap<_, _>, BTreeMap<_, _>) = state.awaited_archives().filter(|(_, awaited)| awaited.reservation == reservation).partition(|(_, awaited)| is_here(awaited));
        if !here.is_empty() {
            self.settle_archives(Archives::open(self)?.repository().await?, &here.into_keys().collect()).await?;
        }
        self.clear_awaited(&elsewhere.into_keys().collect()).await
    }

    pub(crate) async fn forget_server(&self, machine: &Id<{ Kind::Machine }>, successor: Option<&Successor>) -> Result<(), DeploymentError> {
        let (state, name, address) = (self.state(), machine.name(), Address::from(machine));
        let gone = state.server(machine).map(|server| Fenced { evidence: Evidence::Supplier { server: server.identity.id.clone(), reports: fencing::Evidence::Gone }, at: Timestamp::now() });
        let clusters = iter::chain(&self.environment.clusters, state.declared.iter().flat_map(|environment| &environment.clusters)).filter(|cluster| cluster.members().any(|member| member == machine));
        let fences = clusters.filter_map(|cluster| Some((member_address(&cluster.id, name), gone.clone()?))).collect::<BTreeMap<_, _>>();
        let is_here = |volume: VolumeEntry<'_>| volume.local_machine() == Some(name);
        let services =
            state.services.instances.keys().filter(|instance| state.service_volumes(instance).any(is_here)).map(|instance| (instance, state.loses_data(instance, is_here))).collect::<BTreeMap<_, _>>();
        let here = Location::from(Some(machine));
        let leaving = async |claimed: &Claimed<'_>| {
            let leaving = claimed.claim.update(|draft| draft.services.instances.values_mut().for_each(|held| drop(held.poolers.remove(&here))));
            Ok::<_, DeploymentError>(leaving.await?)
        };
        self.briefly(state.services.pooled_on(name), leaving).await?;
        let forgetting = self.claim.update(|draft| {
            draft.volumes.lose(name);
            draft.hosts.remove(name);
            let awaiting = draft.conditions.remove(name).map_or_default(|condition| condition.awaiting);
            let condition = Some(Condition { fences, awaiting, ..Condition::default() }).filter(|condition| *condition != Condition::default());
            draft.conditions.extend(condition.map(|condition| (machine.clone(), condition)));
            draft.records.retain(|recorded, _| !address.contains(recorded) && !is_mounted_on(recorded, name));
            draft.services.instances.values_mut().for_each(|held| drop(held.poolers.remove(&here)));
            draft.services.instances.iter_mut().filter_map(|(instance, held)| Some((held, *services.get(instance)?))).for_each(|(instance, is_gone)| {
                instance.cluster = instance.cluster.take().filter(|_| !is_gone);
                instance.members.entry(here.clone()).and_modify(Member::forget_data);
            });
            successor.into_iter().for_each(|successor| successor.take_place(machine, draft));
        });
        Ok(forgetting.await?)
    }

    pub(super) async fn settle_archives(&self, repository: &Repository, data: &BTreeSet<&Data>) -> Result<(), DeploymentError> {
        let state = self.state();
        let settled =
            state.awaited_archives().filter(|(source, _)| data.contains(source)).filter_map(|(_, awaited)| Some((awaited.reservation, awaited.source.try_as_archive_ref()?))).into_group_map();
        stream::iter(&settled).map(Ok).try_for_each(async |(&reservation, archives)| self.release(archives.iter().copied(), repository, reservation).await).await?;
        self.clear_awaited(data).await
    }

    async fn clear_awaited(&self, data: &BTreeSet<&Data>) -> Result<(), DeploymentError> {
        Ok(self.claim.update(|draft| draft.conditions.values_mut().for_each(|condition| condition.awaiting.retain(|source, _| !data.contains(source)))).await?)
    }
}
