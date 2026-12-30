use core::fmt;
use std::collections::BTreeSet;

use bytesize::ByteSize;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_accounts::Owner;
use zirbana_machine::{Machine, facts::storage};
use zirbana_placement::placement::Placement;
use zirbana_state::Scope;
use zirbana_volumes::catalog::{Catalog, Entry, Volume};
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::versions::Versions;
use zirbana_volumes::{Contents, Permissions, VolumeError};

use super::records::{Receipt, VolumeIdentity};
use super::versions::{Readers, follow};
use super::{DIRECTORY, permissions, prefix, shared, standing};
use crate::DeploymentError;
use crate::definition::target;
use crate::errors::refused;
use crate::host::{Host, Run};
use crate::machines::filesystems;
use crate::operator::Operator;
use crate::plan::notes::Note;
use crate::state::volumes::{Mounts, Move, NamedStorage, NamedVolume, Published, VolumeEntry};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Course {
    Forward,
    Withdraw,
    Forget,
}

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Transfer {
    pub volume: Id<{ Kind::Volume }>,
    pub from: Id<{ Kind::SharedFilesystem }>,
    pub to: Id<{ Kind::SharedFilesystem }>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy: Option<Copying>,
    pub readers: BTreeSet<Address>,
    pub next_apply: BTreeSet<Address>,
    pub outcome: Outcome,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Copying {
    pub on: String,
    pub versions: usize,
    pub bytes: u64,
    pub missing_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Planned,
    Moved,
    Withdrawn,
    Forgotten,
}

impl fmt::Display for Transfer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { volume, from, to, copy, readers, next_apply, outcome } = self;
        writeln!(out, "{volume}: from {from} to {to}")?;
        copy.iter().try_for_each(|Copying { on, versions, bytes, missing_bytes, available_bytes }| {
            let [bytes, missing, available] = [bytes, missing_bytes, available_bytes].map(|bytes| ByteSize(*bytes));
            writeln!(out, "  {versions} versions, {bytes}. {on} copies at most {missing} of it, with {available} free there")
        })?;
        let change = match outcome {
            Outcome::Planned => "changes its place, one copy after the other",
            Outcome::Moved => "reads the new place",
            Outcome::Withdrawn | Outcome::Forgotten => "reads the place that stays",
        };
        readers.iter().try_for_each(|reader| writeln!(out, "  {reader} {change}"))?;
        next_apply.iter().try_for_each(|container| writeln!(out, "  {container} changes with the next `apply`"))?;
        match outcome {
            Outcome::Planned => writeln!(out, "Nothing was changed. Add --apply to do it"),
            Outcome::Moved => writeln!(out, "Its versions stay on {from} as well, until `zirbana volume move` with `--forget --apply` deletes them there"),
            Outcome::Withdrawn => writeln!(out, "Nothing of it is left on {to}"),
            Outcome::Forgotten => writeln!(out, "Nothing of it is left on {from}"),
        }
    }
}

// --- [PLACES]

struct Dataset<'run> {
    operator: &'run Operator<'run>,
    id: &'run Id<{ Kind::Volume }>,
}

