use core::fmt;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Component, Path, PathBuf};

use bytesize::ByteSize;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::DeserializeFromStr;
use tokio::fs::File;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana::volume::Access;
use zirbana_backup::Selection;
use zirbana_machine::{Machine, facts::storage};
use zirbana_placement::placement::Placement;
use zirbana_state::Scope;
use zirbana_volumes::catalog::{Catalog, Volume};
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::versions::Versions;
use zirbana_volumes::{Tree, VersionId, VolumeError, subpath};

use super::transfer::require_settled;
use crate::DeploymentError;
use crate::application::copies::{self, Converged, Renewal, Waiting};
use crate::continuity::shared::ArchivedVersion;
use crate::definition::target;
use crate::errors::refused;
use crate::host::{Host, Run};
use crate::machines::filesystems;
use crate::operator::Operator;
use crate::releases::rollouts::failures;
use crate::releases::standing::{self, Standing};
use crate::state::replicas::{Member, Service};
use crate::state::volumes::{Mounts, NamedStorage, NamedVolume, Published};
use crate::state::work::Resource;
use crate::state::work::continuity::Data;
use crate::state::work::workloads::Container;
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_secs(2);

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

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Publication {
    pub volume: Id<{ Kind::Volume }>,
    pub version: VersionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub former: Option<VersionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload: Option<Upload>,
    pub readers: BTreeSet<Address>,
    pub interrupted: BTreeSet<Address>,
    pub next_apply: BTreeSet<Address>,
    pub deleted: BTreeSet<VersionId>,
    pub applied: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    pub files: usize,
    pub bytes: u64,
    pub missing_bytes: u64,
    pub available_bytes: u64,
}

impl fmt::Display for Publication {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { volume, version, former, upload, readers, interrupted, next_apply, deleted, applied } = self;
        writeln!(out, "{volume}: version {version}")?;
        if let Some(Upload { files, bytes, missing_bytes, available_bytes }) = upload {
            writeln!(out, "  {files} files, {}. {} of it are new there, with {} free", ByteSize(*bytes), ByteSize(*missing_bytes), ByteSize(*available_bytes))?;
        }
        former.iter().filter(|former| *former != version).try_for_each(|former| writeln!(out, "  takes the place of {former}. `zirbana volume select` returns to it"))?;
        let change = |reader| match (*applied, interrupted.contains(reader)) {
            (true, _) => "reads it",
            (false, true) => "changes to it, and each copy stops before the next one starts",
            (false, false) => "changes to it, one copy after the other",
        };
        readers.iter().try_for_each(|reader| writeln!(out, "  {reader} {}", change(reader)))?;
        next_apply.iter().try_for_each(|container| writeln!(out, "  {container} changes to it with the next `apply`"))?;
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

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub files: usize,
    pub bytes: u64,
    #[schemars(with = "String")]
    pub published: Timestamp,
    pub selected: bool,
    pub readers: BTreeSet<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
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

// --- [READERS]

pub(super) struct Readers {
    pub(super) processes: BTreeSet<ProcessReference>,
    pub(super) containers: BTreeSet<Address>,
}

impl Readers {
    pub(super) fn of(state: &Snapshot, volume: &Id<{ Kind::Volume }>) -> Self {
        let reads = |process: &ProcessReference| {
            let (_, versions) = state.versions(&process.app);
            let mut declared = [versions.candidate, versions.stable].into_iter().flatten().filter_map(|release| release.contents.app.process(&process.process));
            declared.any(|declared| declared.mounts.values().any(|mounted| mounted == volume))
        };
        let containers = state.records.iter().filter(|(_, record)| {
            let container = record.current.as_ref().and_then(|request| Container::work(&request.work));
            container.is_some_and(|container| container.mounts.values().any(|mounted| mounted == volume))
        });
        Self {
            processes: state.replicas.keys().filter_map(|process| ProcessReference::try_from(process).ok()).filter(reads).collect(),
            containers: containers.map(|(address, _)| address.clone()).collect(),
        }
    }
}

// --- [VOLUMES]

struct Dataset<'run> {
    operator: &'run Operator<'run>,
    state: &'run Snapshot,
    id: &'run Id<{ Kind::Volume }>,
    filesystem: &'run Id<{ Kind::SharedFilesystem }>,
    directory: Uuid,
    published: Option<Published>,
}

