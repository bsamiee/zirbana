use core::fmt;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Component, Path, PathBuf};

use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, skip_serializing_none};
use tokio::fs::File;
use uuid::Uuid;
use zirbana::errors::{InvalidValue, grouped};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana::volume::{Access, Storage, Volume};
use zirbana_backup::Selection;
use zirbana_machine::{Machine, facts};
use zirbana_placement::placement::Placement;
use zirbana_state::Scope;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::versions::Versions;
use zirbana_volumes::{StoredVersion, Summary, Tree, VersionId, subpath};

use super::shared::SharedVolume;
use crate::DeploymentError;
use crate::application::copies::{Converged, Renewal, Update, Waiting};
use crate::continuity::shared::ArchivedVersion;
use crate::errors::refused;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::replicas::{Member, Service};
use crate::state::volumes::{Layout, MoveStage, NamedVolume, Place, Published};
use crate::state::work::continuity::Data;
use crate::state::work::workloads::Container;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "A folder on this computer, `volume:NAME/PATH` for a folder of another volume, or `archive:latest` or `archive:UUID` for the version of an archive")]
pub enum Origin {
    Folder(PathBuf),
    Volume { volume: Id<{ Kind::Volume }>, path: PathBuf },
    Archive(Selection),
}

impl FromStr for Origin {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        let (volume, path) = text.split_once('/').unwrap_or((text, ""));
        match (text.strip_prefix("archive:"), volume.starts_with("volume:")) {
            (Some(archive), _) => archive.parse().map(Self::Archive).map_err(|_| InvalidValue::new("`archive:latest` or `archive:UUID`", text.to_owned())),
            (None, true) => Ok(Self::Volume { volume: volume.parse()?, path: path.into() }),
            (None, false) => Ok(Self::Folder(text.into())),
        }
    }
}

// --- [REPORTS]

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Readers {
    pub processes: BTreeSet<ProcessReference>,
    pub containers: BTreeSet<Address>,
}

impl Readers {
    pub(super) fn of(state: &Snapshot, volume: &Id<{ Kind::Volume }>) -> Self {
        let reads = |process: &ProcessReference| {
            let (_, versions) = state.versions(&process.app);
            let mut declared = versions.both().into_iter().flatten().filter_map(|release| release.contents.app.process(&process.process));
            declared.any(|declared| declared.mounts.values().any(|mounted| mounted == volume))
        };
        let containers = state.works::<Container>().filter(|(_, container)| container.declared.mounts.values().any(|mounted| mounted == volume));
        Self {
            processes: state.replicas.keys().filter_map(|process| ProcessReference::try_from(process).ok()).filter(reads).collect(),
            containers: containers.map(|(address, _)| address.clone()).collect(),
        }
    }

