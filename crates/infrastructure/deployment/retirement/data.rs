use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::Volume;
use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedName, Segment};
use zirbana_docker::{ProjectClient, volumes::identity};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::ServiceManager;
use zirbana_state::records::Fingerprint;

use super::report::{Effect, Forgotten, Reason, Settlement, Target};
use super::selection::Survey;
use super::workloads::Runtime;
use super::{Removing, in_use, refusal};
use crate::DeploymentError;
use crate::containers::volumes::{self, RecordedVolume};
use crate::host::each;
use crate::host::paths::EngineHome;
use crate::machines::removal::Inventory;
use crate::services::{Administration, ServiceTarget, postgres, removal::alike};
use crate::state::Snapshot;
use crate::state::record::Instance;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::Infrastructure;
use crate::state::work::filesystems::HostedFilesystem;
use crate::state::work::servers::Disposal;
use crate::state::work::steps::StepKind;
use crate::state::work::storage::Attachment;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Hosts<'seen> {
    pub(super) machines: &'seen BTreeMap<Name, Runtime>,
    pub(super) services: &'seen BTreeMap<Name, ServiceManager>,
    pub(super) absent: &'seen BTreeSet<Name>,
    pub(super) leaving: &'seen BTreeMap<Target, Effect>,
}

pub(super) struct Server<'held> {
    pub(super) address: Address,
    name: &'held Name,
    machine: Option<&'held Name>,
    copy: Option<&'held Name>,
    stored: &'held Instance,
    is_abandoned: bool,
    is_leaving: bool,
    survey: Survey<'held>,
}

impl Server<'_> {
    pub(super) async fn describe(&self, owner: &Address, machines: &BTreeMap<Name, Runtime>) -> Result<Effect, DeploymentError> {
        let (survey, state, named) = (&self.survey, self.survey.state, self.volume());
        let volume = named.map_or_else(|| survey.operator.project.container_name(self.name), str::to_owned);
        let mut owners = self.stored.owners().peekable();
        let is_ending = survey.is_chosen(&self.address.child(Segment::Runtime)) || owners.peek().is_some() && owners.all(|owner| survey.is_chosen(owner));
        let beside = state.service_copies().filter(|(copy, name, on)| *name == self.name && Some(*on) != self.machine && !survey.has_left(on) && !survey.is_chosen(copy));
        let beside = beside.filter(|_| is_ending && self.is_leaving && self.copy.is_none()).map(|(copy, ..)| format!("`{copy}`")).collect::<Vec<_>>();
        beside.is_empty().ok_or_else(|| Reason::Unnamed(format!("a copy of its data would stay on another machine. Name {} with `--delete` too", beside.iter().format(" and "))))?;
        match self.machine {
            Some(machine) if self.is_abandoned => return Ok(Effect::Forgotten(Forgotten::Machine(StepKind::Machine(machine).into()))),
            Some(machine) => {
                let follows = !is_ending && self.copy.is_some_and(|on| state.services.has_data(self.name, on));
                (!follows).ok_or_else(|| refusal(format!("it follows the writer of {}. Lower `count` of its `standbys` and apply first", self.address)))?;
                let unread = || {
                    let next = format!("Run `destroy` once it answers, or forget both with `--delete {owner} --delete machine:{machine}`");
                    let left = Reason::Unnamed(format!("machine:{machine} left the definition and was not read. {next}"));
                    if survey.emptied.contains(machine) { left.into() } else { refusal(format!("machine:{machine} holds it and was not reached")) }
                };
                let runtime = machines.get(machine).ok_or_else(unread)?;
                match named {
                    None if self.is_leaving && runtime.view.lacks_volume(&volume) => return Ok(Effect::Object(None)),
                    Some(name) if survey.is_chosen(owner) => drop(self.observe(name, &runtime.docker, machine).await?),
                    _ => (),
                }
            }
            None => (),
        }
        let held = self.shares().find(|(share, _)| *share == owner).map(|(_, name)| match owner.kind() {
            Kind::Bucket => format!("{name} of {} with every object, locked ones too", self.address),
            _ => format!("{name} of {}", self.address),
        });
        Ok(Effect::Object(Some(match (held, named, self.copy) {
            (Some(held), None, _) if self.is_leaving && is_ending => format!("{held}, and volume {volume} once nothing else is on it"),
            (Some(held), ..) => held,
            (None, Some(_), _) => format!("the server of {volume}"),
            (None, None, Some(on)) => format!("volume {volume} on machine:{on}, a copy of {}", self.address),
            (None, None, None) => format!("volume {volume} with everything on it"),
        })))
    }

    fn whole(&self) -> Address { self.address.child(self.copy.map_or(Segment::Runtime, |on| Segment::Machine(on.clone()))) }
    fn volume(&self) -> Option<&str> { Some(self.survey.state.services.member(self.name, self.machine).ok()?.member.volume.as_ref()?.volume.as_str()) }
    fn gone(&self) -> Outputs<Infrastructure> { self.copy.map_or_else(|| Outputs::of::<Disposal>(self.name.clone().into()), |_| Outputs::default()) }

    fn shares(&self) -> impl Iterator<Item = (&Address, &str)> { self.stored.shares().filter(|_| self.copy.is_none()).map(|(name, owner)| (owner, name)) }

    async fn observe(&self, name: &str, docker: &ProjectClient, machine: &Name) -> Result<Option<Volume>, DeploymentError> {
        let is_held = |volume: &VolumeEntry<'_>| volume.name() == name && volume.machine().is_none_or(|on| on == machine);
        let volume = self.survey.state.service_volumes(self.name).find(is_held).ok_or_else(|| refusal(format!("no retained storage matches {name}")))?;
        let observed = self.survey.recorded_volume(volume, docker, machine).await?.observe(docker, EngineHome::System).await?;
        (self.is_leaving || observed.is_some()).ok_or_else(|| refusal(format!("the volume {name} is missing")))?;
        Ok(observed)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OWNERSHIP]