impl<'run> Dataset<'run> {
    fn read(operator: &'run Operator<'run>, state: &'run Snapshot, id: &'run Id<{ Kind::Volume }>) -> Result<Self, DeploymentError> {
        let recorded = state.volumes.named.get(id).ok_or_else(|| refused(&id.into(), "is not applied yet. `zirbana apply` creates it, and its programs wait for the first version"))?;
        match &recorded.storage {
            NamedStorage::Shared { filesystem, directory, mounts: Mounts::Versions { published, .. } } => Ok(Self { operator, state, id, filesystem, directory: *directory, published: *published }),
            NamedStorage::Cluster { cluster, .. } => Err(refused(&id.into(), format!("is in {cluster}, where `volume publish` does not reach it yet. State a shared filesystem as its `storage`"))),
            NamedStorage::Machine { .. } | NamedStorage::Disk { .. } | NamedStorage::Shared { .. } =>
                Err(refused(&id.into(), "has no versions. State a shared filesystem as `storage`, and `access: { versions: { keep: '30d' } }`")),
        }
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.id.into(), reason) }

    async fn opened<T>(&self, work: impl AsyncFnOnce(&Machine, &Mount, &Versions) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let opening = async |machine: &Machine, mount: &Mount| match opened(machine, mount, (&self.id.into(), self.directory)).await? {
            Volume::Versions(versions) => work(machine, mount, &versions).await,
            Volume::Data(_) => Err(self.refuse("holds one set of files that its programs write, and no versions")),
        };
        filesystems::mounts::with_mount(self.operator, self.state, self.filesystem, opening).await
    }

    async fn returned(&self, run: &Run, archived: &ArchivedVersion<'_>) -> Result<Published, DeploymentError> {
        let (file, version) = (archived.download(run).await?, archived.summary.id);
        let unpacking = async |_: &Machine, _: &Mount, versions: &Versions| {
            let restoration = versions.restoration(Uuid::now_v7());
            let staged = restoration.stage(File::from_std(file.reopen()?)).await?;
            if staged == version {
                restoration.install(Timestamp::now()).await?;
            }
            restoration.discard().await?;
            (staged == version).ok_or_else(|| self.refuse(format!("got version {staged} out of an archive of {version}")))?;
            Ok::<_, DeploymentError>(Published { version, folder: versions.folder(version).await? })
        };
        run.bounded(async || self.opened(unpacking).await).await
    }

    fn mounted(&self) -> impl Iterator<Item = (&Address, &str)> {
        let members = self.state.replicas.iter().flat_map(|(process, replicas)| replicas.members.values().map(move |member| (process, member)));
        members.filter_map(move |(process, member)| Some((process, member.volumes.get(self.id)?.subpath.as_deref()?)))
    }

    async fn retain(&self) -> Result<BTreeSet<VersionId>, DeploymentError> {
        let declared = self.operator.environment.and_then(|named| named.volumes.iter().find(|volume| volume.id == *self.id));
        let Some(Access::Versions(policy)) = declared.map(|volume| volume.access) else { return Ok(BTreeSet::new()) };
        let retaining = async |_: &Machine, _: &Mount, versions: &Versions| {
            let mounted = self.mounted().map(|(_, folder)| folder).collect::<BTreeSet<_>>();
            let is_read = |folder: Uuid| subpath(folder).to_str().is_some_and(|folder| mounted.contains(folder));
            let is_selected = |id: VersionId| self.published.is_some_and(|published| published.version == id);
            let stored = versions.list().await?;
            let (now, keep) = (Timestamp::now(), *policy.keep.as_ref());
            let needed = stored.iter().filter(|(id, stored)| is_selected(**id) || is_read(stored.folder)).map(|(id, _)| *id).collect::<BTreeSet<_>>();
            let is_settled = stored.iter().all(|(id, stored)| stored.retain(needed.contains(id), keep, now).as_ref() == Some(stored));
            Ok::<_, DeploymentError>(if is_settled { BTreeSet::new() } else { versions.retain(&needed, keep, now).await?.expired })
        };
        self.opened(retaining).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DIRECTORIES]