impl Dataset<'_> {
    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.id.into(), reason) }

    fn recorded<'state>(&self, state: &'state Snapshot) -> Result<&'state NamedVolume, DeploymentError> {
        state.volumes.named.get(self.id).ok_or_else(|| self.refuse("is not applied yet, so it holds nothing to move"))
    }

    fn placed<'state>(&self, volume: &'state NamedVolume) -> Result<(&'state Id<{ Kind::SharedFilesystem }>, Uuid, Option<Published>), DeploymentError> {
        match &volume.storage {
            NamedStorage::Shared { filesystem, directory, mounts: Mounts::Versions { published, .. } } => Ok((filesystem, *directory, *published)),
            NamedStorage::Machine { .. } | NamedStorage::Cluster { .. } | NamedStorage::Disk { .. } | NamedStorage::Shared { .. } => Err(self.refuse(
                "holds files that programs write. `volume move` takes volumes with `versions` from one shared filesystem to another. For files, declare a volume of its own there and copy them",
            )),
        }
    }

    async fn between<T>(
        &self,
        state: &Snapshot,
        [from, to]: [&Id<{ Kind::SharedFilesystem }>; 2],
        work: impl AsyncFnOnce(&Machine, [&Mount; 2]) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let environment = self.operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: self.operator.name() })?;
        let has_both = |on: &Name| state.retains_work(on) && [from, to].into_iter().all(|filesystem| filesystems::stands(state, filesystem, on));
        let unmounted = || self.refuse(format!("needs a machine that has {from} and {to} mounted. A whole `apply` with {to} as its `storage` mounts it wherever the volume is read"));
        let declared = environment.machines.iter().find(|machine| has_both(machine.id.name())).ok_or_else(unmounted)?;
        let mounts = [filesystems::mounted(state, from, declared.id.name())?, filesystems::mounted(state, to, declared.id.name())?];
        let machine = Machine::from(self.operator.connections(environment).client(declared, state).await?);
        work(&machine, mounts).await
    }

    async fn versions(&self, machine: &Machine, mount: &Mount, directory: Uuid) -> Result<Option<Versions>, DeploymentError> {
        let opening = async |catalog: Catalog<Receipt<()>>| match catalog.entry(Owner::name(DIRECTORY, directory)).await? {
            Entry::Vacant(_) => Ok(None),
            entry => Ok::<_, VolumeError>(Some(entry.owned()?.volume())),
        };
        self.published(mount.catalog(machine, opening).await?)
    }

    async fn created(&self, machine: &Machine, mount: &Mount, moved: &NamedVolume, directory: Uuid) -> Result<Versions, DeploymentError> {
        let declared = self.operator.environment.and_then(|named| named.volumes.iter().find(|volume| volume.id == *self.id));
        let permissions = declared.map(permissions::declared).transpose()?.unwrap_or(Permissions { .. });
        let receipt = Receipt { volume: moved.volume.clone(), identity: VolumeIdentity { owner: self.id.clone(), archive: moved.archive.clone() }, origin: () };
        let creating = async |catalog: Catalog<Receipt<()>>| match catalog.entry(Owner::name(DIRECTORY, directory)).await? {
            Entry::Vacant(entry) => entry.create(directory, Contents::Versions, &permissions, receipt).await,
            entry => Ok::<_, VolumeError>(entry.owned()?.volume()),
        };
        self.published(Some(mount.catalog(machine, creating).await?))?.ok_or_else(|| self.refuse("has no directory at its new place"))
    }

    fn published(&self, volume: Option<Volume>) -> Result<Option<Versions>, DeploymentError> {
        match volume {
            Some(Volume::Versions(versions)) => Ok(Some(versions)),
            Some(Volume::Data(_)) => Err(self.refuse("holds one set of files at its new place, and no versions")),
            None => Ok(None),
        }
    }

    // --- [MACHINES]

    async fn connect(&self, run: &Run, claim: &Claim, readers: BTreeSet<ComputeTarget>) -> Result<(), DeploymentError> {
        let address = Address::from(self.id);
        let state = claim.state();
        for on in readers.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| state.retains_work(on.name())) {
            let (machine, docker) = (self.machine(&state, on).await?, self.operator.docker(Some(on.name()), &state).await?);
            shared::prepare(run, self.operator, claim, &docker, &machine, &address.child(Segment::Machine(on.name().clone()))).await?;
        }
        Ok(())
    }

    async fn disconnect(&self, state: &Snapshot, volume: &NamedVolume) -> Result<BTreeSet<Name>, DeploymentError> {
        let (_, directory, _) = self.placed(volume)?;
        let machines = volume.storage.targets();
        let leaving = machines.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| state.retains_work(on.name())).map(async |on| {
            self.operator.docker(Some(on.name()), state).await?.remove_volume(&volume.volume).await?;
            shared::disconnect(&self.machine(state, on).await?, [directory]).await.map(|()| on.name().clone())
        });
        Ok(DeploymentError::collected(join_all(leaving).await)?.into_iter().collect())
    }

    async fn machine(&self, state: &Snapshot, on: &Id<{ Kind::Machine }>) -> Result<Machine, DeploymentError> {
        let environment = self.operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: self.operator.name() })?;
        let declared = environment.machines.iter().find(|machine| machine.id == *on).ok_or_else(|| refused(&on.into(), "is not declared"))?;
        Ok(Machine::from(self.operator.connections(environment).client(declared, state).await?))
    }

    async fn delete(&self, claim: &Claim, volume: &NamedVolume) -> Result<(), DeploymentError> {
        let state = claim.state();
        self.disconnect(&state, volume).await?;
        shared::delete(self.operator, &state, VolumeEntry::Named(self.id, volume), async || Ok(())).await?;
        let closing = claim.update(|next| {
            next.volumes.moves.remove(self.id);
            Ok::<_, DeploymentError>(())
        });
        closing.await
    }

    // --- [STAGES]

    fn moved(&self, recorded: &NamedVolume, Move { id, to, .. }: &Move, targets: BTreeSet<ComputeTarget>, published: Option<Published>) -> NamedVolume {
        let mounts = Mounts::Versions { targets, published };
        let storage = NamedStorage::Shared { filesystem: to.clone(), directory: *id, mounts };
        NamedVolume { volume: format!("{}{}.{}", prefix(&self.operator.project), self.id.name(), id.simple()), archive: recorded.archive.clone(), storage }
    }

    async fn review(&self, state: &Snapshot, open: &Move) -> Result<Copying, DeploymentError> {
        let recorded = self.recorded(state)?;
        let (from, directory, _) = self.placed(recorded)?;
        let readers = recorded.storage.targets();
        let unmounted = readers.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| state.retains_work(on.name()) && !filesystems::stands(state, &open.to, on.name())).collect_vec();
        unmounted.is_empty().ok_or_else(|| self.refuse(format!("is read on {}, where {} is not mounted. A whole `apply` with it as `storage` mounts it", unmounted.iter().format(", "), open.to)))?;
        let reviewing = async |machine: &Machine, [near, far]: [&Mount; 2]| {
            let source = self.versions(machine, near, directory).await?.ok_or_else(|| self.refuse(format!("has lost its directory on {from}")))?;
            let copied = match self.versions(machine, far, open.id).await? {
                Some(target) => target.list().await?.into_keys().collect::<BTreeSet<_>>(),
                None => BTreeSet::new(),
            };
            let versions = source.list().await?;
            let missing_bytes = versions.iter().filter(|(id, _)| !copied.contains(id)).map(|(_, stored)| stored.bytes).sum();
            let available_bytes = storage::Filesystem::observe(&machine.root(), &far.path).await?.writable_bytes();
            Ok::<_, DeploymentError>(Copying { on: machine.host().into_owned(), versions: versions.len(), bytes: versions.values().map(|stored| stored.bytes).sum(), missing_bytes, available_bytes })
        };
        self.between(state, [from, &open.to], reviewing).await
    }

    async fn copied(&self, state: &Snapshot, open: &Move) -> Result<NamedVolume, DeploymentError> {
        let recorded = self.recorded(state)?;
        let (from, directory, published) = self.placed(recorded)?;
        let copying = async |machine: &Machine, [near, far]: [&Mount; 2]| {
            let source = self.versions(machine, near, directory).await?.ok_or_else(|| self.refuse(format!("has lost its directory on {from}")))?;
            let target = self.created(machine, far, &self.moved(recorded, open, BTreeSet::new(), None), open.id).await?;
            for (version, stored) in source.list().await?.into_iter().sorted_by_key(|(_, stored)| stored.published) {
                let copied = target.publish(&source.tree(version).await?, stored.published).await?;
                (copied == version).ok_or_else(|| self.refuse(format!("has other files in version {version} than its name says. Publish it again, or let it expire")))?;
            }
            Ok::<_, DeploymentError>(match published {
                Some(Published { version, .. }) => Some(Published { version, folder: target.folder(version).await? }),
                None => None,
            })
        };
        let published = self.between(state, [from, &open.to], copying).await?;
        Ok(self.moved(recorded, open, BTreeSet::new(), published))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn require_settled(state: &Snapshot, volume: &Id<{ Kind::Volume }>) -> Result<(), DeploymentError> {
    let open = state.volumes.moves.get(volume).filter(|moving| moving.ended.is_none());
    open.map_or(Ok(()), |open| Err(refused(&volume.into(), open.to_string())))
}

pub(crate) fn due(placement: &Placement, state: &Snapshot) -> impl Iterator<Item = Note> {
    placement.resources.volumes.iter().filter_map(|volume| {
        let (standing, to) = (standing(&state.volumes, volume), volume.shared_filesystem()?);
        let from = standing.shared_filesystem().filter(|from| *from != to)?;
        Some(Note::DueMove { volume: (&volume.id).into(), from: from.into(), to: to.into() })
    })
}

pub async fn transfer(run: &Run, document: &Document, (environment, volume): (&Name, &Id<{ Kind::Volume }>), host: &Host, course: Course, is_applied: bool) -> Result<Transfer, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let state = run.bounded(async || operator.state().await).await?;
    let dataset = Dataset { operator: &operator, id: volume };
    match course {
        Course::Forward => Box::pin(forward(run, &dataset, &state, is_applied)).await,
        Course::Withdraw => Box::pin(withdraw(run, &dataset, &state, is_applied)).await,
        Course::Forget => Box::pin(forget(run, &dataset, &state, is_applied)).await,
    }
}