    pub(super) fn listed(&self, change: impl Fn(&ProcessReference) -> &'static str) -> impl fmt::Display {
        fmt::from_fn(move |out| {
            self.processes.iter().try_for_each(|process| writeln!(out, "  {process} {}", change(process)))?;
            self.containers.iter().try_for_each(|container| writeln!(out, "  {container} changes to it with the next `apply`"))
        })
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    pub on: String,
    pub versions: usize,
    pub files: usize,
    pub bytes: u64,
    pub missing_bytes: u64,
    pub available_bytes: u64,
}

impl Upload {
    pub(super) async fn review(volume: &Id<{ Kind::Volume }>, versions: &[(usize, u64)], missing_bytes: u64, machine: &Machine, mount: &Mount) -> Result<Self, DeploymentError> {
        let (on, available_bytes) = (machine.host().into_owned(), facts::storage::Filesystem::observe(&machine.root(), &mount.path).await?.writable_bytes());
        let too_large = || refused(&volume.into(), format!("needs {} more in `{}` of {on}, which has {} free", ByteSize(missing_bytes), mount.path.display(), ByteSize(available_bytes)));
        (missing_bytes <= available_bytes).ok_or_else(too_large)?;
        let (files, bytes) = versions.iter().fold((0, 0), |(files, bytes), (more, size)| (files + more, bytes + size));
        Ok(Self { on, versions: versions.len(), files, bytes, missing_bytes, available_bytes })
    }
}

impl fmt::Display for Upload {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { on, versions, files, .. } = self;
        let [bytes, missing, available] = [self.bytes, self.missing_bytes, self.available_bytes].map(ByteSize);
        write!(out, "{files} files")?;
        (*versions > 1).then(|| write!(out, " in {versions} versions")).transpose()?;
        write!(out, ", {bytes}. {on} writes at most {missing} of it, with {available} free there")
    }
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Publication {
    pub volume: Id<{ Kind::Volume }>,
    pub version: VersionId,
    pub former: Option<VersionId>,
    pub upload: Option<Upload>,
    pub readers: Readers,
    pub interrupted: BTreeSet<ProcessReference>,
    pub deleted: BTreeSet<VersionId>,
    pub applied: bool,
}

impl fmt::Display for Publication {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { volume, version, former, upload, readers, interrupted, deleted, applied } = self;
        writeln!(out, "{volume}: version {version}")?;
        upload.iter().try_for_each(|upload| writeln!(out, "  {upload}"))?;
        former.iter().filter(|former| *former != version).try_for_each(|former| writeln!(out, "  takes the place of {former}. `zirbana volume select` returns to it"))?;
        let change = |reader: &ProcessReference| match (*applied, interrupted.contains(reader)) {
            (true, _) => "reads it",
            (false, true) => "changes to it, and each copy stops before the next one starts",
            (false, false) => "changes to it, one copy after the other",
        };
        write!(out, "{}", readers.listed(change))?;
        deleted.iter().try_for_each(|version| writeln!(out, "  version {version} is deleted, as nothing had read it for the time in `keep`"))?;
        (!applied).then(|| writeln!(out, "Add --apply to publish it")).transpose().map(drop)
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub volume: Id<{ Kind::Volume }>,
    pub versions: BTreeMap<VersionId, Version>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub files: usize,
    pub bytes: u64,
    #[schemars(with = "String")]
    pub published: Timestamp,
    pub selected: bool,
    pub readers: BTreeSet<Address>,
    #[schemars(with = "Option<String>")]
    pub kept_until: Option<Timestamp>,
}

impl fmt::Display for Listing {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { volume, versions } = self;
        if versions.is_empty() {
            return writeln!(out, "{volume} has no version yet. `zirbana volume publish` adds the first one");
        }
        versions.iter().sorted_by_key(|(_, version)| version.published).rev().try_for_each(|(id, Version { files, bytes, published, selected, readers, kept_until })| {
            write!(out, "{id} {published} {files} files, {}", ByteSize(*bytes))?;
            selected.then(|| write!(out, ", selected")).transpose()?;
            (!readers.is_empty()).then(|| write!(out, ", read by {}", readers.iter().format(", "))).transpose()?;
            kept_until.iter().try_for_each(|until| write!(out, ", kept until {until}"))?;
            writeln!(out)
        })
    }
}

// --- [VOLUMES]

impl<'run> SharedVolume<'run> {
    pub(super) fn versioned(operator: &'run Operator<'run>, state: &'run Snapshot, id: &'run Id<{ Kind::Volume }>) -> Result<Self, DeploymentError> {
        let recorded = state.volumes.named.get(id).ok_or_else(|| refused(&id.into(), "is not applied yet. `zirbana apply` creates it, and its programs wait for the first version"))?;
        match (Self::of(operator, state, id, recorded), recorded.claim()) {
            (Some(shared), _) if matches!(recorded.layout(), Some(Layout::Versions { .. })) => Ok(shared),
            (_, Some((cluster, _))) => Err(refused(&id.into(), format!("is in {cluster}, where `volume publish` does not reach it yet. State a shared filesystem as its `storage`"))),
            (_, None) => Err(refused(
                &id.into(),
                "holds files that programs write, and no versions. For versions, state a shared filesystem as `storage`, and `access: { versions: { keep: '30d' } }`. \
                 To bring files elsewhere, declare a volume of its own there and copy them",
            )),
        }
    }

    pub(super) fn settled(self) -> Result<Self, DeploymentError> {
        let open = self.state.volumes.moves.get(self.id).filter(|moving| !matches!(moving.stage, MoveStage::Moved { .. }));
        open.map_or(Ok(self), |open| Err(self.refuse(open.to_string())))
    }

    pub(super) fn scope(&self) -> Scope { Scope::write([Address::from(self.id)]) }

    fn keep(&self) -> Option<SignedDuration> {
        let declared = self.operator.find::<Volume>(self.id)?;
        if let Access::Versions(policy) = declared.access { Some(*policy.keep.as_ref()) } else { None }
    }

    fn is_selected(&self, version: VersionId) -> bool { self.recorded.published().is_some_and(|published| published.version == version) }