pub(crate) fn holds_data(state: &Snapshot, address: &Address) -> bool {
    let holds =
        |(name, held): (&RecordedName, &Instance)| !held.is_shared() && held.address(name).child(Segment::Runtime) == *address && state.service_volumes(name).any(|volume| volume.machine().is_some());
    match address.segments() {
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] => true,
        [Segment::SharedFilesystem(_)] => state.work_of::<HostedFilesystem>(address).is_some(),
        [Segment::Instance(_), Segment::Runtime] if state.hosted_server(address).is_some() => true,
        _ => state.services.stored_in(address).is_some() || state.services.instances.iter().any(holds) || state.volumes.selected(address).next().is_some(),
    }
}

pub(super) fn data_on<'state>(state: &'state Snapshot, volumes: impl IntoIterator<Item = VolumeEntry<'state>>) -> BTreeSet<Address> {
    let owners = volumes.into_iter().map(VolumeEntry::owner);
    owners.flat_map(|owner| state.services.server(&owner).map_or_else(|| BTreeSet::from([owner.clone()]), |(server, instance)| instance.data(server))).collect()
}

impl<'run> Survey<'run> {
    pub(super) fn is_abandoned(&self, owner: &Address) -> bool {
        let own = self.state.volumes.at(owner).map(|volume| vec![volume]);
        let volumes = own.or_else(|| server_of(self.state, owner).map(|(.., volumes)| volumes)).unwrap_or_default();
        !volumes.is_empty() && volumes.into_iter().all(|volume| volume.local_machine().is_some_and(|on| self.has_left(on)))
    }

