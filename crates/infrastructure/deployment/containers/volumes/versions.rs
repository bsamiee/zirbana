use core::fmt;
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Component, Path, PathBuf};

use bytesize::ByteSize;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, skip_serializing_none};
use tokio::fs::File;
use zirbana::errors::{InvalidValue, grouped};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana::volume::{Access, Volume};
use zirbana_backup::Selection;
use zirbana_machine::{Machine, facts};
use zirbana_placement::placement::Placement;
use zirbana_state::Scope;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Dataset, StoredVersion, Summary, Tree, VersionId, subpath};

use super::shared::SharedVolume;
use crate::application::copies::{Awaited, Converged, Update, Waiting};
use crate::continuity::shared::ArchivedVersion;
use crate::errors::refused;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::replicas::{Member, Service};
use crate::state::volumes::{Layout, MoveStage, Published, StoredVolume};
use crate::state::work::continuity::Data;
use crate::state::work::workloads::Container;
use crate::{DeploymentError, during};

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
        Self { processes: state.processes().map(|(process, _)| process).filter(reads).collect(), containers: containers.map(|(address, _)| address.clone()).collect() }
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
    pub(super) fn versioned(operator: &'run Operator<'run>, state: &'run Snapshot, id: &Id<{ Kind::Volume }>) -> Result<Self, DeploymentError> {
        let recorded = state.volumes.at(&id.into()).ok_or_else(|| refused(&id.into(), "is not applied yet. `zirbana apply` creates it, and its programs wait for the first version"))?;
        match (Self::of(operator, state, recorded), recorded.claim()) {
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
        let open = self.state.volumes.moves.get(self.recorded.key).filter(|moving| !matches!(moving.stage, MoveStage::Moved { .. }));
        open.map_or(Ok(self), |open| Err(self.refuse(open)))
    }

    pub(super) fn scope(&self) -> Scope { Scope::write([Address::from(self.id)]) }

    fn keep(&self) -> Option<SignedDuration> {
        let declared = self.operator.find::<Volume>(self.id)?;
        if let Access::Versions(policy) = declared.access { Some(*policy.keep.as_ref()) } else { None }
    }

    fn is_selected(&self, version: VersionId) -> bool { self.recorded.published().is_some_and(|published| published.version == version) }

    fn readers(&self, stored: &StoredVersion) -> impl Iterator<Item = &'run Address> + use<'run> {
        let (id, folder) = (self.id, subpath(stored.folder));
        let mounted = self.state.copies().filter_map(move |(process, _, member)| Some((process, Path::new(member.volumes.get(id)?.subpath.as_deref()?))));
        mounted.filter(move |(_, mounted)| *mounted == folder).map(|(process, _)| process)
    }

    // --- [MACHINES]

    async fn opened<T>(&self, work: impl AsyncFnOnce(&Machine, &Mount, &mut zirbana_volumes::Volume<Dataset>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let opening = async || {
            let opened = async |machine: &Machine, mount: &Mount| work(machine, mount, &mut self.open(machine, mount).await?).await;
            self.operator.with_mount(self.state, self.filesystem, opened).await
        };
        self.operator.run.bounded(opening).await
    }

    async fn list(&self) -> Result<BTreeMap<VersionId, StoredVersion>, DeploymentError> { self.opened(async |_, _, dataset| Ok(dataset.contents.versions.clone())).await }

    // --- [READERS]

    pub(super) async fn lead(
        &self,
        readers: &Readers,
        command: impl fmt::Display,
        change: impl AsyncFnOnce(&Claimed<'_>) -> Result<(), DeploymentError>,
        remedy: String,
    ) -> Result<(), DeploymentError> {
        self.operator.claimed(self.scope(), command, change).await?;
        self.operator.follow_readers(&readers.processes).await.map_err(during(remedy))
    }

    // --- [PUBLICATION]

    async fn receive(&self, source: &Tree, is_applied: bool) -> Result<(VersionId, Option<Upload>), DeploymentError> {
        let receiving = async |machine: &Machine, mount: &Mount, dataset: &mut zirbana_volumes::Volume<Dataset>| {
            let publication = dataset.review(source).await?;
            let Summary { id: version, files, bytes, .. } = publication.summary;
            let upload = Upload::review(self.id, &[(files, bytes)], publication.missing_bytes, machine, mount).await?;
            OptionFuture::from(is_applied.then(|| publication.publish(Timestamp::now()))).await.transpose()?;
            Ok::<_, DeploymentError>((version, Some(upload)))
        };
        self.opened(receiving).await
    }

    async fn restore(&self, archived: &ArchivedVersion<'_>) -> Result<(), DeploymentError> {
        let file = archived.download().await?;
        self.opened(async |_, _, dataset| Ok(dataset.unpack(archived.version, File::from_std(file.reopen()?), Timestamp::now()).await?)).await
    }

    async fn select(&self, version: VersionId, upload: Option<Upload>, is_applied: bool) -> Result<Publication, DeploymentError> {
        let Self { operator, state, id, .. } = *self;
        let readers = Readers::of(state, id);
        let interrupted = readers.processes.iter().filter(|reference| state.process(reference).is_some_and(|process| process.has_to_stop())).cloned().collect();
        let report = Publication {
            volume: id.clone(),
            version,
            former: self.recorded.published().map(|published| published.version),
            upload,
            readers,
            interrupted,
            deleted: BTreeSet::new(),
            applied: is_applied,
        };
        if !is_applied {
            return Ok(report);
        }
        let selecting = async |claimed: &Claimed<'_>| {
            let folder = SharedVolume::versioned(claimed, &claimed.state(), id)?.settled()?.opened(async |_, _, dataset| Ok(dataset.renew(version).await?)).await?;
            Ok(claimed.claim.update(|next| next.volumes.stored.get_mut(self.recorded.key).into_iter().for_each(|volume| volume.publish(Some(Published { version, folder })))).await?)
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
        self.opened(async |_, _, dataset| Ok(dataset.retain(is_needed, keep, Timestamp::now()).await?)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn publish_version(&self, volume: &Id<{ Kind::Volume }>, origin: &Origin, is_applied: bool) -> Result<Publication, DeploymentError> {
        let state = self.state().await?;
        let target = SharedVolume::versioned(self, &state, volume)?.settled()?;
        let (version, upload) = match origin {
            Origin::Folder(path) => target.receive(&Tree::new(Machine::LOCAL, fs_err::tokio::canonicalize(self.host.root.join(path)).await?), is_applied).await?,
            Origin::Volume { volume, path } => target.receive(&self.run.bounded(async || self.files(&state, volume, path).await).await?, is_applied).await?,
            Origin::Archive(selection) => {
                let archived = ArchivedVersion::find(self, Data::Volume(volume.into()), &state, selection).await?;
                OptionFuture::from(is_applied.then(|| target.restore(&archived))).await.transpose()?;
                (archived.version, None)
            }
        };
        Box::pin(target.select(version, upload, is_applied)).await
    }

    pub async fn select_version(&self, volume: &Id<{ Kind::Volume }>, digits: &str, is_applied: bool) -> Result<Publication, DeploymentError> {
        let state = self.state().await?;
        let volume = SharedVolume::versioned(self, &state, volume)?.settled()?;
        let version = match volume.list().await?.into_keys().filter(|version| version.to_string().starts_with(digits)).collect::<Vec<_>>().as_slice() {
            [] => return Err(volume.refuse(format!("has no version `{digits}`. `zirbana volume versions` lists those it keeps"))),
            [version] => *version,
            several => return Err(volume.refuse(format!("has {} for `{digits}`. State more digits", several.iter().format(" and ")))),
        };
        Box::pin(volume.select(version, None, is_applied)).await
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
        let recorded = state.volumes.at(&volume.into()).ok_or_else(|| refuse("is not applied yet, so there are no files to publish".to_owned()))?;
        (!recorded.awaits_version()).ok_or_else(|| refuse("has no version yet".to_owned()))?;
        let (machine, folder): (Machine, PathBuf) = match (recorded.shared_filesystem().zip(recorded.directory()), recorded.on.iter().find_map(ComputeTarget::try_as_machine_ref)) {
            (Some((filesystem, (_, id))), _) => self.with_mount(state, filesystem, async |machine: &Machine, mount: &Mount| Ok((machine.clone(), mount.directory(id)))).await?,
            (None, Some(on)) => {
                let client = self.client(self.require(on)?, state).await?;
                let folder = match state.directory(recorded, on.name()) {
                    Some(directory) => directory?.path(),
                    None => self.engine(&client)?.volume(&recorded.volume).await?.ok_or_else(|| refuse("has lost its Docker volume".to_owned()))?.mountpoint.into(),
                };
                (client.into(), folder)
            }
            (None, None) => return Err(refuse("is on no machine, so state a folder on this computer".to_owned())),
        };
        Ok(Tree::new(machine.root(), folder.join(recorded.source().subpath.unwrap_or_default()).join(path)))
    }

    pub(super) async fn follow_readers(&self, readers: &BTreeSet<ProcessReference>) -> Result<(), DeploymentError> {
        let changing = |state: &Snapshot| {
            let is_reached = |on: &ComputeTarget| !state.target(on).is_down();
            let changes = |member: &Member| match member.service {
                Service::Starting { .. } | Service::Leaving { .. } => true,
                Service::Serving => member.is_outdated(state),
                Service::Stopped => false,
            };
            let is_changing = |process: &&ProcessReference| {
                let mut members = state.replicas_of(Address::from(*process)).members.values();
                members.any(|member| is_reached(&member.on) && changes(member)) || state.process(process).is_some_and(|process| process.is_starting())
            };
            Ok(readers.iter().filter(is_changing).cloned().collect())
        };
        let is_stuck = |waiting: &Waiting| matches!(waiting.awaited, Awaited::Preparation | Awaited::Repair);
        let goes_on = |converged: &Converged, process: &ProcessReference| converged.failures.is_empty() && !converged.waiting.get(process).is_some_and(is_stuck);
        let Converged { waiting, failures, .. } = self.settle_copies(Update::Recreate, changing, goes_on).await?;
        let stuck = waiting.into_iter().filter(|(_, waiting)| is_stuck(waiting)).map(|(process, waiting)| waiting.reason.at(Address::from(&process)));
        DeploymentError::all(failures.into_iter().chain(stuck))
    }

    // --- [RETENTION]

    pub(crate) async fn expire_versions(&self, state: &Snapshot, is_applied: bool) {
        let settled = self.environment.volumes.iter().filter_map(|volume| SharedVolume::versioned(self, state, &volume.id).and_then(SharedVolume::settled).ok());
        let expiring = settled.filter(|volume| is_applied || Readers::of(state, volume.id).containers.is_empty()).map(async |volume| match volume.expire().await {
            Ok(deleted) => deleted.iter().for_each(|version| tracing::info!(volume = %volume.id, %version, "deleted a version that nothing read for the time in `keep`")),
            Err(error) => tracing::warn!(volume = %volume.id, error = %Report::new(error), "versions that nothing reads stay until the next run"),
        });
        join_all(expiring).await;
    }
}

// --- [FIRST_VERSION]

pub(crate) fn awaited<'mounts, M>(declared: &[Volume<M>], state: Option<&Snapshot>, mounts: impl IntoIterator<Item = &'mounts Id<{ Kind::Volume }>>) -> Option<&'mounts Id<{ Kind::Volume }>> {
    let has_versions = |mounted: &Id<{ Kind::Volume }>| declared.iter().any(|volume| volume.id == *mounted && volume.shared_filesystem().is_some() && matches!(volume.access, Access::Versions(_)));
    let recorded = |mounted: &Id<{ Kind::Volume }>| state.and_then(|state| state.volumes.declared(mounted));
    mounts.into_iter().find(|mounted| has_versions(mounted) && recorded(mounted).is_none_or(StoredVolume::awaits_version))
}

pub(crate) fn waiting(placement: &Placement, state: Option<&Snapshot>) -> BTreeMap<Address, BTreeSet<Address>> {
    let processes = placement.processes.iter().map(|run| (run.address(), &run.mounts));
    let containers = placement.resources.containers.iter().map(|container| (Address::from(&container.id), &container.mounts));
    let waiting = processes.chain(containers).filter_map(|(program, mounts)| Some((awaited(&placement.resources.volumes, state, mounts.values())?.into(), [program])));
    grouped(waiting)
}
