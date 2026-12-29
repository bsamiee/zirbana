use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bollard::models::Volume;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_docker::{Docker, volume_identity};
use zirbana_provisioning::execution::Step;
use zirbana_state::records::Fingerprint;

use super::report::{Effect, Reason, Target};
use super::selection::{Inputs, needed_by};
use super::workloads::Runtime;
use super::{Difference, RemovalError, Removing};
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::containers::volumes::{self, records::RecordedVolume};
use crate::machines::removal::Inventory;
use crate::machines::storage::{AssetWork, attachments::Attached};
use crate::state::Snapshot;
use crate::state::record::{MountPoint, Replica, Retained};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Hosts<'seen> {
    pub(super) machines: &'seen BTreeMap<Name, Runtime>,
    pub(super) absent: &'seen BTreeSet<Name>,
    pub(super) leaving: &'seen [(Target, Effect)],
}

#[derive(Clone, Copy)]
pub(super) struct Stored<'held> {
    pub(super) point: &'held MountPoint,
    pub(super) held: &'held Retained,
}

impl Stored<'_> {
    // --- [OWNERSHIP]

    async fn recorded(self, inputs: &Inputs<'_>, state: &Snapshot, docker: &Docker) -> Result<RecordedVolume, DeploymentError> {
        let mounting = self.held.disk().map(async |id| {
            let disk = &id.into();
            let is_here = Attached::recorded(disk, state)?.is_some_and(|attached| Some(attached.machine.name()) == self.point.replica.machine.as_ref());
            is_here.ok_or_else(|| RemovalError::refused(format!("{disk} is no longer attached to the machine that holds {}", self.point)))?;
            let asset = AssetWork::open(disk, &inputs.recorded, inputs.operator.supplier_accounts().await?, state.into()).await?;
            asset.guest_disk().await?.require_mounted(&volumes::records::machine(docker), state).await
        });
        OptionFuture::from(mounting).await.transpose()?;
        RecordedVolume::of(state, (self.point, self.held))
    }

    pub(super) async fn service(self, inputs: &Inputs<'_>, state: &Snapshot, docker: &Docker) -> Result<Option<Volume>, DeploymentError> {
        self.recorded(inputs, state, docker).await?.observe(&inputs.operator.project, docker).await
    }

    // --- [REMOVAL]

    async fn preview(self, inputs: &Inputs<'_>, state: &Snapshot, hosts: Hosts<'_>, on: &Name, runtime: &Runtime) -> Result<Option<Reason>, DeploymentError> {
        let inventory = runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)).await?;
        let volume = inventory.volume(&self.held.volume);
        let recorded = self.recorded(inputs, state, &runtime.docker).await?;
        recorded.require_removable(&runtime.docker, volume).await?;
        let leaving = |user: &str| hosts.leaving.iter().any(|(target, _)| matches!(target, Target::Container { machine, id, .. } if machine.name() == on && id == user));
        let mismatch = volume.and_then(|observed| recorded.mismatch(&inputs.operator.project, observed));
        Ok(mismatch.map(Reason::Stated).or_else(|| inventory.shared(&recorded, leaving)))
    }

    pub(super) async fn remove(self, inputs: &Inputs<'_>, state: &Snapshot, runtime: &Runtime, admit: impl AsyncFn() -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let (name, docker) = (&self.held.volume, &runtime.docker);
        let reviewed = runtime.storage.get().and_then(|inventory| inventory.volume(name));
        let recorded = self.recorded(inputs, state, docker).await?;
        let exclusive = async || {
            let inventory = Inventory::read(runtime.current().await?).await?;
            inventory.shared(&recorded, |_| false).map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
            Ok::<_, DeploymentError>(inventory)
        };
        let remove = async || {
            let inventory = exclusive().await?;
            let Some(volume) = inventory.volume(name) else { return Ok(()) };
            recorded.mismatch(&inputs.operator.project, volume).map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
            reviewed.is_some_and(|held| volume_identity(held) == volume_identity(volume)).ok_or_else(|| RemovalError::refused(format!("{name} changed after removal was planned")))?;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    fn shared(&self, recorded: &RecordedVolume, leaving: impl Fn(&str) -> bool) -> Option<Reason> {
        let name = &recorded.retained.volume;
        let mountpoint = self.volume(name).map(|volume| PathBuf::from(&volume.mountpoint)).filter(|path| path.is_absolute());
        let paths = recorded.paths().into_iter().chain(mountpoint).collect::<Vec<_>>();
        let overlaps = |source: &String| volumes::overlaps(&paths, Path::new(source));
        let containers = self.containers.iter().filter(|container| {
            container.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(name) || mount.source.as_ref().is_some_and(overlaps)) && !container.id.as_deref().is_some_and(&leaving)
        });
        let shared = containers.map(|container| container.id.clone().filter(|id| !id.is_empty())).chain(self.sharing(name, &paths).map(|volume| Some(volume.name.clone())));
        match shared.collect::<Option<BTreeSet<_>>>() {
            None => Some(Reason::Unnamed(format!("a container using {name} has no ID"))),
            Some(users) => (!users.is_empty()).then_some(Reason::Attached(users)),
        }
    }
}

