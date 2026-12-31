use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana::volume::Volume;
use zirbana_accounts::Owner;
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_volumes::catalog::{self, Catalog, Entry};
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::versions::Versions;
use zirbana_volumes::{Contents, Permissions, VolumeError};

use super::records::{Origin, Receipt, VolumeIdentity};
use super::shared::SharedVolume;
use super::versions::{Readers, Upload};
use super::{DIRECTORY, in_place, permissions, prefix, shared};
use crate::DeploymentError;
use crate::operator::{Claimed, Operator};
use crate::plan::notes::Note;
use crate::state::Snapshot;
use crate::state::volumes::{Layout, Move, MoveStage, NamedVolume, Place, Published, VolumeEntry};
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Course {
    Forward,
    Withdraw,
    Forget,
}

// --- [REPORTS]

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Transfer {
    pub volume: Id<{ Kind::Volume }>,
    pub from: Id<{ Kind::SharedFilesystem }>,
    pub to: Id<{ Kind::SharedFilesystem }>,
    pub course: Course,
    pub applied: bool,
    pub copy: Option<Upload>,
    pub readers: Readers,
}

impl fmt::Display for Transfer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { volume, from, to, course, applied, copy, readers } = self;
        writeln!(out, "{volume}: from {from} to {to}")?;
        copy.iter().try_for_each(|copy| writeln!(out, "  {copy}"))?;
        let change = match (course, applied) {
            (_, false) => "changes its place, one copy after the other",
            (Course::Forward, true) => "reads the new place",
            (Course::Withdraw | Course::Forget, true) => "reads the place that stays",
        };
        write!(out, "{}", readers.listed(|_| change))?;
        match (course, applied) {
            (_, false) => writeln!(out, "Nothing was changed. Add --apply to do it"),
            (Course::Forward, true) => writeln!(out, "Its versions stay on {from} as well, until `zirbana volume move` with `--forget --apply` deletes them there"),
            (Course::Withdraw, true) => writeln!(out, "Nothing of it is left on {to}"),
            (Course::Forget, true) => writeln!(out, "Nothing of it is left on {from}"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn due(placement: &Placement, state: &Snapshot) -> impl Iterator<Item = Note> {
    placement.resources.volumes.iter().filter_map(|volume| {
        let (current, to) = (in_place(&state.volumes, volume), volume.shared_filesystem()?);
        let from = current.shared_filesystem().filter(|from| *from != to)?;
        Some(Note::DueMove { volume: (&volume.id).into(), from: from.into(), to: to.into() })
    })
}

impl Operator<'_> {
    pub async fn move_volume(&self, id: &Id<{ Kind::Volume }>, course: Course, is_applied: bool) -> Result<Transfer, DeploymentError> {
        let state = self.state().await?;
        let volume = SharedVolume::versioned(self, &state, id)?;
        let moving = volume.begun(course)?;
        let from = volume.former(&moving);
        let leading = match course {
            Course::Forward => Some((&moving.to, ", or add `--withdraw` to lead them back")),
            Course::Withdraw => Some((from, "")),
            Course::Forget => None,
        };
        leading.filter(|(target, _)| *target != volume.filesystem).map_or(Ok(()), |(target, _)| volume.require_mounted(target))?;
        let copy = match (course, &moving.stage) {
            (Course::Forward, MoveStage::Copying) => Some(self.run.bounded(async || volume.review(&moving).await).await?),
            (Course::Forward | Course::Withdraw | Course::Forget, _) => None,
        };
        let readers = if course == Course::Forget { Readers::default() } else { Readers::of(&state, id) };
        let report = Transfer { volume: id.clone(), from: from.clone(), to: moving.to.clone(), course, applied: is_applied, copy, readers };
        if !is_applied {
            return Ok(report);
        }
        let Transfer { readers, .. } = &report;
        if let Some((target, way_back)) = leading {
            let remedy = format!("lead the programs of {id} to {target}. Repeat the command to go on{way_back}");
            volume.lead(readers, format_args!("lead {id} to {target}"), async |claimed| claimed.lead_to(id, course).await, remedy).await?;
        }
        let target = leading.map_or(&moving.to, |(target, _)| target);
        let ending = async |claimed: &Claimed<'_>| claimed.end_move(id, course, target, readers.containers.is_empty()).await;
        self.claimed(volume.scope(), format_args!("end the move of {id}"), ending).await?;
        Ok(report)
    }
}

// --- [COPIES]

impl SharedVolume<'_> {
    fn begun(&self, course: Course) -> Result<Move, DeploymentError> {
        match (course, self.state.volumes.moves.get(self.id)) {
            (Course::Forward, None) => {
                let to = self.operator.find::<Volume>(self.id).and_then(Volume::shared_filesystem).filter(|declared| *declared != self.filesystem);
                let to = to.ok_or_else(|| self.refuse(format!("stands on {0}, which is its `storage`. State the shared filesystem it moves to", self.filesystem)))?;
                let id = Uuid::new_v4();
                let volume = format!("{}{}.{}", prefix(&self.operator.project), self.id.name(), id.simple());
                let place = Place::Directory { storage: to.clone().into(), id, layout: Layout::Versions { published: None } };
                let beside = NamedVolume { volume, archive: self.recorded.archive.clone(), place, .. };
                Ok(Move { to: to.clone(), since: Timestamp::now(), beside, stage: MoveStage::Copying })
            }
            (Course::Forward, Some(moved @ Move { stage: MoveStage::Moved { .. }, .. })) => Err(self.refuse(moved.to_string())),
            (Course::Forward | Course::Withdraw, Some(open @ Move { stage: MoveStage::Copying | MoveStage::Following, .. }))
            | (Course::Forget, Some(open @ Move { stage: MoveStage::Moved { .. }, .. })) => Ok(open.clone()),
            (Course::Withdraw, _) => Err(self.refuse("has no open move. State its former filesystem as `storage` and move it back")),
            (Course::Forget, _) => Err(self.refuse("has no former place from a finished move")),
        }
    }

    fn former<'open>(&'open self, open: &'open Move) -> &'open Id<{ Kind::SharedFilesystem }> {
        open.beside.shared().map(|(filesystem, _)| filesystem).filter(|beside| **beside != open.to).unwrap_or(self.filesystem)
    }

    fn require_mounted(&self, target: &Id<{ Kind::SharedFilesystem }>) -> Result<(), DeploymentError> {
        let machines = self.recorded.on.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| self.state.retains_work(on.name()));
        let unmounted = machines.filter(|on| !self.state.is_mounted(target, on.name())).collect_vec();
        unmounted.is_empty().ok_or_else(|| self.refuse(format!("is read on {}, where {target} is not mounted. A whole `apply` with it as `storage` mounts it", unmounted.iter().format(", "))))
    }

    async fn between<T>(&self, open: &Move, work: impl AsyncFnOnce(&Machine, [&Mount; 2], SharedVolume<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { operator, state, filesystem: from, .. } = *self;
        let copy = SharedVolume::of(operator, state, self.id, &open.beside).ok_or_else(|| self.refuse("moves to a place that is on no shared filesystem"))?;
        let to = copy.filesystem;
        let has_both = |on: &Name| state.retains_work(on) && [from, to].into_iter().all(|filesystem| state.is_mounted(filesystem, on));
        let unmounted = || self.refuse(format!("needs a machine that has {from} and {to} mounted. A whole `apply` with {to} as its `storage` mounts it wherever the volume is read"));
        let declared = operator.environment.machines.iter().find(|machine| has_both(machine.id.name())).ok_or_else(unmounted)?;
        let mounts = [state.shared_mount(from, declared.id.name())?, state.shared_mount(to, declared.id.name())?];
        work(&operator.client(declared, state).await?.into(), mounts, copy).await
    }

    async fn review(&self, open: &Move) -> Result<Upload, DeploymentError> {
        let reviewing = async |machine: &Machine, [near, far]: [&Mount; 2], copy: SharedVolume<'_>| {
            let versions = self.versions(machine, near).await?.list().await?;
            let copied = match far.volume(machine, copy.directory).await?.and_then(catalog::Volume::try_as_versions) {
                Some(copy) => copy.list().await?,
                None => BTreeMap::new(),
            };
            let missing_bytes = versions.iter().filter(|(id, _)| !copied.contains_key(id)).map(|(_, stored)| stored.bytes).sum();
            Upload::review(self.id, &versions.values().map(|stored| (stored.files, stored.bytes)).collect_vec(), missing_bytes, machine, far).await
        };
        self.between(open, reviewing).await
    }

    async fn copy(&self, open: &Move) -> Result<Option<Published>, DeploymentError> {
        let copying = async |machine: &Machine, [near, far]: [&Mount; 2], copy: SharedVolume<'_>| {
            let (source, target) = (self.versions(machine, near).await?, copy.create(machine, far).await?);
            for (version, stored) in source.list().await?.into_iter().sorted_by_key(|(_, stored)| stored.published) {
                let copied = target.publish(&source.tree(version).await?, stored.published).await?;
                (copied == version).ok_or_else(|| self.refuse(format!("has other files in version {version} than its name says. Publish it again, or let it expire")))?;
            }
            Ok::<_, DeploymentError>(match self.recorded.published() {
                Some(Published { version, .. }) => Some(Published { version, folder: target.folder(version).await? }),
                None => None,
            })
        };
        self.between(open, copying).await
    }

    async fn create(&self, machine: &Machine, mount: &Mount) -> Result<Versions, DeploymentError> {
        let permissions = self.operator.find::<Volume>(self.id).map(permissions::declared).transpose()?.unwrap_or(Permissions { .. });
        let identity = VolumeIdentity { owner: self.id.clone(), archive: self.recorded.archive.clone() };
        let (id, receipt) = (self.directory, Receipt { volume: self.recorded.volume.clone(), identity, origin: Origin::Shared });
        let creating = async |catalog: Catalog<Receipt>| match catalog.entry(Owner::name(DIRECTORY, id)).await? {
            Entry::Vacant(entry) => entry.create(id, Contents::Versions, &permissions, receipt).await,
            entry => Ok::<_, VolumeError>(entry.owned()?.volume()),
        };
        mount.catalog(machine, creating).await?.try_as_versions().ok_or_else(|| self.refuse("holds one set of files at its new place, and no versions"))
    }
}