pub(crate) async fn opened(machine: &Machine, mount: &Mount, (owner, directory): (&Address, Uuid)) -> Result<Volume, DeploymentError> {
    let volumes = mount.volumes::<Value>(machine).await?;
    let name = volumes.get(&directory).map(|volume| volume.name.clone());
    let name = name.ok_or_else(|| refused(owner, format!("has lost its directory `{}`", mount.directory(directory).display())))?;
    Ok(mount.catalog(machine, async |catalog: Catalog<Value>| Ok::<_, VolumeError>(catalog.entry(name).await?.owned()?.volume())).await?)
}

// --- [ORIGINS]

async fn held(operator: &Operator<'_>, state: &Snapshot, volume: &Id<{ Kind::Volume }>, path: &Path) -> Result<Tree, DeploymentError> {
    let address = Address::from(volume);
    path.components().all(|part| matches!(part, Component::Normal(_))).ok_or_else(|| refused(&address, format!("holds no folder `{}`", path.display())))?;
    let recorded = state.volumes.named.get(volume).ok_or_else(|| refused(&address, "is not applied yet, so there are no files to publish"))?;
    let within = |mount: &Mount, directory: Uuid, folder: Uuid| mount.directory(directory).join(subpath(folder)).join(path);
    let named = operator.environment.ok_or_else(|| refused(&address, "belongs to no named environment"))?;
    let client = async |on: &Name| {
        let declared = named.machines.iter().find(|machine| machine.id.name() == on).ok_or_else(|| refused(&address, format!("stands on {on}, which is not declared")))?;
        Ok::<_, DeploymentError>(Machine::from(operator.connections(named).client(declared, state).await?))
    };
    match &recorded.storage {
        NamedStorage::Disk { disk, directory, folder, machine } => {
            let (_, mount) = crate::machines::storage::filesystems::mounted(state, &disk.into(), machine.name())?;
            Ok(Tree::new(client(machine.name()).await?.root(), within(&mount, *directory, *folder)))
        }
        NamedStorage::Shared { filesystem, directory, mounts } => {
            let folder = match mounts {
                Mounts::Single { folder, .. } | Mounts::Several { folder, .. } => Some(*folder),
                Mounts::Versions { published, .. } => published.map(|published| published.folder),
            };
            let folder = folder.ok_or_else(|| refused(&address, "has no version yet"))?;
            let locating = async |machine: &Machine, mount: &Mount| Ok::<_, DeploymentError>(Tree::new(machine.root(), within(mount, *directory, folder)));
            filesystems::mounts::with_mount(operator, state, filesystem, locating).await
        }
        NamedStorage::Machine { machine: Some(machine), .. } => {
            let docker = operator.docker(Some(machine.name()), state).await?;
            let held = docker.volume(&recorded.volume).await?.ok_or_else(|| refused(&address, "has lost its Docker volume"))?;
            Ok(Tree::new(client(machine.name()).await?.root(), PathBuf::from(held.mountpoint).join(path)))
        }
        NamedStorage::Machine { machine: None, .. } | NamedStorage::Cluster { .. } => Err(refused(&address, "is on no machine, so state a folder on this computer")),
    }
}

// --- [PUBLICATION]