    pub(super) fn server(&self, owner: &Address) -> Option<Server<'run>> {
        let state = self.state;
        let (name, copy, volumes) = server_of(state, owner)?;
        let address = state.services.address(name);
        let writer = state.writing_machine(name).map(Id::name);
        let volume = volumes.into_iter().min_by_key(|volume| (volume.machine().is_some_and(|on| self.has_left(on)), volume.machine() != writer));
        let (machine, is_abandoned) = (volume.and_then(VolumeEntry::machine), volume.and_then(VolumeEntry::local_machine).is_some_and(|on| self.has_left(on)));
        let is_leaving = machine.is_some() && !is_abandoned && (copy.is_some() || !self.declares(&address) && self.protection(&address).is_none());
        Some(Server { address, name, machine, copy, stored: state.services.instances.get(name)?, is_abandoned, is_leaving, survey: *self })
    }
}

fn server_of<'state>(state: &'state Snapshot, owner: &Address) -> Option<(&'state Name, Option<&'state Name>, Vec<VolumeEntry<'state>>)> {
    let copy = state.service_copies().find(|(copy, ..)| copy == owner).map(|(_, name, on)| (name, Some(on)));
    let whole = || state.services.stored_in(owner).or_else(|| state.stored().map(|(name, _)| name).find(|name| state.services.address(name).contains(owner)));
    let (name, copy) = copy.or_else(|| Some((whole()?, None)))?;
    Some((name, copy, state.service_volumes(name).filter(|volume| copy.is_none() || volume.machine() == copy).collect()))
}

// --- [OBSERVATION]

