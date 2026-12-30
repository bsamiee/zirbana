use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::Volume;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_docker::Docker;
use zirbana_provisioning::execution::Step;
use zirbana_state::records::Fingerprint;

use super::report::{Effect, Reason, Target};
use super::selection::{Inputs, needed_by};
use super::workloads::Runtime;
use super::{Difference, RemovalError, Removing};
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::containers::volumes::{self, records::RecordedVolume, shared};
use crate::host::paths::EngineHome;
use crate::machines::filesystems::stands;
use crate::machines::removal::Inventory;
use crate::machines::storage::AssetWork;
use crate::state::Snapshot;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::Infrastructure;
use crate::state::work::storage::Attachment;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Hosts<'seen> {
    pub(super) machines: &'seen BTreeMap<Name, Runtime>,
    pub(super) absent: &'seen BTreeSet<Name>,
    pub(super) leaving: &'seen [(Target, Effect)],
    pub(super) lost: &'seen BTreeMap<Address, BTreeSet<Address>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl VolumeEntry<'_> {
    // --- [OWNERSHIP]

    async fn recorded(self, inputs: &Inputs<'_>, state: &Snapshot, docker: &Docker, on: &Name) -> Result<RecordedVolume, DeploymentError> {
        let recorded = RecordedVolume::on(state, self, Some(on))?;
        let mounting = self.disk().map(async |disk| {
            let asset = AssetWork::open(&disk.into(), &inputs.recorded, inputs.operator.supplier_accounts().await?, state.into()).await?;
            asset.guest_disk().await?.require_mounted(&volumes::records::machine(docker), state).await
        });
        OptionFuture::from(mounting).await.transpose()?;
        Ok(recorded)
    }

    pub(super) async fn observe(self, inputs: &Inputs<'_>, state: &Snapshot, docker: &Docker, on: &Name) -> Result<Option<Volume>, DeploymentError> {
        self.recorded(inputs, state, docker, on).await?.observe(&inputs.operator.project, docker, EngineHome::System).await
    }

    // --- [REMOVAL]

    async fn preview(self, inputs: &Inputs<'_>, state: &Snapshot, hosts: Hosts<'_>, on: &Name, runtime: &Runtime) -> Result<Option<Reason>, DeploymentError> {
        let inventory = runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)).await?;
        let volume = inventory.volume(self.name());
        let recorded = self.recorded(inputs, state, &runtime.docker, on).await?;
        recorded.require_removable(&runtime.docker, volume).await?;
        let leaving = |user: &str| hosts.leaving.iter().any(|(target, _)| matches!(target, Target::Container { machine, id, .. } if machine.name() == on && id == user));
        let mismatch = volume.and_then(|observed| recorded.mismatch(&inputs.operator.project, observed));
        Ok(mismatch.map(Reason::Stated).or_else(|| inventory.shared(&recorded, leaving)))
    }

    async fn remove(self, inputs: &Inputs<'_>, state: &Snapshot, on: &Name, runtime: &Runtime, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let (name, docker) = (self.name(), &runtime.docker);
        let reviewed = runtime.storage.get().and_then(|inventory| inventory.volume(name));
        let recorded = self.recorded(inputs, state, docker, on).await?;
        let exclusive = async || {
            let inventory = Inventory::read(runtime.current().await?).await?;
            inventory.shared(&recorded, |_| false).map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
            Ok::<_, DeploymentError>(inventory)
        };
        let remove = async || {
            let inventory = exclusive().await?;
            let Some(volume) = inventory.volume(name) else { return Ok(()) };
            recorded.mismatch(&inputs.operator.project, volume).map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
            reviewed
                .is_some_and(|held| zirbana_docker::volumes::identity(held) == zirbana_docker::volumes::identity(volume))
                .ok_or_else(|| RemovalError::refused(format!("{name} changed after removal was planned")))?;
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
        let paths = recorded.paths().into_iter().chain(mountpoint).collect::<Vec<_>>();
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

impl Inputs<'_> {
    pub(super) async fn storage(&self, state: &Snapshot, target: &Address, is_named: bool, volumes: &[VolumeEntry<'_>], hosts: Hosts<'_>) -> Result<Result<Effect, Reason>, DeploymentError> {
        let data = volumes.iter().flat_map(|volume| state.services.occupants(volume.name())).collect::<BTreeSet<_>>();
        match target.segments() {
            _ if !is_named => return Ok(Err(Reason::Data(BTreeSet::from([target.clone()])))),
            [Segment::App(_), Segment::Process(_), Segment::Replica(_)] if !volumes.iter().copied().filter_map(VolumeEntry::machine).all_equal() =>
                return Ok(Err(Reason::Stated(format!("more than one machine has `{target}`. Insert `/machine:<name>` before the replica number")))),
            [Segment::Volume(name)] if let Some(moving) = state.volumes.moves.get(name) => return Ok(Err(Reason::Stated(moving.to_string()))),
            _ if let Some(owner) = data.iter().find(|owner| self.declares(owner) && !self.is_abandoned(state, owner)) => return Ok(Err(needed_by(owner))),
            _ => (),
        }
        if let [volume] = volumes
            && let Some(claim) = self.claim(state, *volume, hosts.leaving).await?
        {
            return Ok(claim);
        }
        let is_reachable =
            |on: &Name| !hosts.absent.contains(on) && (!self.has_left(on) || state.hosts.contains_key(on) || state.record(&machine_address(on, None)).is_some_and(|record| !record.is_vacant()));
        let preview = stream::iter(volumes.iter().copied()).then(async |volume| {
            let places = match (volume.disk(), volume.shared_filesystem()) {
                (Some(disk), _) => vec![state.outputs::<Attachment>(&Address::from(disk).child(Segment::Attachment)).map(|attached| attached.machine.name().clone())],
                (None, Some(filesystem)) => {
                    let mounting = volume.machines().cloned().map(Some).collect::<Vec<_>>();
                    let standing = self.recorded.machines.iter().map(|machine| machine.id.name()).find(|on| stands(state, filesystem, on)).cloned();
                    if mounting.is_empty() { vec![standing] } else { mounting }
                }
                (None, None) => vec![volume.machine().filter(|on| is_reachable(on)).cloned()],
            };
            let reviewing = stream::iter(places).then(async |on| {
                let reason = match (&on, volume.disk(), volume.shared_filesystem()) {
                    (None, Some(disk), _) => Some(Reason::Unnamed(format!("attach {disk} to a reachable machine before deleting {}", volume.owner()))),
                    (None, None, Some(filesystem)) =>
                        Some(Reason::Unnamed(format!("mount {filesystem} on a machine before deleting {}. A whole `apply` does it where a program uses one of its volumes", volume.owner()))),
                    (_, None, None) if !volume.is_local() => Some(Reason::Unnamed(format!("the engine cannot delete {volume} yet"))),
                    (None, None, None) => None,
                    (Some(on), ..) => match hosts.machines.get(on) {
                        None => Some(Reason::Unnamed(format!("machine:{on} holds {} and was not reached", volume.owner()))),
                        Some(runtime) => volume.preview(self, state, hosts, on, runtime).await?,
                    },
                };
                Ok::<_, DeploymentError>(reason.map_or(Ok((on, volume)), Err))
            });
            Ok::<_, DeploymentError>(reviewing.try_collect::<Vec<_>>().await?.into_iter().collect::<Result<Vec<_>, _>>())
        });
        let reviewed = match preview.try_collect::<Vec<_>>().await?.into_iter().collect::<Result<Vec<_>, _>>() {
            Ok(reviewed) => reviewed.into_iter().flatten().collect::<Vec<_>>(),
            Err(reason) => return Ok(Err(reason)),
        };
        let observations = reviewed.iter().filter_map(|(on, volume)| {
            let observed = hosts.machines.get(on.as_ref()?)?.storage.get()?.volume(volume.name())?;
            Some(Fingerprint::of(&(on, zirbana_docker::volumes::identity(observed))).map(|identity| (observed.name.clone(), identity)))
        });
        let identities = observations.collect::<Result<_, _>>()?;
        let (deleted, forgotten): (Vec<_>, Vec<_>) = reviewed.into_iter().partition_map(|(on, volume)| match on {
            Some(on) => Either::Left((on, volume)),
            None => Either::Right(volume),
        });
        let deleted = deleted.into_iter().into_group_map().into_iter().map(|(on, volumes)| (on, volumes.into_iter().collect()));
        Ok(Ok(Effect::Storage { deleted: deleted.collect(), forgotten: forgotten.into_iter().collect(), data, identities }))
    }
}

impl Removing<'_> {
    pub(super) async fn storage(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let deleted = match self.reviewed(&step.change.address)? {
            Effect::Storage { deleted, .. } => deleted,
            Effect::Claim(claim) => return self.release_claim(step, claim).await,
            _ => return Err(self.plan.stale(Difference::Observed).into()),
        };
        let state = self.claim.state();
        let admit = async || step.admit().await.map(drop).map_err(DeploymentError::from);
        let removing = deleted.iter().flat_map(|(on, volumes)| volumes.iter().map(move |volume| (on, volume))).map(async |(on, volume)| {
            let runtime = self.runtime(&machine_address(on, None))?;
            volume.remove(self.inputs, &state, on, runtime, &admit).await
        });
        DeploymentError::all(stream::iter(removing).buffer_unordered(self.bound.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))?;
        let directories = deleted.values().flat_map(Volumes::iter).filter(|volume| volume.shared_filesystem().is_some()).unique_by(|volume| volume.owner());
        let deleting = directories.map(|volume| shared::delete(&self.inputs.operator, &state, volume, &admit));
        DeploymentError::all(join_all(deleting).await.into_iter().filter_map(Result::err))
    }
}