pub async fn publish(run: &Run, document: &Document, (environment, volume): (&Name, &Id<{ Kind::Volume }>), host: &Host, origin: &Origin, is_applied: bool) -> Result<Publication, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let state = run.bounded(async || operator.state().await).await?;
    require_settled(&state, volume)?;
    let dataset = Dataset::read(&operator, &state, volume)?;
    let source = match origin {
        Origin::Folder(path) => Tree::new(Machine::LOCAL, fs_err::tokio::canonicalize(host.root.join(path)).await?),
        Origin::Volume { volume, path } => run.bounded(async || held(&operator, &state, volume, path).await).await?,
        Origin::Archive(selection) => {
            let data = Data::Volume(volume.into());
            let archived = ArchivedVersion::find(run, document, (environment, host), (data, &state), selection).await?;
            let selected = if is_applied { Some(dataset.returned(run, &archived).await?) } else { None };
            return Box::pin(chosen(run, &dataset, archived.summary.id, selected)).await;
        }
    };
    let uploading = async || {
        let receiving = async |machine: &Machine, mount: &Mount, versions: &Versions| {
            let publication = versions.review(&source).await?;
            let (summary, missing_bytes) = (publication.summary, publication.missing_bytes);
            let available_bytes = storage::Filesystem::observe(&machine.root(), &mount.path).await?.writable_bytes();
            let too_large = || dataset.refuse(format!("needs {} for this version, and `{}` has {} free", ByteSize(missing_bytes), mount.path.display(), ByteSize(available_bytes)));
            (missing_bytes <= available_bytes).ok_or_else(too_large)?;
            if is_applied {
                publication.publish(Timestamp::now()).await?;
            }
            let folder = if is_applied { Some(versions.folder(summary.id).await?) } else { None };
            Ok::<_, DeploymentError>((summary.id, folder, Upload { files: summary.files, bytes: summary.bytes, missing_bytes, available_bytes }))
        };
        dataset.opened(receiving).await
    };
    let (version, folder, upload) = run.bounded(uploading).await?;
    let selected = folder.map(|folder| Published { version, folder });
    let publication = Box::pin(chosen(run, &dataset, version, selected)).await?;
    Ok(Publication { upload: Some(upload), ..publication })
}

pub async fn select(run: &Run, document: &Document, (environment, volume): (&Name, &Id<{ Kind::Volume }>), host: &Host, digits: &str, is_applied: bool) -> Result<Publication, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let state = run.bounded(async || operator.state().await).await?;
    require_settled(&state, volume)?;
    let dataset = Dataset::read(&operator, &state, volume)?;
    let stored = run.bounded(async || dataset.opened(async |_, _, versions| Ok(versions.list().await?)).await).await?;
    let fitting = stored.iter().filter(|(id, _)| id.to_string().starts_with(digits)).map(|(id, stored)| Published { version: *id, folder: stored.folder });
    let selected = fitting.exactly_one().map_err(|fitting| {
        let fitting = fitting.map(|published| published.version).collect::<Vec<_>>();
        dataset.refuse(match fitting.as_slice() {
            [] => format!("has no version `{digits}`. `zirbana volume versions` lists those it keeps"),
            several => format!("has {} for `{digits}`. State more digits", several.iter().format(" and ")),
        })
    })?;
    Box::pin(chosen(run, &dataset, selected.version, is_applied.then_some(selected))).await
}