impl Inputs<'_> {
    pub(super) async fn storage(&self, state: &Snapshot, target: &Address, is_named: bool, volumes: &[(&MountPoint, &Retained)], hosts: Hosts<'_>) -> Result<Result<Effect, Reason>, DeploymentError> {
        let data = volumes.iter().flat_map(|(_, held)| state.services.occupants(&held.volume)).collect::<BTreeSet<_>>();
        match target.segments() {
            _ if !is_named => return Ok(Err(Reason::Data(BTreeSet::from([target.clone()])))),
            [Segment::App(_), Segment::Process(_), Segment::Replica(_)] if !volumes.iter().filter_map(|(point, _)| point.replica.machine.as_ref()).all_equal() =>
                return Ok(Err(Reason::Stated(format!("more than one machine has `{target}`. Insert `/machine:<name>` before the replica number")))),
            [Segment::Volume(_)] if volumes.len() > 1 => return Ok(Err(Reason::Stated(format!("more than one retained volume holds {target}")))),
            _ if let Some(owner) = data.iter().find(|owner| self.declares(owner) && !self.is_abandoned(state, owner)) => return Ok(Err(needed_by(owner))),
            _ => (),
        }
        let preview = stream::iter(volumes.iter().copied()).then(async |(point, held)| {
            let machine = match held.disk() {
                Some(disk) => Attached::recorded(&disk.into(), state)?.map(|attached| attached.machine.into()),
                None => point.replica.machine.clone().filter(|on| {
                    !hosts.absent.contains(on) && (!self.has_left(on) || state.hosts.contains_key(on) || state.record(&machine_address(on, None)).is_some_and(|record| !record.is_vacant()))
                }),
            };
            let point = MountPoint { replica: Replica { machine, ..point.replica.clone() }, path: point.path.clone() };
            let reason = match (&point.replica.machine, held.disk()) {
                (None, Some(disk)) => Some(Reason::Unnamed(format!("attach {disk} to a reachable machine before deleting {point}"))),
                (None, None) => None,
                (Some(on), _) => match hosts.machines.get(on) {
                    None => Some(Reason::Unnamed(format!("machine:{on} holds {point} and was not reached"))),
                    Some(runtime) => Stored { point: &point, held }.preview(self, state, hosts, on, runtime).await?,
                },
            };
            Ok::<_, DeploymentError>(reason.map_or_else(|| Ok((point, held.clone())), Err))
        });
        let reviewed = preview.try_collect::<Vec<_>>().await?.into_iter().collect::<Result<Vec<_>, _>>();
        let volumes = match reviewed {
            Ok(volumes) => volumes,
            Err(reason) => return Ok(Err(reason)),
        };
        let observations = volumes.iter().filter_map(|(point, retained)| {
            let machine = hosts.machines.get(point.replica.machine.as_ref()?)?;
            let volume = machine.storage.get()?.volume(&retained.volume)?;
            Some(Fingerprint::of(&(point, volume_identity(volume))).map(|identity| (volume.name.clone(), identity)))
        });
        let identities = observations.collect::<Result<_, _>>()?;
        Ok(Ok(Effect::Storage { volumes, data, identities }))
    }
}

impl Removing<'_> {
    pub(super) async fn storage(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let Effect::Storage { volumes, .. } = self.reviewed(&step.change.address)? else { return Err(self.plan.stale(Difference::Observed).into()) };
        let state = self.suppliers.claim.state();
        let admit = async || step.admit().await.map(drop).map_err(DeploymentError::from);
        let removing = volumes.iter().map(async |(point, held)| {
            let Some(on) = &point.replica.machine else { return Ok(()) };
            let runtime = self.runtime(&machine_address(on, None))?;
            Stored { point, held }.remove(self.inputs, &state, runtime, &admit).await
        });
        DeploymentError::all(stream::iter(removing).buffer_unordered(self.bound.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }
}