async fn forward(run: &Run, dataset: &Dataset<'_>, state: &Snapshot, is_applied: bool) -> Result<Transfer, DeploymentError> {
    let Dataset { operator, id: volume } = *dataset;
    let (standing, ..) = dataset.placed(dataset.recorded(state)?)?;
    let declared = operator.environment.and_then(|named| named.volumes.iter().find(|declared| declared.id == *volume)).and_then(|declared| declared.shared_filesystem());
    let held = state.volumes.moves.get(volume);
    let open = match held {
        Some(moved) if moved.ended.is_some() => return Err(dataset.refuse(moved.to_string())),
        Some(open) => open.clone(),
        None => {
            let to =
                declared.filter(|declared| *declared != standing).ok_or_else(|| dataset.refuse(format!("stands on {standing}, which is its `storage`. State the shared filesystem it moves to")))?;
            Move { id: Uuid::new_v4(), to: to.clone(), since: Timestamp::now(), former: None, ended: None }
        }
    };
    let Readers { processes, containers } = Readers::of(state, volume);
    let copy = match open.former {
        None => Some(run.bounded(async || dataset.review(state, &open).await).await?),
        Some(_) => None,
    };
    let (from, ..) = dataset.placed(open.former.as_ref().map_or_else(|| dataset.recorded(state), Ok)?)?;
    let report = Transfer {
        volume: volume.clone(),
        from: from.clone(),
        to: open.to.clone(),
        copy,
        readers: processes.iter().map(Address::from).collect(),
        next_apply: containers.clone(),
        outcome: if is_applied { Outcome::Moved } else { Outcome::Planned },
    };
    if !is_applied {
        return Ok(report);
    }
    let too_large = |Copying { missing_bytes, available_bytes, .. }: &Copying| missing_bytes > available_bytes;
    let refusal =
        report.copy.as_ref().filter(|copy| too_large(copy)).map(|copy| format!("needs up to {} on {}, which has {} free", ByteSize(copy.missing_bytes), open.to, ByteSize(copy.available_bytes)));
    refusal.map_or(Ok(()), |reason| Err(dataset.refuse(reason)))?;
    let moving = async |claim: &Claim| {
        let begun = claim.update(|next| Ok::<_, DeploymentError>(next.volumes.moves.entry(volume.clone()).or_insert_with(|| open.clone()).clone())).await?;
        let state = claim.state();
        let readers = match &begun.former {
            Some(former) => former.storage.targets(),
            None => {
                let recorded = dataset.recorded(&state)?.clone();
                let (readers, moved) = (recorded.storage.targets(), dataset.copied(&state, &begun).await?);
                let activating = claim.update(|next| {
                    next.volumes.moves.insert(volume.clone(), Move { former: Some(recorded), ..begun });
                    next.volumes.named.insert(volume.clone(), moved);
                    Ok::<_, DeploymentError>(())
                });
                activating.await?;
                readers
            }
        };
        dataset.connect(run, claim, readers).await
    };
    operator.claimed(run, Scope::write([Address::from(volume)]), format_args!("move {volume} to {}", report.to), moving).await?;
    let followed = follow(run, operator, &processes).await;
    followed.map_err(|error| error.during(format!("move the programs of {volume} to {}. Repeat the command to go on, or add `--withdraw` to lead them back", report.to)))?;
    let ending = async |claim: &Claim| {
        let state = claim.state();
        let former = state.volumes.moves.get(volume).and_then(|moving| moving.former.as_ref()).filter(|_| containers.is_empty());
        let left = OptionFuture::from(former.map(|former| dataset.disconnect(&state, former))).await.transpose()?.unwrap_or_default();
        let end = |moving: &mut Move| {
            moving.former.iter_mut().for_each(|former| left.iter().for_each(|on| former.storage.leave(on)));
            moving.ended = Some(Timestamp::now());
        };
        let closing = claim.update(|next| {
            next.volumes.moves.get_mut(volume).into_iter().for_each(end);
            Ok::<_, DeploymentError>(())
        });
        closing.await
    };
    operator.claimed(run, Scope::write([Address::from(volume)]), format_args!("end the move of {volume}"), ending).await?;
    Ok(report)
}