impl Survey<'_> {
    pub(super) async fn storage(&self, target: &Address, volumes: &[VolumeEntry<'_>], hosts: Hosts<'_>) -> Result<Effect, DeploymentError> {
        let state = self.state;
        let data = volumes.iter().flat_map(|volume| state.services.occupants(volume.name())).collect::<BTreeSet<_>>();
        let refusal = match target.segments() {
            _ if !self.is_chosen(target) => Some(Reason::Data(BTreeSet::from([target.clone()]))),
            [Segment::App(_), Segment::Process(_), Segment::Replica(_)] if !volumes.iter().copied().filter_map(VolumeEntry::machine).all_equal() =>
                Some(Reason::Stated(format!("more than one machine has `{target}`. Insert `/machine:<name>` before the replica number"))),
            _ if let Some(moving) = volumes.iter().find_map(|volume| state.volumes.moves.get(volume.key)) => Some(Reason::Stated(moving.to_string())),
            _ => data.iter().find(|owner| self.declares(owner) && !self.is_abandoned(owner)).cloned().map(Reason::NeededBy),
        };
        refusal.map_or(Ok(()), Err)?;
        let places = volumes.iter().map(|&volume| Ok::<_, Reason>(self.places(volume, hosts.absent)?.into_iter().map(move |on| (on, volume))));
        let (deleted, forgotten): (Vec<_>, Vec<_>) = places.flatten_ok().collect::<Result<Vec<_>, _>>()?.into_iter().partition_map(|(on, volume)| match on {
            Some(on) => Either::Left((on, volume)),
            None => Either::Right(volume),
        });
        let reviewed = each(&deleted, self.operator.run.parallel, async |(on, volume)| self.review_volume(*volume, on, hosts).await).await;
        let identities = reviewed.into_iter().flatten_ok().collect::<Result<BTreeSet<_>, _>>()?;
        let deleted = deleted.into_iter().into_group_map().into_iter().map(|(on, volumes)| (on, volumes.into_iter().collect()));
        Ok(Effect::Storage { deleted: deleted.collect(), forgotten: forgotten.into_iter().collect(), data, identities })
    }

    async fn recorded_volume(&self, volume: VolumeEntry<'_>, docker: &ProjectClient, on: &Name) -> Result<RecordedVolume, DeploymentError> {
        let recorded = RecordedVolume::of(self.state, volume, Some(on))?;
        let mounting = volume.disk().map(async |disk| {
            let asset = self.as_recorded().asset(&disk.into(), self.state.into()).await?;
            asset.guest_disk().await?.require_mounted(&docker.host().machine, self.state).await
        });
        OptionFuture::from(mounting).await.transpose()?;
        Ok(recorded)
    }

    async fn review_volume(&self, volume: VolumeEntry<'_>, on: &ComputeTarget, hosts: Hosts<'_>) -> Result<Option<(String, Fingerprint)>, DeploymentError> {
        let on = match on {
            ComputeTarget::Machine(machine) => machine.name(),
            ComputeTarget::Cluster(cluster) => {
                let ends = |pod: &String| hosts.leaving.keys().any(|target| matches!(target, Target::Program { cluster: on, name } if on == cluster && pod.starts_with(name.as_str())));
                let users = self.as_recorded().namespace(cluster, self.state).await?.consumers(volume.name()).await?;
                let users = users.into_iter().filter(|pod| !ends(pod)).collect::<BTreeSet<_>>();
                users.is_empty().ok_or(Reason::Attached(users))?;
                return Ok(None);
            }
        };
        let runtime = hosts.machines.get(on).ok_or_else(|| Reason::Unnamed(format!("machine:{on} holds {} and was not reached", volume.owner())))?;
        let inventory = runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)).await?;
        let observed = inventory.volume(volume.name());
        let recorded = self.recorded_volume(volume, &runtime.docker, on).await?;
        recorded.require_removable(&runtime.docker, observed).await?;
        let leaving = |user: &str| hosts.leaving.keys().any(|target| matches!(target, Target::Container { machine, id, .. } if machine.name() == on && id == user));
        let mismatch = observed.and_then(|observed| recorded.mismatch(&runtime.docker.project, observed)).map(Reason::Stated);
        mismatch.or_else(|| inventory.shared(&recorded, leaving)).map_or(Ok(()), Err)?;
        let fingerprint = observed.map(|observed| Fingerprint::of(&(on, identity(observed)))).transpose()?;
        Ok(observed.map(|observed| observed.name.clone()).zip(fingerprint))
    }

    fn places(&self, volume: VolumeEntry<'_>, absent: &BTreeSet<Name>) -> Result<Vec<Option<ComputeTarget>>, Reason> {
        let (state, owner) = (self.state, volume.owner());
        let is_enrolled = |on: &Name| state.hosts.contains_key(on) || !state.is_vacant(&StepKind::Machine(on).into());
        let at = |on: &Name| Some(ComputeTarget::Machine(on.clone().into()));
        match (volume.claim(), volume.disk(), volume.shared_filesystem()) {
            (Some((cluster, _)), ..) => Ok(vec![Some(cluster.clone().into())]),
            (None, Some(disk), _) => match state.outputs::<Attachment>(&Address::from(disk).child(Segment::Attachment)) {
                Some(attached) => Ok(vec![at(attached.machine.name())]),
                None => Err(Reason::Unnamed(format!("attach {disk} to a reachable machine before deleting {owner}"))),
            },
            (None, None, Some(filesystem)) => {
                let standing = self.recorded.machines.iter().map(|machine| machine.id.name()).find(|on| state.is_mounted(filesystem, on));
                let mounting = iter::chain(volume.machines(), standing.filter(|_| volume.machines().next().is_none())).map(at).collect::<Vec<_>>();
                let unmounted = || Reason::Unnamed(format!("mount {filesystem} on a machine before deleting {owner}. A whole `apply` does it where a program uses one of its volumes"));
                (!mounting.is_empty()).then_some(mounting).ok_or_else(unmounted)
            }
            (None, None, None) => Ok(vec![volume.machine().filter(|on| !absent.contains(*on) && (!self.has_left(on) || is_enrolled(on))).and_then(at)]),
        }
    }
}

