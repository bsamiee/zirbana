use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::Volume;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_docker::{ProjectClient, volumes::identity};
use zirbana_provisioning::execution::Step;
use zirbana_state::records::Fingerprint;

use super::report::{DockerRemoval, Effect, ProgramRemoval, Reason};
use super::selection::{Survey, needed_by};
use super::workloads::Runtime;
use super::{RemovalError, Removing};
use crate::DeploymentError;
use crate::containers::volumes::{self, records::RecordedVolume};
use crate::host::each;
use crate::host::paths::EngineHome;
use crate::machines::removal::Inventory;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::Infrastructure;
use crate::state::work::steps::StepKind;
use crate::state::work::storage::Attachment;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Hosts<'seen> {
    pub(super) machines: &'seen BTreeMap<Name, Runtime>,
    pub(super) absent: &'seen BTreeSet<Name>,
    pub(super) docker: &'seen [DockerRemoval],
    pub(super) programs: &'seen [ProgramRemoval],
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl Survey<'_> {
    async fn recorded_volume(&self, volume: VolumeEntry<'_>, docker: &ProjectClient, on: &Name) -> Result<RecordedVolume, DeploymentError> {
        let recorded = RecordedVolume::on(self.state, volume, Some(on))?;
        let mounting = volume.disk().map(async |disk| {
            let asset = self.as_recorded().asset(&disk.into(), self.state.into()).await?;
            asset.guest_disk().await?.require_mounted(&docker.host().machine, self.state).await
        });
        OptionFuture::from(mounting).await.transpose()?;
        Ok(recorded)
    }

    pub(super) async fn observe_volume(&self, volume: VolumeEntry<'_>, docker: &ProjectClient, on: &Name) -> Result<Option<Volume>, DeploymentError> {
        self.recorded_volume(volume, docker, on).await?.observe(docker, EngineHome::System).await
    }

    async fn review_volume(&self, volume: VolumeEntry<'_>, on: Option<&Name>, hosts: Hosts<'_>) -> Result<(), DeploymentError> {
        let owner = volume.owner();
        let unreached = |reason: String| Err(Reason::Unnamed(reason).into());
        let on = match (on, volume.disk(), volume.shared_filesystem()) {
            (None, Some(disk), _) => return unreached(format!("attach {disk} to a reachable machine before deleting {owner}")),
            (None, None, Some(filesystem)) => return unreached(format!("mount {filesystem} on a machine before deleting {owner}. A whole `apply` does it where a program uses one of its volumes")),
            (_, None, None) if !volume.is_local() => return unreached(format!("the engine cannot delete {volume} yet")),
            (None, None, None) => return Ok(()),
            (Some(on), ..) => on,
        };
        let Some(runtime) = hosts.machines.get(on) else { return unreached(format!("machine:{on} holds {owner} and was not reached")) };
        let inventory = runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)).await?;
        let observed = inventory.volume(volume.name());
        let recorded = self.recorded_volume(volume, &runtime.docker, on).await?;
        recorded.require_removable(&runtime.docker, observed).await?;
        let leaving = |user: &str| hosts.docker.iter().any(|removal| removal.machine.name() == on && removal.id == user);
        let mismatch = observed.and_then(|observed| recorded.mismatch(&runtime.docker.project, observed)).map(Reason::Stated);
        mismatch.or_else(|| inventory.shared(&recorded, leaving)).map_or(Ok(()), |reason| Err(reason.into()))
    }

    fn places(&self, volume: VolumeEntry<'_>, absent: &BTreeSet<Name>) -> Vec<Option<Name>> {
        let state = self.state;
        let is_enrolled = |on: &Name| state.hosts.contains_key(on) || state.record(&StepKind::Machine(on).into()).is_some_and(|record| !record.is_vacant());
        match (volume.disk(), volume.shared_filesystem()) {
            (Some(disk), _) => vec![state.outputs::<Attachment>(&Address::from(disk).child(Segment::Attachment)).map(|attached| attached.machine.name().clone())],
            (None, Some(filesystem)) => {
                let mounting = volume.machines().cloned().map(Some).collect::<Vec<_>>();
                let standing = || self.recorded.machines.iter().map(|machine| machine.id.name()).find(|on| state.is_mounted(filesystem, on)).cloned();
                if mounting.is_empty() { vec![standing()] } else { mounting }
            }
            (None, None) => vec![volume.machine().filter(|on| !absent.contains(*on) && (!self.has_left(on) || is_enrolled(on))).cloned()],
        }
    }

    pub(super) async fn storage(&self, target: &Address, volumes: &[VolumeEntry<'_>], hosts: Hosts<'_>) -> Result<Effect, DeploymentError> {
        let state = self.state;
        let data = volumes.iter().flat_map(|volume| state.services.occupants(volume.name())).collect::<BTreeSet<_>>();
        let refusal = match target.segments() {
            _ if !self.is_chosen(target) => Some(Reason::Data(BTreeSet::from([target.clone()]))),
            [Segment::App(_), Segment::Process(_), Segment::Replica(_)] if !volumes.iter().copied().filter_map(VolumeEntry::machine).all_equal() =>
                Some(Reason::Stated(format!("more than one machine has `{target}`. Insert `/machine:<name>` before the replica number"))),
            [Segment::Volume(name)] if let Some(moving) = state.volumes.moves.get(name) => Some(Reason::Stated(moving.to_string())),
            _ => data.iter().find(|owner| self.declares(owner) && !self.is_abandoned(owner)).map(needed_by),
        };
        refusal.map_or(Ok(()), Err)?;
        if let [volume] = volumes
            && let Some(claim) = self.claim(*volume, hosts.programs).await?
        {
            return Ok(claim);
        }
        let places = volumes.iter().flat_map(|&volume| self.places(volume, hosts.absent).into_iter().map(move |on| (on, volume)));
        let reviewing = stream::iter(places).then(async |(on, volume)| self.review_volume(volume, on.as_ref(), hosts).await.map(|()| (on, volume)));
        let reviewed = reviewing.try_collect::<Vec<_>>().await?;
        let observations = reviewed.iter().filter_map(|(on, volume)| {
            let observed = hosts.machines.get(on.as_ref()?)?.storage.get()?.volume(volume.name())?;
            Some(Fingerprint::of(&(on, identity(observed))).map(|identity| (observed.name.clone(), identity)))
        });
        let identities = observations.collect::<Result<_, _>>()?;
        let (deleted, forgotten): (Vec<_>, Vec<_>) = reviewed.into_iter().partition_map(|(on, volume)| match on {
            Some(on) => Either::Left((on, volume)),
            None => Either::Right(volume),
        });
        let deleted = deleted.into_iter().into_group_map().into_iter().map(|(on, volumes)| (on, volumes.into_iter().collect()));
        Ok(Effect::Storage { deleted: deleted.collect(), forgotten: forgotten.into_iter().collect(), data, identities })
    }

    // --- [REMOVAL]

    async fn remove_volume(&self, volume: VolumeEntry<'_>, on: &Name, runtime: &Runtime, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let (name, docker) = (volume.name(), &runtime.docker);
        let reviewed = runtime.storage.get().and_then(|inventory| inventory.volume(name));
        let recorded = self.recorded_volume(volume, docker, on).await?;
        let exclusive = async || {
            let inventory = Inventory::read(runtime.current().await?).await?;
            inventory.shared(&recorded, |_| false).map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
            Ok::<_, DeploymentError>(inventory)
        };
        let remove = async || {
            let inventory = exclusive().await?;
            let Some(volume) = inventory.volume(name) else { return Ok(()) };
            recorded.mismatch(&docker.project, volume).map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
            reviewed.is_some_and(|held| identity(held) == identity(volume)).ok_or_else(|| RemovalError::refused(format!("{name} changed after removal was planned")))?;
            admit().await?;
            docker.remove_observed_volume(volume).await.map_err(DeploymentError::from)
        };
        let unregister = async || {
            remove().await?;
            exclusive().await?.volume(name).is_none().ok_or_else(|| RemovalError::refused(format!("{name} was recreated during removal")))?;
            admit().await
        };
        recorded.remove(docker, reviewed, unregister).await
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

impl Removing<'_> {
    pub(super) async fn delete_volumes(&self, step: &Step<'_, Infrastructure, DeploymentError>, deleted: &BTreeMap<Name, Volumes>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let survey = self.survey(&state);
        let admit = async || step.admit().await.map(drop).map_err(DeploymentError::from);
        let selected = deleted.iter().flat_map(|(on, volumes)| volumes.iter().map(move |volume| (on, volume)));
        let removed = each(selected, self.claimed.run.parallel, async |(on, volume)| survey.remove_volume(volume, on, self.runtime(on)?, &admit).await).await;
        DeploymentError::all(removed.into_iter().filter_map(Result::err))?;
        let directories = deleted.values().flat_map(Volumes::iter).filter(|volume| volume.shared_filesystem().is_some()).unique_by(|volume| volume.owner());
        let deleting = directories.map(|volume| self.inputs.operator.delete_shared_volume(&state, volume, &admit));
        DeploymentError::all(join_all(deleting).await.into_iter().filter_map(Result::err))
    }
}