async fn withdraw(run: &Run, dataset: &Dataset<'_>, state: &Snapshot, is_applied: bool) -> Result<Transfer, DeploymentError> {
    let Dataset { operator, id: volume } = *dataset;
    let open = state.volumes.moves.get(volume).filter(|moving| moving.ended.is_none()).ok_or_else(|| dataset.refuse("has no open move. State its former filesystem as `storage` and move it back"))?;
    let (from, ..) = dataset.placed(open.former.as_ref().map_or_else(|| dataset.recorded(state), Ok)?)?;
    let Readers { processes, containers } = Readers::of(state, volume);
    let report = Transfer {
        volume: volume.clone(),
        from: from.clone(),
        to: open.to.clone(),
        copy: None,
        readers: processes.iter().map(Address::from).collect(),
        next_apply: containers,
        outcome: if is_applied { Outcome::Withdrawn } else { Outcome::Planned },
    };
    if !is_applied {
        return Ok(report);
    }
    let returning = async |claim: &Claim| {
        let state = claim.state();
        let (recorded, former) = (dataset.recorded(&state)?.clone(), state.volumes.moves.get(volume).and_then(|moving| moving.former.clone()));
        let Some(former) = former else { return Ok(dataset.moved(&recorded, open, recorded.storage.targets(), None)) };
        let readers = former.storage.targets();
        let restoring = claim.update(|next| {
            next.volumes.named.insert(volume.clone(), former);
            next.volumes.moves.insert(volume.clone(), Move { former: None, ..open.clone() });
            Ok::<_, DeploymentError>(())
        });
        restoring.await?;
        dataset.connect(run, claim, readers).await?;
        Ok::<_, DeploymentError>(recorded)
    };
    let left = operator.claimed(run, Scope::write([Address::from(volume)]), format_args!("take back the move of {volume}"), returning).await?;
    let followed = follow(run, operator, &processes).await;
    followed.map_err(|error| error.during(format!("lead the programs of {volume} back to {}. Repeat the command to go on", report.from)))?;
    let deleting = async |claim: &Claim| dataset.delete(claim, &left).await;
    operator.claimed(run, Scope::write([Address::from(volume)]), format_args!("delete what the move of {volume} left"), deleting).await?;
    Ok(report)
}

async fn forget(run: &Run, dataset: &Dataset<'_>, state: &Snapshot, is_applied: bool) -> Result<Transfer, DeploymentError> {
    let Dataset { operator, id: volume } = *dataset;
    let ended = state.volumes.moves.get(volume).filter(|moving| moving.ended.is_some());
    let (ended, former) = ended.and_then(|moving| Some((moving, moving.former.as_ref()?))).ok_or_else(|| dataset.refuse("has no former place from a finished move"))?;
    let (from, ..) = dataset.placed(former)?;
    let outcome = if is_applied { Outcome::Forgotten } else { Outcome::Planned };
    let report = Transfer { volume: volume.clone(), from: from.clone(), to: ended.to.clone(), copy: None, readers: BTreeSet::new(), next_apply: BTreeSet::new(), outcome };
    if is_applied {
        let deleting = async |claim: &Claim| dataset.delete(claim, former).await;
        operator.claimed(run, Scope::write([Address::from(volume)]), format_args!("delete the former place of {volume}"), deleting).await?;
    }
    Ok(report)
}
