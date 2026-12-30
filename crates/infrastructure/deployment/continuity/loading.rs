use core::fmt;
use std::error::Report;
use std::path::Path;

use bollard::models::Volume;
use bytesize::ByteSize;
use futures::future::OptionFuture;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::fs::File;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_kubernetes::files::Folder;
use zirbana_machine::facts::storage::Filesystem;
use zirbana_object_storage::{BucketArchive, BucketRestore};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::docker::{Admission, ArchivedDatabase, Installed, Restoration};
use zirbana_valkey::{Engine, ValkeyError, container};
use zirbana_volumes::Summary;

use super::data::{Contents, Opened, VolumeOnDisk, bucket_error};
use super::refused;
use crate::DeploymentError;
use crate::containers::volumes::{self, claims::ClaimedVolume, records::RecordedVolume};
use crate::errors::both;
use crate::host::ownership::service_engine;
use crate::host::paths::EngineHome;
use crate::services::postgres::queues::session;
use crate::services::{ServiceTarget, object_storage, valkey};
use crate::state::volumes::created;
use crate::state::work::continuity::{DataChange, ObjectDifference, RequiredSpace, RestoreOutcome};
use crate::state::{Snapshot, record};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEW]

impl DataChange {
    pub(super) const fn is_staged(&self) -> bool {
        match self {
            Self::Postgres { .. } | Self::Recovery { .. } | Self::KeyValue { .. } | Self::Claim { .. } => true,
            Self::Bucket { .. } | Self::Volume { .. } => false,
        }
    }

    pub(super) fn former_location(&self, restore: Uuid) -> Option<String> {
        match self {
            Self::Postgres { restoration, .. } | Self::Recovery { restoration } => Some(restoration.former_name()),
            Self::KeyValue { .. } => Some(container::Restoration { id: restore }.former()),
            Self::Bucket { .. } | Self::Volume { .. } | Self::Claim { .. } => None,
        }
    }
}

// --- [DESTINATIONS]