// --- [STAGES]

impl Claimed<'_> {
    async fn lead_to(&self, id: &Id<{ Kind::Volume }>, course: Course) -> Result<(), DeploymentError> {
        let state = self.state();
        let volume = SharedVolume::versioned(self, &state, id)?;
        let begun = volume.begun(course)?;
        let target = if course == Course::Withdraw { volume.former(&begun) } else { &begun.to };
        let recording = self.claim.update(|next| {
            next.volumes.moves.insert(id.clone(), begun.clone());
            Ok::<_, DeploymentError>(())
        });
        recording.await?;
        if volume.filesystem != target {
            let (published, stage) = if *target == begun.to { (volume.copy(&begun).await?, MoveStage::Following) } else { (begun.beside.published(), MoveStage::Copying) };
            let switching = self.claim.update(|next| {
                next.volumes.switch(id, published, stage);
                Ok::<_, DeploymentError>(())
            });
            switching.await?;
        }
        let state = self.state();
        for on in machines(&state, id) {
            let docker = self.claim.fenced(self.docker(self.require(on)?, &state).await?);
            self.mount_volume(&docker, &StepKind::VolumeMount(id.name(), on.name()).into()).await?;
        }
        Ok(())
    }

    async fn end_move(&self, id: &Id<{ Kind::Volume }>, course: Course, target: &Id<{ Kind::SharedFilesystem }>, is_unread: bool) -> Result<(), DeploymentError> {
        let state = self.state();
        let volume = SharedVolume::versioned(self, &state, id)?;
        match (course, state.volumes.moves.get(id)) {
            (Course::Forward, Some(Move { beside, stage: MoveStage::Following | MoveStage::Moved { .. }, .. })) => self.keep_beside(&state, id, beside, is_unread).await,
            (Course::Withdraw, Some(Move { beside, stage: MoveStage::Copying, .. })) | (Course::Forget, Some(Move { beside, stage: MoveStage::Moved { .. }, .. })) =>
                self.delete_beside(&state, id, beside).await,
            (_, Some(open)) => Err(volume.refuse(open.to_string())),
            (_, None) if volume.filesystem == target => Ok(()),
            (_, None) => Err(volume.refuse(format!("stands on {}, as another command ended this move first", volume.filesystem))),
        }
    }

    async fn keep_beside(&self, state: &Snapshot, id: &Id<{ Kind::Volume }>, beside: &NamedVolume, is_unread: bool) -> Result<(), DeploymentError> {
        let left = if is_unread { self.unmount_beside(state, id, beside).await? } else { Vec::new() };
        let ending = self.claim.update(|next| {
            next.volumes.moves.entry(id.clone()).and_modify(|moving| {
                left.iter().for_each(|on| moving.beside.leave(on));
                moving.stage = MoveStage::Moved { at: Timestamp::now() };
            });
            Ok(())
        });
        ending.await
    }

    async fn delete_beside(&self, state: &Snapshot, id: &Id<{ Kind::Volume }>, beside: &NamedVolume) -> Result<(), DeploymentError> {
        self.unmount_beside(state, id, beside).await?;
        self.delete_shared_volume(state, VolumeEntry::Named(id, beside), async || Ok(self.claim.admit().await?)).await?;
        let deleting = self.claim.update(|next| {
            next.volumes.moves.remove(id);
            Ok(())
        });
        deleting.await
    }

    async fn unmount_beside(&self, state: &Snapshot, id: &Id<{ Kind::Volume }>, beside: &NamedVolume) -> Result<Vec<Name>, DeploymentError> {
        let leaving = machines(state, id).into_iter().map(async |on| {
            let docker = self.claim.fenced(self.docker(self.require(on)?, state).await?);
            shared::leave(state, on.name(), &docker.host().machine, Some(&docker), [VolumeEntry::Named(id, beside)]).await.map(|()| on.name().clone())
        });
        DeploymentError::collected(join_all(leaving).await)
    }
}

fn machines<'state>(state: &'state Snapshot, id: &Id<{ Kind::Volume }>) -> BTreeSet<&'state Id<{ Kind::Machine }>> {
    let moving = state.volumes.moves.get(id);
    let current = state.volumes.named.get(id).filter(|_| moving.is_none_or(|moving| !matches!(moving.stage, MoveStage::Moved { .. })));
    let places = current.into_iter().chain(moving.map(|moving| &moving.beside));
    places.flat_map(|volume| &volume.on).filter_map(ComputeTarget::try_as_machine_ref).filter(|on| state.retains_work(on.name())).collect()
}