    fn readers(&self, stored: &StoredVersion) -> impl Iterator<Item = &'run Address> + use<'run> {
        let (id, folder) = (self.id, subpath(stored.folder));
        let members = self.state.replicas.iter().flat_map(|(process, replicas)| replicas.members.values().map(move |member| (process, member)));
        members.filter(move |(_, member)| member.volumes.get(id).and_then(|source| source.subpath.as_deref()).is_some_and(|mounted| Path::new(mounted) == folder)).map(|(process, _)| process)
    }

    // --- [MACHINES]

    pub(super) async fn versions(&self, machine: &Machine, mount: &Mount) -> Result<Versions, DeploymentError> {
        self.open(machine, mount).await?.try_as_versions().ok_or_else(|| self.refuse("holds one set of files that its programs write, and no versions"))
    }

    async fn opened<T>(&self, work: impl AsyncFnOnce(&Machine, &Mount, &Versions) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let opening = async || {
            let opened = async |machine: &Machine, mount: &Mount| work(machine, mount, &self.versions(machine, mount).await?).await;
            self.operator.with_mount(self.state, self.filesystem, opened).await
        };
        self.operator.run.bounded(opening).await
    }

    async fn list(&self) -> Result<BTreeMap<VersionId, StoredVersion>, DeploymentError> { self.opened(async |_, _, versions| Ok(versions.list().await?)).await }

    // --- [READERS]

    pub(super) async fn lead(
        &self,
        readers: &Readers,
        command: impl fmt::Display,
        change: impl AsyncFnOnce(&Claimed<'_>) -> Result<(), DeploymentError>,
        remedy: String,
    ) -> Result<(), DeploymentError> {
        self.operator.claimed(self.scope(), command, change).await?;
        self.operator.follow_readers(&readers.processes).await.map_err(|error| error.during(remedy))
    }

    // --- [PUBLICATION]

    async fn receive(&self, source: &Tree, is_applied: bool) -> Result<(VersionId, Option<Published>, Option<Upload>), DeploymentError> {
        let receiving = async |machine: &Machine, mount: &Mount, versions: &Versions| {
            let publication = versions.review(source).await?;
            let Summary { id: version, files, bytes, .. } = publication.summary;
            let upload = Upload::review(self.id, &[(files, bytes)], publication.missing_bytes, machine, mount).await?;
            if !is_applied {
                return Ok((version, None, Some(upload)));
            }
            publication.publish(Timestamp::now()).await?;
            Ok::<_, DeploymentError>((version, Some(Published { version, folder: versions.folder(version).await? }), Some(upload)))
        };
        self.opened(receiving).await
    }

    async fn restore(&self, archived: &ArchivedVersion<'_>) -> Result<Published, DeploymentError> {
        let (file, version) = (archived.download().await?, archived.summary.id);
        let unpacking = async |_: &Machine, _: &Mount, versions: &Versions| {
            let restoration = versions.restoration(Uuid::new_v5(&self.directory, version.to_string().as_bytes()));
            restoration.discard().await?;
            let staged = restoration.stage(File::from_std(file.reopen()?)).await?;
            if staged == version {
                restoration.install(Timestamp::now()).await?;
            }
            restoration.discard().await?;
            (staged == version).ok_or_else(|| self.refuse(format!("got version {staged} out of an archive of {version}")))?;
            Ok::<_, DeploymentError>(Published { version, folder: versions.folder(version).await? })
        };
        self.opened(unpacking).await
    }

    async fn select(&self, version: VersionId, selected: Option<Published>, upload: Option<Upload>) -> Result<Publication, DeploymentError> {
        let Self { operator, state, id, .. } = *self;
        let readers = Readers::of(state, id);
        let interrupted = readers.processes.iter().filter(|process| state.has_to_stop(process)).cloned().collect();
        let report = Publication {
            volume: id.clone(),
            version,
            former: self.recorded.published().map(|published| published.version),
            upload,
            readers,
            interrupted,
            deleted: BTreeSet::new(),
            applied: selected.is_some(),
        };
        let Some(selected) = selected else { return Ok(report) };
        let selecting = async |claimed: &Claimed<'_>| {
            SharedVolume::versioned(claimed, &claimed.state(), id)?.settled()?.opened(async |_, _, versions| Ok(versions.renew(selected.version).await?)).await?;
            let publishing = claimed.claim.update(|next| {
                next.volumes.named.get_mut(id).into_iter().for_each(|volume| volume.publish(Some(selected)));
                Ok::<_, DeploymentError>(())
            });
            publishing.await
        };
        let remedy = format!("move the programs of {id} to its selected version. `zirbana volume select` returns to the former one");
        self.lead(&report.readers, format_args!("select a version of {id}"), selecting, remedy).await?;
        let state = operator.state().await?;
        let deleted = if report.readers.containers.is_empty() { SharedVolume::versioned(operator, &state, id)?.expire().await? } else { BTreeSet::new() };
        Ok(Publication { deleted, ..report })
    }

