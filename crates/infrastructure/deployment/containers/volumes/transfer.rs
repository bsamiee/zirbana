use core::fmt;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana::volume::Volume;
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Dataset, Permissions};

use super::records::{Origin, Receipt};
use super::shared::SharedVolume;
use super::versions::{Readers, Upload};
use super::{in_place, permissions, prefix, shared};
use crate::DeploymentError;
use crate::operator::{Claimed, Operator};
use crate::plan::notes::Note;
use crate::state::Snapshot;
use crate::state::volumes::{Layout, Move, MoveStage, Place, Published, StoredVolume, VolumeEntry, VolumeKey};
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Course {
    #[default]
    Forward,
    Withdraw,
    Forget,
}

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

// --- [MOVES]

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
        let ([from, to], goal) = volume.route(&moving, course);
        goal.filter(|goal| *goal != volume.filesystem).map_or(Ok(()), |goal| volume.require_mounted(goal))?;
        let copy = match (course, &moving.stage) {
            (Course::Forward, MoveStage::Copying) => Some(self.run.bounded(async || volume.review(&moving).await).await?),
            (Course::Forward | Course::Withdraw | Course::Forget, _) => None,
        };
        let readers = goal.map_or_default(|_| Readers::of(&state, id));
        let report = Transfer { volume: id.clone(), from: from.clone(), to: to.clone(), course, applied: is_applied, copy, readers };
        if !is_applied {
            return Ok(report);
        }
        let Transfer { readers, .. } = &report;
        if let Some(goal) = goal {
            let way_back = if course == Course::Forward { ", or add `--withdraw` to lead them back" } else { "" };
            let remedy = format!("lead the programs of {id} to {goal}. Repeat the command to go on{way_back}");
            volume.lead(readers, format_args!("lead {id} to {goal}"), async |claimed| claimed.lead_to(id, course).await, remedy).await?;
        }
        let ending = async |claimed: &Claimed<'_>| claimed.end_move(id, course, goal.unwrap_or(to), readers.containers.is_empty()).await;
        self.claimed(volume.scope(), format_args!("end the move of {id}"), ending).await?;
        Ok(report)
    }
}

// --- [COPIES]

