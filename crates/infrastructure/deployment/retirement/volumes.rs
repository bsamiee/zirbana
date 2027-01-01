use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::Volume;
use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_docker::{ProjectClient, volumes::identity};
use zirbana_provisioning::execution::Step;
use zirbana_state::records::Fingerprint;

use super::report::{Effect, Reason, Target};
use super::selection::{Survey, needed_by};
use super::workloads::Runtime;
use super::{Removing, refusal};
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
    pub(super) leaving: &'seen BTreeMap<Target, Effect>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Survey<'_> {
    pub(super) async fn observe_volume(&self, volume: VolumeEntry<'_>, docker: &ProjectClient, on: &Name) -> Result<Option<Volume>, DeploymentError> {
        self.recorded_volume(volume, docker, on).await?.observe(docker, EngineHome::System).await
    }

    pub(super) async fn storage(&self, target: &Address, volumes: &[VolumeEntry<'_>], hosts: Hosts<'_>) -> Result<Effect, DeploymentError> {
        let state = self.state;
        let data = volumes.iter().flat_map(|volume| state.services.occupants(volume.name())).collect::<BTreeSet<_>>();
        let refusal = match target.segments() {
            _ if !self.is_chosen(target) => Some(Reason::Data(BTreeSet::from([target.clone()]))),
            [Segment::App(_), Segment::Process(_), Segment::Replica(_)] if !volumes.iter().copied().filter_map(VolumeEntry::machine).all_equal() =>
                Some(Reason::Stated(format!("more than one machine has `{target}`. Insert `/machine:<name>` before the replica number"))),
            _ if let Some(moving) = volumes.iter().find_map(|volume| state.volumes.moves.get(volume.key)) => Some(Reason::Stated(moving.to_string())),
            _ => data.iter().find(|owner| self.declares(owner) && !self.is_abandoned(owner)).map(needed_by),
        };
        refusal.map_or(Ok(()), Err)?;
        if let [volume] = volumes
            && let Some(claim) = self.claim(*volume, hosts.leaving).await?
        {
            return Ok(claim);
        }
        let places = volumes.iter().map(|&volume| Ok::<_, Reason>(self.places(volume, hosts.absent)?.into_iter().map(move |on| (on, volume))));
        let (deleted, forgotten): (Vec<_>, Vec<_>) = places.flatten_ok().collect::<Result<Vec<_>, _>>()?.into_iter().partition_map(|(on, volume)| match on {
            Some(on) => Either::Left((on, volume)),
            None => Either::Right(volume),
        });
        let mut identities = BTreeSet::new();
        for (on, volume) in &deleted {
            identities.extend(self.review_volume(*volume, on, hosts).await?);
        }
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

    async fn review_volume(&self, volume: VolumeEntry<'_>, on: &Name, hosts: Hosts<'_>) -> Result<Option<(String, Fingerprint)>, DeploymentError> {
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

    fn places(&self, volume: VolumeEntry<'_>, absent: &BTreeSet<Name>) -> Result<Vec<Option<Name>>, Reason> {
        let (state, owner) = (self.state, volume.owner());
        let is_enrolled = |on: &Name| state.hosts.contains_key(on) || !state.is_vacant(&StepKind::Machine(on).into());
        match (volume.disk(), volume.shared_filesystem()) {
            (Some(disk), _) => match state.outputs::<Attachment>(&Address::from(disk).child(Segment::Attachment)) {
                Some(attached) => Ok(vec![Some(attached.machine.name().clone())]),
                None => Err(Reason::Unnamed(format!("attach {disk} to a reachable machine before deleting {owner}"))),
            },
            (None, Some(filesystem)) => {
                let standing = self.recorded.machines.iter().map(|machine| machine.id.name()).find(|on| state.is_mounted(filesystem, on));
                let mounting = iter::chain(volume.machines(), standing.filter(|_| volume.machines().next().is_none())).cloned().map(Some).collect::<Vec<_>>();
                let unmounted = || Reason::Unnamed(format!("mount {filesystem} on a machine before deleting {owner}. A whole `apply` does it where a program uses one of its volumes"));
                (!mounting.is_empty()).then_some(mounting).ok_or_else(unmounted)
            }
            (None, None) if !volume.is_local() => Err(Reason::Unnamed(format!("the engine cannot delete {volume} yet"))),
            (None, None) => Ok(vec![volume.machine().filter(|on| !absent.contains(*on) && (!self.has_left(on) || is_enrolled(on))).cloned()]),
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
    pub(super) async fn delete_volumes(&self, step: &Step<'_, Infrastructure, DeploymentError>, deleted: &BTreeMap<Name, Volumes>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let survey = self.survey(&state);
        let admit = async || step.admit().await.map(drop).map_err(DeploymentError::from);
        let selected = deleted.iter().flat_map(|(on, volumes)| volumes.iter().map(move |volume| (on, volume)));
        let removed = each(selected, self.claimed.run.parallel, async |(on, volume)| survey.remove_volume(volume, on, self.runtime(on)?, &admit).await).await;
        DeploymentError::collected::<_, ()>(removed)?;
        let directories = deleted.values().flat_map(Volumes::iter).filter(|volume| volume.shared_filesystem().is_some()).unique_by(|volume| volume.owner());
        let deleting = directories.map(|volume| self.inputs.operator.delete_shared_volume(&state, volume, &admit));
        DeploymentError::settled(deleting).await
    }
}

impl Survey<'_> {
    async fn remove_volume(&self, volume: VolumeEntry<'_>, on: &Name, runtime: &Runtime, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let (name, docker) = (volume.name(), &runtime.docker);
        let reviewed = runtime.storage.get().and_then(|inventory| inventory.volume(name));
        let recorded = self.recorded_volume(volume, docker, on).await?;
        let exclusive = async || {
            let inventory = Inventory::read(runtime.current().await?).await?;
            inventory.shared(&recorded, |_| false).map_or(Ok(()), |reason| Err(refusal(reason.to_string())))?;
            admit().await?;
            Ok::<_, DeploymentError>(inventory)
        };
        let unregister = async || {
            exclusive().await?;
            if let Some(volume) = reviewed {
                docker.remove_observed_volume(volume).await?;
            }
            exclusive().await?.volume(name).is_none().ok_or_else(|| refusal(format!("{name} was made again after its removal was planned")))
        };
        recorded.remove(docker, reviewed, unregister).await
    }
}