    // --- [RETENTION]

    async fn expire(&self) -> Result<BTreeSet<VersionId>, DeploymentError> {
        let Some(keep) = self.keep() else { return Ok(BTreeSet::new()) };
        let is_needed = |id: &VersionId, stored: &StoredVersion| self.is_selected(*id) || self.readers(stored).next().is_some();
        self.opened(async |_, _, versions| Ok(versions.retain(is_needed, keep, Timestamp::now()).await?.expired)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn publish_version(&self, volume: &Id<{ Kind::Volume }>, origin: &Origin, is_applied: bool) -> Result<Publication, DeploymentError> {
        let state = self.state().await?;
        let target = SharedVolume::versioned(self, &state, volume)?.settled()?;
        let (version, selected, upload) = match origin {
            Origin::Folder(path) => target.receive(&Tree::new(Machine::LOCAL, fs_err::tokio::canonicalize(self.host.root.join(path)).await?), is_applied).await?,
            Origin::Volume { volume, path } => target.receive(&self.run.bounded(async || self.files(&state, volume, path).await).await?, is_applied).await?,
            Origin::Archive(selection) => {
                let archived = ArchivedVersion::find(self, Data::Volume(volume.into()), &state, selection).await?;
                (archived.summary.id, if is_applied { Some(target.restore(&archived).await?) } else { None }, None)
            }
        };
        Box::pin(target.select(version, selected, upload)).await
    }

    pub async fn select_version(&self, volume: &Id<{ Kind::Volume }>, digits: &str, is_applied: bool) -> Result<Publication, DeploymentError> {
        let state = self.state().await?;
        let volume = SharedVolume::versioned(self, &state, volume)?.settled()?;
        let fitting = volume.list().await?.into_iter().filter(|(id, _)| id.to_string().starts_with(digits)).map(|(version, stored)| Published { version, folder: stored.folder });
        let selected = match fitting.collect::<Vec<_>>().as_slice() {
            [] => return Err(volume.refuse(format!("has no version `{digits}`. `zirbana volume versions` lists those it keeps"))),
            [fitting] => *fitting,
            several => return Err(volume.refuse(format!("has {} for `{digits}`. State more digits", several.iter().map(|fitting| fitting.version).format(" and ")))),
        };
        Box::pin(volume.select(selected.version, is_applied.then_some(selected), None)).await
    }

    pub async fn list_versions(&self, volume: &Id<{ Kind::Volume }>) -> Result<Listing, DeploymentError> {
        let state = self.state().await?;
        let volume = SharedVolume::versioned(self, &state, volume)?;
        let versions = volume.list().await?.into_iter().map(|(id, stored)| {
            let kept_until = stored.unused_since.zip(volume.keep()).and_then(|(since, keep)| since.checked_add(keep).ok());
            let (selected, readers) = (volume.is_selected(id), volume.readers(&stored).cloned().collect());
            (id, Version { files: stored.files, bytes: stored.bytes, published: stored.published, selected, readers, kept_until })
        });
        Ok(Listing { volume: volume.id.clone(), versions: versions.collect() })
    }

    async fn files(&self, state: &Snapshot, volume: &Id<{ Kind::Volume }>, path: &Path) -> Result<Tree, DeploymentError> {
        let refuse = |reason: String| refused(&volume.into(), reason);
        path.components().all(|part| matches!(part, Component::Normal(_))).ok_or_else(|| refuse(format!("holds no folder `{}`", path.display())))?;
        let recorded = state.volumes.named.get(volume).ok_or_else(|| refuse("is not applied yet, so there are no files to publish".to_owned()))?;
        (!recorded.awaits_version()).ok_or_else(|| refuse("has no version yet".to_owned()))?;
        let (machine, folder): (Machine, PathBuf) = match (&recorded.place, recorded.on.iter().find_map(ComputeTarget::try_as_machine_ref)) {
            (Place::Directory { storage: Storage::Filesystem(filesystem), id, .. }, _) =>
                self.with_mount(state, filesystem, async |machine: &Machine, mount: &Mount| Ok((machine.clone(), mount.directory(*id)))).await?,
            (Place::Directory { storage: Storage::Disk(disk), id, .. }, Some(machine)) => {
                let (_, mount) = state.disk_mount(&disk.into(), machine.name())?;
                (self.client(self.require(machine)?, state).await?.into(), mount.directory(*id))
            }
            (Place::Docker { .. }, Some(machine)) => {
                let client = self.client(self.require(machine)?, state).await?;
                let current = self.engine(&client)?.volume(&recorded.volume).await?.ok_or_else(|| refuse("has lost its Docker volume".to_owned()))?;
                (client.into(), PathBuf::from(current.mountpoint))
            }
            (Place::Docker { .. } | Place::Claim { .. } | Place::Directory { .. }, _) => return Err(refuse("is on no machine, so state a folder on this computer".to_owned())),
        };
        Ok(Tree::new(machine.root(), folder.join(recorded.source().subpath.unwrap_or_default()).join(path)))
    }

    pub(super) async fn follow_readers(&self, readers: &BTreeSet<ProcessReference>) -> Result<(), DeploymentError> {
        let changing = |state: &Snapshot| {
            let is_reached = |on: &ComputeTarget| on.try_as_machine_ref().is_none_or(|machine| !state.is_down(machine.name()));
            let changes = |member: &Member| match member.service {
                Service::Starting { .. } | Service::Leaving { .. } => true,
                Service::Serving => member.is_outdated(state),
                Service::Stopped => false,
            };
            let is_changing = |process: &&ProcessReference| {
                let mut members = state.replicas.get(&Address::from(*process)).into_iter().flat_map(|replicas| replicas.members.values());
                members.any(|member| is_reached(&member.on) && changes(member)) || state.is_starting(process)
            };
            Ok(readers.iter().filter(is_changing).cloned().collect())
        };
        let is_stuck = |waiting: &Waiting| matches!(waiting, Waiting::Unprepared { .. } | Waiting::Outdated { renewal: Renewal::Failed(_) | Renewal::Postponed(_), .. });
        let goes_on = |converged: &Converged, process: &ProcessReference| converged.failures.is_empty() && !converged.waiting.get(process).is_some_and(is_stuck);
        let Converged { waiting, failures, .. } = self.settle_copies(Update::Recreate, changing, goes_on).await?;
        let stuck = waiting.into_iter().filter(|(_, waiting)| is_stuck(waiting)).map(|(process, waiting)| refused(&(&process).into(), waiting.to_string()));
        DeploymentError::all(failures.into_iter().chain(stuck))
    }

    // --- [RETENTION]

    pub(crate) async fn discard_versions(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        self.expire_versions(&state, |volume| Readers::of(&state, volume).containers.is_empty()).await;
        Ok(())
    }

    pub(crate) async fn expire_versions(&self, state: &Snapshot, is_current: impl Fn(&Id<{ Kind::Volume }>) -> bool) {
        let declared = self.environment.volumes.iter().filter(|volume| matches!(volume.access, Access::Versions(_)) && is_current(&volume.id));
        let expiring = declared.filter_map(|volume| SharedVolume::versioned(self, state, &volume.id).and_then(SharedVolume::settled).ok()).map(async |volume| match volume.expire().await {
            Ok(deleted) => deleted.iter().for_each(|version| tracing::info!(volume = %volume.id, %version, "deleted a version that nothing read for the time in `keep`")),
            Err(error) => tracing::warn!(volume = %volume.id, error = %Report::new(error), "versions that nothing reads stay until the next run"),
        });
        join_all(expiring).await;
    }
}

// --- [FIRST_VERSION]

pub(crate) fn awaited<'mounts, M>(declared: &[Volume<M>], state: Option<&Snapshot>, mounts: impl IntoIterator<Item = &'mounts Id<{ Kind::Volume }>>) -> Option<&'mounts Id<{ Kind::Volume }>> {
    let has_versions = |mounted: &Id<{ Kind::Volume }>| declared.iter().any(|volume| volume.id == *mounted && volume.shared_filesystem().is_some() && matches!(volume.access, Access::Versions(_)));
    let recorded = |mounted: &Id<{ Kind::Volume }>| state.and_then(|state| state.volumes.named.get(mounted));
    mounts.into_iter().find(|mounted| has_versions(mounted) && recorded(mounted).is_none_or(NamedVolume::awaits_version))
}

pub(crate) fn waiting(placement: &Placement, state: Option<&Snapshot>) -> BTreeMap<Address, BTreeSet<Address>> {
    let processes = placement.processes.iter().map(|run| (run.address(), &run.mounts));
    let containers = placement.resources.containers.iter().map(|container| (Address::from(&container.id), &container.mounts));
    let waiting = processes.chain(containers).filter_map(|(program, mounts)| Some((awaited(&placement.resources.volumes, state, mounts.values())?.into(), [program])));
    grouped(waiting)
}