impl SharedVolume<'_> {
    fn begun(&self, course: Course) -> Result<Move, DeploymentError> {
        match (course, self.state.volumes.moves.get(self.recorded.key)) {
            (Course::Forward, None) => {
                let to = self.operator.find::<Volume>(self.id).and_then(Volume::shared_filesystem).filter(|declared| *declared != self.filesystem);
                let to = to.ok_or_else(|| self.refuse(format!("stands on {0}, which is its `storage`. State the shared filesystem it moves to", self.filesystem)))?;
                let id = Uuid::new_v4();
                let volume = format!("{}{}.{}", prefix(&self.operator.project), self.id.name(), id.simple());
                let place = Place::Directory { storage: to.clone().into(), id, layout: Layout::Versions { published: None } };
                let beside = StoredVolume { volume, archive: self.recorded.archive.clone(), place, .. };
                Ok(Move { since: Timestamp::now(), beside, stage: MoveStage::Copying })
            }
            (Course::Forward, Some(moved @ Move { stage: MoveStage::Moved { .. }, .. })) => Err(self.refuse(moved)),
            (Course::Forward | Course::Withdraw, Some(open @ Move { stage: MoveStage::Copying | MoveStage::Following, .. }))
            | (Course::Forget, Some(open @ Move { stage: MoveStage::Moved { .. }, .. })) => Ok(open.clone()),
            (Course::Withdraw, _) => Err(self.refuse("has no open move. State its former filesystem as `storage` and move it back")),
            (Course::Forget, _) => Err(self.refuse("has no former place from a finished move")),
        }
    }

    fn route<'open>(&'open self, open: &'open Move, course: Course) -> ([&'open Id<{ Kind::SharedFilesystem }>; 2], Option<&'open Id<{ Kind::SharedFilesystem }>>) {
        let beside = open.beside.shared_filesystem().unwrap_or(self.filesystem);
        let [from, to] = if open.stage == MoveStage::Copying { [self.filesystem, beside] } else { [beside, self.filesystem] };
        let goal = match course {
            Course::Forward => Some(to),
            Course::Withdraw => Some(from),
            Course::Forget => None,
        };
        ([from, to], goal)
    }

    fn require_mounted(&self, target: &Id<{ Kind::SharedFilesystem }>) -> Result<(), DeploymentError> {
        let machines = self.recorded.on.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| self.state.target(on.name()).retains_work());
        let unmounted = machines.filter(|on| !self.state.is_mounted(target, on.name())).collect_vec();
        unmounted.is_empty().ok_or_else(|| self.refuse(format!("is read on {}, where {target} is not mounted. A whole `apply` with it as `storage` mounts it", unmounted.iter().format(", "))))
    }

    async fn between<T>(&self, open: &Move, work: impl AsyncFnOnce(&Machine, [&Mount; 2], SharedVolume<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { operator, state, filesystem: from, .. } = *self;
        let copy = SharedVolume::of(operator, state, VolumeEntry { stored: &open.beside, ..self.recorded }).ok_or_else(|| self.refuse("moves to a place that is on no shared filesystem"))?;
        let to = copy.filesystem;
        let has_both = |on: &Name| state.target(on).retains_work() && [from, to].into_iter().all(|filesystem| state.is_mounted(filesystem, on));
        let unmounted = || self.refuse(format!("needs a machine that has {from} and {to} mounted. A whole `apply` with {to} as its `storage` mounts it wherever the volume is read"));
        let declared = operator.environment.machines.iter().find(|machine| has_both(machine.id.name())).ok_or_else(unmounted)?;
        let mounts = [state.shared_mount(from, declared.id.name())?, state.shared_mount(to, declared.id.name())?];
        work(&operator.client(declared, state).await?.into(), mounts, copy).await
    }

    async fn review(&self, open: &Move) -> Result<Upload, DeploymentError> {
        let reviewing = async |machine: &Machine, [near, far]: [&Mount; 2], copy: SharedVolume<'_>| {
            let versions = self.open::<Dataset>(machine, near).await?.contents.versions;
            let copied = far.volume::<Dataset>(machine, copy.directory).await?.map_or_default(|copy| copy.contents.versions);
            let missing_bytes = versions.iter().filter(|(id, _)| !copied.contains_key(id)).map(|(_, stored)| stored.bytes).sum();
            Upload::review(self.id, &versions.values().map(|stored| (stored.files, stored.bytes)).collect_vec(), missing_bytes, machine, far).await
        };
        self.between(open, reviewing).await
    }

    async fn copy(&self, open: &Move) -> Result<Option<Published>, DeploymentError> {
        let permissions = self.operator.find::<Volume>(self.id).map(permissions::declared).transpose()?.unwrap_or(Permissions { .. });
        let copying = async |machine: &Machine, [near, far]: [&Mount; 2], copy: SharedVolume<'_>| {
            let receipt = Receipt { volume: copy.recorded.volume.clone(), owner: self.id.clone(), archive: copy.recorded.archive.clone(), origin: Origin::Shared };
            let (source, mut target) = (self.open::<Dataset>(machine, near).await?, far.create(machine, copy.directory, &permissions, &receipt).await?);
            for (&version, stored) in source.contents.versions.iter().sorted_by_key(|(_, stored)| stored.published) {
                let copied = target.publish(&source.tree(version)?, stored.published).await?;
                (copied == version).ok_or_else(|| self.refuse(format!("has other files in version {version} than its name says. Publish it again, or let it expire")))?;
            }
            let published = self.recorded.published().map(|Published { version, .. }| target.folder(version).map(|folder| Published { version, folder })).transpose()?;
            Ok::<_, DeploymentError>(published)
        };
        self.between(open, copying).await
    }
}

// --- [STAGES]