impl Inventory {
    fn shared(&self, recorded: &RecordedVolume, leaving: impl Fn(&str) -> bool) -> Option<Reason> {
        let name = recorded.entry().name();
        let mountpoint = self.volume(name).map(|volume| PathBuf::from(&volume.mountpoint)).filter(|path| path.is_absolute());
        let paths = recorded.paths().chain(mountpoint).collect::<Vec<_>>();
        let overlaps = |source: &String| volumes::overlaps(&paths, Path::new(source));
        let containers = self.containers.iter().filter(|container| {
            container.mounts.iter().flatten().any(|mount| mount.name.as_deref() == Some(name) || mount.source.as_ref().is_some_and(overlaps)) && !container.id.as_deref().is_some_and(&leaving)
        });
        let shared = containers.map(|container| container.id.clone().filter(|id| !id.is_empty())).chain(self.sharing(name, &paths).map(|volume| Some(volume.name.clone())));
        match shared.collect::<Option<BTreeSet<_>>>() {
            None => Some(Reason::Unnamed(format!("a container using {name} has no ID"))),
            Some(users) => (!users.is_empty()).then_some(Reason::Attached(users)),
        }
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn delete_volumes(&self, step: &Step<'_, Infrastructure>, deleted: &BTreeMap<ComputeTarget, Volumes>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let survey = self.survey(&state);
        let admit = async || step.admit().await.map(drop).map_err(DeploymentError::from);
        let selected = deleted.iter().flat_map(|(on, volumes)| volumes.iter().map(move |volume| (on, volume)));
        let removing = each(selected, self.claimed.run.parallel, async |(on, volume)| {
            let name = volume.name();
            if let Some((cluster, uid)) = volume.claim() {
                let namespace = self.claimed.namespace(cluster).await?;
                return Ok(step.bounded(namespace.delete_claim(name, uid, Self::deadline(step)?)).await??);
            }
            let (on, runtime) = self.runtime(&on.into())?;
            let reviewed = runtime.storage.get().and_then(|inventory| inventory.volume(name));
            let recorded = survey.recorded_volume(volume, &runtime.docker, on).await?;
            let exclusive = async || {
                let inventory = Inventory::read(runtime.current().await?).await?;
                inventory.shared(&recorded, |_| false).map_or(Ok(()), |reason| Err(refusal(reason.to_string())))?;
                admit().await?;
                Ok::<_, DeploymentError>(inventory)
            };
            let unregister = async || {
                exclusive().await?;
                if let Some(volume) = reviewed {
                    runtime.docker.remove_observed_volume(volume).await?;
                }
                exclusive().await?.volume(name).is_none().ok_or_else(|| refusal(format!("{name} was made again after its removal was planned")))
            };
            recorded.remove(&runtime.docker, reviewed, unregister).await
        });
        DeploymentError::collected::<_, ()>(removing.await)?;
        let directories = deleted.values().flat_map(Volumes::iter).filter(|volume| volume.shared_filesystem().is_some()).unique_by(|volume| volume.owner());
        let deleting = directories.map(|volume| self.inputs.operator.delete_shared_volume(&state, volume, &admit));
        DeploymentError::settled(deleting).await
    }

    pub(super) async fn clear(&self, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let (address, claim) = (&step.change.address, self.claimed.claim);
        let clearing = claim.beside(claim.state().writers.contains_key(address).then(|| address.operation()), async |_| {
            let state = claim.with_current_writers().await?;
            let survey = self.survey(&state);
            let named = self.plan.removals.iter().filter_map(|removal| removal.target.resource());
            let held = named.filter_map(|owner| Some((survey.server(owner).filter(|server| server.address == *address)?.copy, [owner])));
            for named in grouped::<_, _, BTreeSet<_>>(held).into_values().rev() {
                let Some(server) = named.first().and_then(|owner| survey.server(owner)) else { continue };
                self.clear_server(step, &server, &named).await?;
            }
            Ok(())
        });
        clearing.await
    }

    async fn clear_server(&self, step: &Step<'_, Infrastructure>, server: &Server<'_>, named: &BTreeSet<&Address>) -> Result<(), DeploymentError> {
        let (survey, state) = (&server.survey, server.survey.state);
        let writer = state.writing_machine(server.name).map(Id::name);
        server.copy.is_none_or(|on| writer.is_some_and(|writer| writer != on)).ok_or_else(|| refusal("it writes since the plan was made. Review the removal again"))?;
        let (whole, is_last) = (server.whole(), server.shares().all(|(share, _)| named.contains(share)));
        match server.machine {
            None => {
                let discard = async |shares| {
                    let discarding = async |hosted: Administration<'_>| postgres::discard(&hosted, state.services.stored(server.name)?.instance, &shares).await;
                    alike(&shares, Box::pin(survey.operator.administer(state.into(), server.name, discarding)).await)
                };
                discard_shares(step, server, named, discard).await;
            }
            Some(_) if server.is_abandoned => {
                let is_whole = is_last && (server.copy.is_some() || survey.protection(&server.address).is_none());
                let outputs = if is_whole { server.gone() } else { Outputs::default() };
                named.iter().filter(|owner| is_whole || ***owner != whole).for_each(|owner| step.settle_part(owner, Ok(outputs.clone())));
            }
            Some(on) => {
                let target = ServiceTarget { docker: self.runtime(&StepKind::Machine(on).into())?.1.current().await?, stored: state.services.member(server.name, Some(on))? };
                let discard = async |target: ServiceTarget<'_>| discard_shares(step, server, named, async |shares| target.discard(shares).await).await;
                let (name, is_kept) = (target.volume(), server.volume().is_some());
                let observed = server.observe(&name, target.docker, on).await?;
                let volume = observed.as_ref();
                if !server.is_leaving {
                    discard(target).await;
                    return Ok(());
                }
                let occupants = target.occupants().await?;
                (!(self.is_blocked && occupants.is_running())).ok_or_else(in_use)?;
                let clearing = async |reached: ServiceTarget<'_>| {
                    let unnamed = if is_last { reached.unrecorded().await? } else { BTreeSet::new() };
                    let is_ending = is_last && unnamed.is_empty();
                    if is_ending && !is_kept {
                        return Ok(Some((volume, server.gone())));
                    }
                    let is_cleared = discard(reached).await;
                    if !unnamed.is_empty() {
                        let reason = format!("it holds {}, which nobody named. Name `{whole}` to delete its volume with everything on it", unnamed.iter().format(", "));
                        self.settled.lock().insert(whole.clone().into(), Settlement::Kept(Reason::Stated(reason)));
                    }
                    Ok::<_, DeploymentError>((is_ending && is_cleared).then(|| (None, Outputs::default())))
                };
                let ending = match volume {
                    Some(_) if is_kept || !(is_last && named.contains(&whole)) => Box::pin(target.reached(&occupants, clearing)).await?,
                    _ => Some((volume, server.gone())),
                };
                if let Some((erased, outputs)) = ending {
                    target.erase(&occupants, erased).await?;
                    named.iter().for_each(|owner| step.settle_part(owner, Ok(outputs.clone())));
                }
            }
        }
        Ok(())
    }
}

async fn discard_shares<'held>(
    step: &Step<'_, Infrastructure>,
    server: &'held Server<'_>,
    named: &BTreeSet<&Address>,
    discard: impl AsyncFnOnce(BTreeSet<&'held str>) -> BTreeMap<&'held str, Result<(), DeploymentError>>,
) -> bool {
    let owners = server.shares().filter(|(owner, _)| named.contains(owner)).map(|(owner, share)| (share, owner)).collect::<BTreeMap<_, _>>();
    let discarded = discard(owners.keys().copied().collect()).await;
    let is_cleared = discarded.values().all(Result::is_ok);
    discarded.into_iter().filter_map(|(share, outcome)| owners.get(share).zip(Some(outcome))).for_each(|(owner, outcome)| step.settle_part(owner, outcome.map(|()| Outputs::default())));
    is_cleared
}