async fn chosen(run: &Run, dataset: &Dataset<'_>, version: VersionId, selected: Option<Published>) -> Result<Publication, DeploymentError> {
    let Dataset { operator, state, id: volume, published, .. } = *dataset;
    let Readers { processes, containers } = Readers::of(state, volume);
    let report = |deleted: BTreeSet<VersionId>| Publication {
        volume: volume.clone(),
        version,
        former: published.map(|published| published.version),
        upload: None,
        readers: processes.iter().map(Address::from).collect(),
        interrupted: processes.iter().filter(|process| copies::has_to_stop(state, process)).map(Address::from).collect(),
        next_apply: containers.clone(),
        deleted,
        applied: selected.is_some(),
    };
    let Some(selected) = selected else { return Ok(report(BTreeSet::new())) };
    let selecting = async |claim: &Claim| {
        require_settled(&claim.state(), volume)?;
        Dataset::read(operator, &claim.state(), volume)?;
        let publishing = claim.update(|next| {
            next.volumes.publish(volume, selected);
            Ok::<_, DeploymentError>(())
        });
        publishing.await
    };
    operator.claimed(run, Scope::write([Address::from(volume)]), format_args!("select a version of {volume}"), selecting).await?;
    let followed = follow(run, operator, &processes).await;
    followed.map_err(|error| error.during(format!("move the programs of {volume} to its selected version. `zirbana volume select` returns to the former one")))?;
    let state = run.bounded(async || operator.state().await).await?;
    let deleting = containers.is_empty().then(async || Dataset::read(operator, &state, volume)?.retain().await);
    let deleted = run.bounded(async || OptionFuture::from(deleting).await.transpose()).await?;
    Ok(report(deleted.unwrap_or_default()))
}

pub(super) async fn follow(run: &Run, operator: &Operator<'_>, readers: &BTreeSet<ProcessReference>) -> Result<(), DeploymentError> {
    loop {
        let state = run.bounded(async || operator.state().await).await?;
        let is_reached = |on: &ComputeTarget| on.try_as_machine_ref().is_none_or(|machine| !state.is_down(machine.name()));
        let changes = |member: &Member| match member.service {
            Service::Starting { .. } | Service::Leaving { .. } => true,
            Service::Serving => member.is_outdated(&state),
            Service::Stopped => false,
        };
        let is_changing = |process: &ProcessReference| {
            let mut members = state.replicas.get(&Address::from(process)).into_iter().flat_map(|replicas| replicas.members.values());
            members.any(|member| is_reached(&member.on) && changes(member)) || copies::is_starting(&state, process)
        };
        let changing = readers.iter().filter(|process| is_changing(process)).cloned().collect::<BTreeSet<_>>();
        if changing.is_empty() {
            return Ok(());
        }
        let apps = changing.iter().map(|process| Address::from(&process.app)).collect();
        let moving = async |operator: &Operator<'_>, standing: &Standing<'_>| {
            let Converged { waiting, failed, .. } = copies::replace(run, operator, standing, &changing, &changing).await?;
            failures(failed)?;
            let is_stuck = |waiting: &Waiting| matches!(waiting, Waiting::Unprepared { .. } | Waiting::Outdated { renewal: Renewal::Failed(_) | Renewal::Postponed(_), .. });
            let stuck = waiting.iter().filter(|(_, waiting)| is_stuck(waiting)).collect::<BTreeMap<_, _>>();
            let is_over = changing.iter().all(|process| stuck.contains_key(process));
            DeploymentError::all(stuck.into_iter().filter(|_| is_over).map(|(process, waiting)| refused(&process.into(), waiting.to_string())))?;
            failures(copies::reap(run, operator, standing, &changing).await?.failed)
        };
        Box::pin(Standing::during(run, operator, &state, standing::Selection::Apps(&apps), moving)).await?;
        let pausing = run.bounded(async || {
            sleep(LOOK).await;
            Ok::<_, DeploymentError>(())
        });
        pausing.await?;
    }
}

// --- [FIRST_VERSION]