impl Claimed<'_> {
    async fn lead_to(&self, id: &Id<{ Kind::Volume }>, course: Course) -> Result<(), DeploymentError> {
        let state = self.state();
        let volume = SharedVolume::versioned(self, &state, id)?;
        let (key, begun) = (volume.recorded.key, volume.begun(course)?);
        let ([_, to], goal) = volume.route(&begun, course);
        self.claim.update(|next| drop(next.volumes.moves.insert(key.clone(), begun.clone()))).await?;
        if let Some(goal) = goal.filter(|goal| *goal != volume.filesystem) {
            let (published, stage) = if goal == to { (volume.copy(&begun).await?, MoveStage::Following) } else { (begun.beside.published(), MoveStage::Copying) };
            self.claim.update(|next| next.volumes.switch(key, published, stage)).await?;
        }
        let state = self.state();
        for on in machines(&state, key) {
            let docker = self.claim.fenced(self.docker(self.require(on)?, &state).await?);
            self.mount_volume(&docker, &StepKind::VolumeMount(id.name(), on.name()).into()).await?;
        }
        Ok(())
    }

    async fn end_move(&self, id: &Id<{ Kind::Volume }>, course: Course, target: &Id<{ Kind::SharedFilesystem }>, is_unread: bool) -> Result<(), DeploymentError> {
        let state = self.state();
        let volume = SharedVolume::versioned(self, &state, id)?;
        let beside = |stored| VolumeEntry { stored, ..volume.recorded };
        match (course, state.volumes.moves.get(volume.recorded.key)) {
            (Course::Forward, Some(Move { beside: former, stage: MoveStage::Following | MoveStage::Moved { .. }, .. })) => {
                let left = if is_unread { self.unmount_beside(&state, beside(former)).await? } else { Vec::new() };
                let ending = self.claim.update(|next| {
                    next.volumes.moves.get_mut(volume.recorded.key).into_iter().for_each(|moving| {
                        left.iter().for_each(|on| moving.beside.leave(on));
                        moving.stage = MoveStage::Moved { at: Timestamp::now() };
                    });
                });
                Ok(ending.await?)
            }
            (Course::Withdraw, Some(Move { beside: left, stage: MoveStage::Copying, .. })) | (Course::Forget, Some(Move { beside: left, stage: MoveStage::Moved { .. }, .. })) => {
                self.unmount_beside(&state, beside(left)).await?;
                self.delete_shared_volume(&state, beside(left), async || Ok(self.claim.admit().await?)).await?;
                Ok(self.claim.update(|next| drop(next.volumes.moves.remove(volume.recorded.key))).await?)
            }
            (_, Some(open)) => Err(volume.refuse(open)),
            (_, None) if volume.filesystem == target => Ok(()),
            (_, None) => Err(volume.refuse(format!("stands on {}, as another command ended this move first", volume.filesystem))),
        }
    }

    async fn unmount_beside(&self, state: &Snapshot, beside: VolumeEntry<'_>) -> Result<Vec<Name>, DeploymentError> {
        let leaving = machines(state, beside.key).into_iter().map(async |on| {
            let docker = self.claim.fenced(self.docker(self.require(on)?, state).await?);
            shared::leave(state, on.name(), &docker.host().machine, Some(&docker), [beside]).await.map(|()| on.name().clone())
        });
        DeploymentError::settled(leaving).await
    }
}

fn machines<'state>(state: &'state Snapshot, key: &VolumeKey) -> BTreeSet<&'state Id<{ Kind::Machine }>> {
    let moving = state.volumes.moves.get(key);
    let current = state.volumes.stored.get(key).filter(|_| moving.is_none_or(|moving| !matches!(moving.stage, MoveStage::Moved { .. })));
    let places = current.into_iter().chain(moving.map(|moving| &moving.beside));
    places.flat_map(|volume| &volume.on).filter_map(ComputeTarget::try_as_machine_ref).filter(|on| state.target(on.name()).retains_work()).collect()
}