pub(super) enum Destination<'opened> {
    Postgres { target: ServiceTarget<'opened>, name: &'opened str, restoration: &'opened Restoration },
    KeyValue { target: ServiceTarget<'opened>, state: &'opened Snapshot, restoration: container::Restoration, engine: Engine, volume: PlannedVolume<'opened> },
    Bucket { target: ServiceTarget<'opened>, restore: &'opened BucketRestore },
    Volume { docker: &'opened Docker, project: &'opened Project, observed: Box<Volume>, subpath: Option<String>, disk: Option<Box<VolumeOnDisk>>, restore: Uuid, volume: PlannedVolume<'opened> },
    Claim { volume: Box<ClaimedVolume>, uid: &'opened str, copy: Folder },
}

#[derive(Clone, Copy)]
pub(super) struct PlannedVolume<'opened> {
    name: &'opened str,
    created: Option<Timestamp>,
}

impl PlannedVolume<'_> {
    fn require(self, current: &Volume) -> Result<(), DeploymentError> {
        let Self { name, created: made } = self;
        (name == current.name).ok_or_else(|| refused(name, format_args!("held the data in the plan, and {} holds it now", current.name)))?;
        (made == created(current)).ok_or_else(|| refused(name, "was made again after the plan"))
    }
}

#[derive(Debug)]
pub(super) struct Room {
    needed: u64,
    replaced: Option<u64>,
    filesystem: Filesystem,
}

impl Room {
    pub(super) const fn free(&self) -> u64 { self.filesystem.writable_bytes() }

    pub(super) fn mount(&self) -> &Path { &self.filesystem.mount }

    pub(super) fn left(&self, data: impl fmt::Display, free: u64) -> Result<u64, DeploymentError> {
        let room = free.saturating_add(self.replaced.unwrap_or_default());
        let when = if self.replaced.is_some() { "once the present ones are gone" } else { "beside the present ones, which stay until then" };
        let reason = || format!("needs {} for the files of its archive, and has {} {when}. Make room there or grow its disk", ByteSize(self.needed), ByteSize(room));
        room.checked_sub(self.needed).ok_or_else(|| refused(data, reason()))
    }
}

pub(super) struct Relays {
    pub(super) former: Option<RelayProgress>,
    pub(super) copy: Option<RelayProgress>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl<'opened> Opened<'opened> {
    pub(super) async fn compare(&self, contents: &Contents, file: &NamedTempFile) -> Result<DataChange, DeploymentError> {
        match (self, contents) {
            (Self::Postgres { target, name }, Contents::Postgres(_)) => {
                let (server, dump) = (target.postgres()?, ArchivedDatabase::read(&mut File::from_std(file.reopen()?)).await?);
                let (admission, restoration) = tokio::join!(dump.admission(&server, name), Restoration::of(&server, name));
                let (Admission { required_bytes, excluded, inventory, .. }, restoration) = both(admission.map_err(DeploymentError::from), restoration.map_err(DeploymentError::from))?;
                let live = Box::pin(server.inventory(name)).await?;
                let objects = inventory.changes(&live).map(|changed| ObjectDifference { object: changed.object.to_string(), archive: changed.expected, current: changed.actual }).collect();
                Ok(DataChange::Postgres { restoration, source_system: dump.snapshot.system, reader: dump.reader, bytes: dump.bytes, required_bytes, excluded, objects })
            }
            (Self::KeyValue { target, state }, Contents::KeyValue(dataset)) => {
                let (container, volume) = (target.container(), key_value_volume(*target, state).await?);
                let server = valkey::server(*target, &container)?;
                (server.engine == dataset.engine).ok_or_else(|| refused(self, format_args!("the archive was made by {}", dataset.engine)))?;
                let (current, archived) = tokio::join!(server.statistics(), server.rehearse(dataset, File::from_std(file.reopen()?)));
                let (current, archived) = both(current.map_err(DeploymentError::from), archived.map_err(DeploymentError::from))?;
                Ok(DataChange::KeyValue {
                    engine: dataset.engine,
                    created: created(&volume),
                    volume: volume.name,
                    current_keys: current.keys(),
                    archived_keys: archived.keys,
                    capacity: archived.capacity,
                })
            }
            (Self::Bucket { target, name }, Contents::Bucket(_)) => {
                let planning = object_storage::connected(*target, async |server| server.storage().stage_bucket(name, file.path(), target.bound).await.map_err(bucket_error));
                Ok(DataChange::Bucket { restore: planning.await? })
            }
            (Self::Volume { observed, .. }, Contents::Volume(_)) => Ok(DataChange::Volume { volume: observed.name.clone(), created: created(observed) }),
            (Self::Claim(volume), Contents::Volume(_)) => Ok(DataChange::Claim { cluster: volume.cluster.clone(), claim: volume.claim.name.clone(), uid: volume.uid.clone() }),
            (_, Contents::Postgres(_) | Contents::KeyValue(_) | Contents::Keys | Contents::Bucket(_) | Contents::Volume(_)) => Err(refused(self, "the archive holds another kind of data")),
        }
    }

    pub(super) async fn space(&self, contents: &Contents) -> Result<Option<RequiredSpace>, DeploymentError> {
        let (docker, volume, bytes) = match (self, contents) {
            (Self::Volume { docker, observed, .. }, Contents::Volume(Summary { bytes, .. })) => (*docker, Some(Volume::clone(observed)), *bytes),
            (Self::Bucket { target, .. }, Contents::Bucket(BucketArchive { bytes, .. })) => (target.docker, target.docker.volume(&target.volume()).await?, *bytes),
            (Self::Claim(volume), Contents::Volume(summary)) => {
                let (bytes, available) = (needed(summary), volume.room().await?.free);
                let reason = || format!("needs {} beside its present files until these are replaced, and has {} free. Raise its `size`", ByteSize(bytes), ByteSize(available));
                (bytes <= available).ok_or_else(|| refused(self, reason()))?;
                return Ok(Some(RequiredSpace { bytes, available: Some(available) }));
            }
            (Self::Postgres { .. } | Self::KeyValue { .. } | Self::Keys { .. } | Self::Bucket { .. } | Self::Volume { .. } | Self::Claim(_), _) => return Ok(None),
        };
        let space = self.room(docker, volume.as_ref(), bytes).await?;
        if let Some(room) = self.replacing(contents).await? {
            room.left(self, room.free())?;
        }
        Ok(Some(space))
    }

    pub(super) async fn replacing(&self, contents: &Contents) -> Result<Option<Room>, DeploymentError> {
        let (Self::Volume { docker, project, observed, subpath, disk }, Contents::Volume(summary)) = (self, contents) else { return Ok(None) };
        let cleared = OptionFuture::from(disk.is_none().then(|| docker.volume_bytes(project, observed, subpath.as_deref())));
        let (filesystem, replaced) = tokio::join!(volumes::filesystem(docker, observed), cleared);
        let (filesystem, replaced) = both(filesystem, replaced.transpose().map_err(DeploymentError::from))?;
        Ok(Some(Room { needed: needed(summary), replaced, filesystem }))
    }

    pub(super) async fn room(&self, docker: &Docker, volume: Option<&Volume>, bytes: u64) -> Result<RequiredSpace, DeploymentError> {
        let filesystem = OptionFuture::from(volume.map(async |volume| volumes::filesystem(docker, volume).await)).await;
        let filesystem = filesystem.and_then(|read| read.inspect_err(|error| tracing::warn!(data = %self, error = %Report::new(error), "could not read how much room a restore has")).ok());
        let whole = filesystem.as_ref().map(|filesystem| filesystem.capacity_bytes).filter(|whole| bytes > *whole);
        whole.map_or(Ok(()), |whole| Err(refused(self, format_args!("gets {} from its archive, and all of its filesystem holds {}", ByteSize(bytes), ByteSize(whole)))))?;
        Ok(RequiredSpace { bytes, available: filesystem.map(|filesystem| filesystem.writable_bytes()) })
    }

    pub(super) fn destination(self, restore: Uuid, change: &'opened DataChange) -> Result<Destination<'opened>, DeploymentError> {
        match (self, change) {
            (Self::Postgres { target, name }, DataChange::Postgres { restoration, .. } | DataChange::Recovery { restoration }) => Ok(Destination::Postgres { target, name, restoration }),
            (Self::KeyValue { target, state }, DataChange::KeyValue { engine, volume, created, .. }) => {
                let volume = PlannedVolume { name: volume, created: *created };
                Ok(Destination::KeyValue { target, state, restoration: container::Restoration { id: restore }, engine: *engine, volume })
            }
            (Self::Bucket { target, .. }, DataChange::Bucket { restore }) => Ok(Destination::Bucket { target, restore }),
            (Self::Volume { docker, project, observed, subpath, disk }, DataChange::Volume { volume, created }) =>
                Ok(Destination::Volume { docker, project, observed, subpath, disk, restore, volume: PlannedVolume { name: volume, created: *created } }),
            (Self::Claim(volume), DataChange::Claim { uid, .. }) => Ok(Destination::Claim { volume, uid, copy: Folder::new(restore.to_string())? }),
            (opened, DataChange::Postgres { .. } | DataChange::Recovery { .. } | DataChange::KeyValue { .. } | DataChange::Bucket { .. } | DataChange::Volume { .. } | DataChange::Claim { .. }) =>
                Err(refused(opened, "the plan restores another kind of data to it")),
        }
    }
}

fn needed(Summary { files, bytes, .. }: &Summary) -> u64 {
    const BLOCK: u64 = 4 << 10;
    let entries = u64::try_from(*files).unwrap_or(u64::MAX).saturating_add(1);
    bytes.saturating_add(entries.saturating_mul(BLOCK))
}

async fn key_value_volume(target: ServiceTarget<'_>, state: &Snapshot) -> Result<Volume, DeploymentError> {
    let instance: &Name = target.stored.name;
    let recorded = RecordedVolume::of(state, state.member_volume(target.stored).ok_or_else(|| refused(instance, "has no recorded data volume"))?)?;
    let volume = recorded.observe(target.project, target.docker, EngineHome::System).await?.ok_or_else(|| refused(instance, "its durable data volume is unavailable"))?;
    let name = target.container();
    let current = target.docker.container(&name).await?.ok_or(DockerError::Missing { subject: name })?;
    let data = current.inspection.mounts.iter().flatten().find(|mount| mount.destination.as_deref() == Some(container::DATA));
    let (labels, engine) = (current.labels(), ServiceEngine::from(&target.stored.ownership()?.engine));
    (target.project.owns(labels) && service_engine(labels) == Some(engine) && data.and_then(|mount| mount.name.as_ref()) == Some(&volume.name))
        .ok_or_else(|| refused(instance, "its container does not mount the recorded data volume"))?;
    Ok(volume)
}

// --- [LOADING]

impl Destination<'_> {
    pub(super) async fn admit(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { target, restoration, .. } => Ok(restoration.admit(&target.postgres()?).await?),
            Self::KeyValue { target, state, engine, volume, .. } => {
                let current = &target.stored.ownership()?.engine;
                (*current == record::Engine::KeyValue(*engine)).ok_or_else(|| refused(target.stored.name, format_args!("ran {engine} in the plan, and runs {current}")))?;
                volume.require(&key_value_volume(*target, state).await?)
            }
            Self::Bucket { .. } => Ok(()),
            Self::Volume { observed, volume, .. } => volume.require(observed),
            Self::Claim { volume, uid, .. } => (volume.uid == *uid).ok_or_else(|| refused(&volume.claim.name, format_args!("was made again in {} after the plan", volume.cluster))),
        }
    }

    pub(super) async fn admit_staged(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { target, restoration, .. } => {
                let server = target.postgres()?;
                Ok(restoration.staged(&server).await?.admit(&server).await?)
            }
            Self::KeyValue { target, restoration, .. } => {
                self.admit().await?;
                let stage = restoration.admit(valkey::server(*target, &target.container())?).await?;
                (stage == container::Stage::Staged).ok_or_else(|| refused(target.stored.name, format_args!("{stage}, and its copy is expected beside it")))
            }
            Self::Bucket { .. } | Self::Volume { .. } | Self::Claim { .. } => self.admit().await,
        }
    }

    pub(super) async fn stage(&self, archive: impl AsyncFnOnce() -> Result<(Contents, NamedTempFile), DeploymentError>) -> Result<(), DeploymentError> {
        self.admit().await?;
        match self {
            Self::Postgres { target, restoration, .. } => {
                let (_, file) = archive().await?;
                Ok(Box::pin(restoration.stage(&target.postgres()?, File::from_std(file.reopen()?), None)).await.map(drop)?)
            }
            Self::KeyValue { target, restoration, .. } => {
                let (_, file) = archive().await?;
                Ok(restoration.stage(valkey::server(*target, &target.container())?, File::from_std(file.reopen()?)).await?)
            }
            Self::Claim { volume, copy, .. } => {
                let (contents, file) = archive().await?;
                let Contents::Volume(summary) = &contents else { return Err(refused(&volume.claim.name, "the archive holds another kind of data")) };
                volume.stage(copy, needed(summary), file.reopen()?).await
            }
            Self::Bucket { .. } | Self::Volume { .. } => Ok(()),
        }
    }

    // --- [EXCHANGE]

    pub(super) async fn close(&self) -> Result<(), DeploymentError> {
        let Self::Postgres { target, restoration, .. } = self else { return Ok(()) };
        let server = target.postgres()?;
        Ok(restoration.staged(&server).await?.close(&server).await?)
    }

    pub(super) async fn install(&self, archive: impl AsyncFnOnce() -> Result<(Contents, NamedTempFile), DeploymentError>) -> Result<Option<Restoration<Installed>>, DeploymentError> {
        match self {
            Self::Postgres { target, restoration, .. } => {
                let server = target.postgres()?;
                Ok(restoration.staged(&server).await?.install(&server).await.map(Some)?)
            }
            Self::KeyValue { target, restoration, .. } => {
                self.admit().await?;
                Ok(restoration.install(valkey::server(*target, &target.container())?).await.map(|()| None)?)
            }
            Self::Bucket { target, restore } => {
                let (_, file) = archive().await?;
                object_storage::connected(*target, async |server| server.storage().install_bucket(file.path(), restore, target.bound).await.map(|_| None).map_err(bucket_error)).await
            }
            Self::Volume { docker, project, observed, subpath, disk, restore, .. } => {
                self.admit().await?;
                let (_, file) = archive().await?;
                match disk {
                    Some(volume) => volume.replace(docker, *restore, File::from_std(file.reopen()?)).await?,
                    None => docker.extract_volume(project, observed, subpath.as_deref(), file.reopen()?).await?,
                }
                Ok(None)
            }
            Self::Claim { volume, copy, .. } => {
                self.admit().await?;
                volume.exchange(copy).await.map(|()| None)
            }
        }
    }

    pub(super) async fn serve(&self, installed: &Restoration<Installed>) -> Result<(), DeploymentError> {
        let Self::Postgres { target, .. } = self else { return Ok(()) };
        Ok(installed.reopen(&target.postgres()?).await?)
    }

    pub(super) async fn relays(&self, is_installed: bool) -> Result<Option<Relays>, DeploymentError> {
        let Self::Postgres { target, name, restoration } = self else { return Ok(None) };
        let (server, schema, name) = (target.postgres()?, Schema::default(), (*name).to_owned());
        let (former, copy) = if is_installed { (restoration.former_name(), name) } else { (name, restoration.copy_name()) };
        let read = async |database: String| session(&server, &database, None, async |connection| schema.relay_progress(connection, None).await).await;
        let (former, copy) = tokio::join!(read(former), read(copy));
        both(former, copy).map(|(former, copy)| Some(Relays { former, copy }))
    }

    // --- [REMOVAL]

    pub(super) async fn return_former(&self) -> Result<(), DeploymentError> {
        let Self::Postgres { target, restoration, .. } = self else { return Ok(()) };
        let server = target.postgres()?;
        Ok(restoration.staged(&server).await?.reopen(&server).await?)
    }

    pub(super) async fn undo(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { target, restoration, .. } => Ok(restoration.undo(&target.postgres()?).await?),
            Self::KeyValue { target, restoration, .. } => Ok(restoration.undo(valkey::server(*target, &target.container())?).await?),
            Self::Claim { volume, copy, .. } => volume.discard(copy).await?.ok_or_else(|| refused(&volume.claim.name, "has the files of the archive already")),
            Self::Bucket { .. } | Self::Volume { .. } => Ok(()),
        }
    }

    pub(super) async fn decide(&self) -> Result<(RestoreOutcome, Option<Restoration<Installed>>), DeploymentError> {
        match self {
            Self::Postgres { target, restoration, .. } => {
                let installed = restoration.settle(&target.postgres()?).await?;
                Ok((if installed.is_some() { RestoreOutcome::Restored } else { RestoreOutcome::Undone }, installed))
            }
            Self::KeyValue { target, restoration, .. } => {
                let container = target.container();
                match restoration.undo(valkey::server(*target, &container)?).await {
                    Err(ValkeyError::Restore { stage: container::Stage::Installed | container::Stage::Gone, .. }) =>
                        Ok(restoration.install(valkey::server(*target, &container)?).await.map(|()| (RestoreOutcome::Restored, None))?),
                    undone => Ok(undone.map(|()| (RestoreOutcome::Undone, None))?),
                }
            }
            Self::Claim { volume, copy, .. } => {
                if volume.discard(copy).await? {
                    return Ok((RestoreOutcome::Undone, None));
                }
                volume.exchange(copy).await.map(|()| (RestoreOutcome::Restored, None))
            }
            Self::Bucket { .. } | Self::Volume { .. } => Ok((RestoreOutcome::Undone, None)),
        }
    }

    pub(super) async fn forget(&self, installed: Option<&Restoration<Installed>>) -> Result<(), DeploymentError> {
        match (self, installed) {
            (Self::Postgres { target, .. }, Some(installed)) => Ok(installed.forget(&target.postgres()?).await?),
            (Self::KeyValue { target, restoration, .. }, _) => Ok(restoration.forget(valkey::server(*target, &target.container())?).await?),
            (Self::Postgres { target, .. }, None) => Err(refused(target.stored.name, "has no record of the database the restore replaced")),
            (Self::Bucket { .. } | Self::Volume { .. } | Self::Claim { .. }, _) => Ok(()),
        }
    }
}