pub(crate) fn awaited<'mounts, M>(
    declared: &[zirbana::volume::Volume<M>],
    state: Option<&Snapshot>,
    mounts: impl IntoIterator<Item = &'mounts Id<{ Kind::Volume }>>,
) -> Option<&'mounts Id<{ Kind::Volume }>> {
    let has_versions = |mounted: &Id<{ Kind::Volume }>| declared.iter().any(|volume| volume.id == *mounted && volume.shared_filesystem().is_some() && matches!(volume.access, Access::Versions(_)));
    let recorded = |mounted: &Id<{ Kind::Volume }>| state.and_then(|state| state.volumes.named.get(mounted));
    mounts.into_iter().find(|mounted| has_versions(mounted) && recorded(mounted).is_none_or(NamedVolume::awaits_version))
}

pub(crate) fn waiting(document: &Document, placement: &Placement, state: Option<&Snapshot>) -> BTreeMap<Address, BTreeSet<Address>> {
    let processes = placement.processes.iter().filter_map(|run| Some((Address::from(&run.process), &document.app(run.process.app.name())?.process(&run.process.process)?.mounts)));
    let containers = placement.resources.containers.iter().map(|container| (Address::from(&container.id), &container.mounts));
    let waiting = processes.chain(containers).filter_map(|(program, mounts)| Some((awaited(&placement.resources.volumes, state, mounts.values())?.into(), program)));
    waiting.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect()
}

// --- [RETENTION]

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let state = run.bounded(async || operator.state().await).await?;
    let is_current = |volume: &Id<{ Kind::Volume }>| Readers::of(&state, volume).containers.is_empty();
    let discarding = run.bounded(async || {
        discard_unused(&operator, &state, is_current).await;
        Ok::<_, DeploymentError>(())
    });
    discarding.await
}

pub(crate) async fn sweep(operator: &Operator<'_>, state: &Snapshot) { discard_unused(operator, state, |_| true).await; }

async fn discard_unused(operator: &Operator<'_>, state: &Snapshot, is_current: impl Fn(&Id<{ Kind::Volume }>) -> bool) {
    let volumes = operator.environment.into_iter().flat_map(|named| &named.volumes);
    let volumes =
        volumes.filter(|volume| matches!(volume.access, Access::Versions(_)) && state.volumes.named.contains_key(&volume.id) && require_settled(state, &volume.id).is_ok() && is_current(&volume.id));
    let sweeping = volumes.map(async |volume| {
        let swept = async { Dataset::read(operator, state, &volume.id)?.retain().await };
        match swept.await {
            Ok(deleted) => deleted.iter().for_each(|version| tracing::info!(volume = %volume.id, %version, "deleted a version that nothing read for the time in `keep`")),
            Err(error) => tracing::warn!(volume = %volume.id, error = %Report::new(error), "versions that nothing reads stay until the next run"),
        }
    });
    join_all(sweeping).await;
}

// --- [LISTING]

pub async fn list(run: &Run, document: &Document, (environment, volume): (&Name, &Id<{ Kind::Volume }>), host: &Host) -> Result<Listing, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let reading = async || {
        let state = operator.state().await?;
        let dataset = Dataset::read(&operator, &state, volume)?;
        let declared = operator.environment.and_then(|named| named.volumes.iter().find(|declared| declared.id == *volume)).map(|declared| declared.access);
        let stored = dataset.opened(async |_, _, versions| Ok(versions.list().await?)).await?;
        let versions = stored.into_iter().map(|(id, stored)| {
            let folder = subpath(stored.folder);
            let readers = dataset.mounted().filter(|(_, mounted)| folder.to_str() == Some(*mounted)).map(|(process, _)| process.clone()).collect();
            let keep = if let Some(Access::Versions(policy)) = declared { Some(Duration::from(policy.keep)) } else { None };
            let kept_until = stored.unused_since.zip(keep).and_then(|(since, keep)| since.checked_add(keep).ok());
            let selected = dataset.published.is_some_and(|published| published.version == id);
            (id, Version { files: stored.files, bytes: stored.bytes, published: stored.published, selected, readers, kept_until })
        });
        Ok::<_, DeploymentError>(Listing { volume: volume.clone(), versions: versions.collect() })
    };
    run.bounded(reading).await
}
