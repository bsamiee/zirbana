use core::{fmt, iter};
use std::collections::BTreeMap;
use std::path::Path;

use bollard::models::Volume;
use bytesize::ByteSize;
use futures::future::OptionFuture;
use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::fs::File;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_docker::{Docker, DockerError, ProjectClient};
use zirbana_kubernetes::files::Folder;
use zirbana_machine::facts::storage::Filesystem;
use zirbana_object_storage::{BucketArchive, BucketRestore};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::docker::{Admission, ArchivedDatabase, Instance, IsolatedServer, Restoration, Successor, UnarchivedWal};
use zirbana_postgres::pgbackrest::Recovery;
use zirbana_valkey::{Engine, container};
use zirbana_volumes::{Data, Restored, Summary, Use};

use super::archiving::Turn;
use super::data::{Contents, Opened, bucket_error};
use super::recovery::queues::{Relays, relays_in};
use crate::DeploymentError;
use crate::containers::volumes::{
    self,
    claims::ClaimedVolume,
    records::{Directory, RecordedVolume},
};
use crate::errors::both;
use crate::host::ownership::service_engine;
use crate::host::paths::EngineHome;
use crate::operator::Claimed;
use crate::services::postgres::queues::session;
use crate::services::valkey::{self, KeyValueServer};
use crate::services::{ServiceTarget, object_storage};
use crate::state::Snapshot;
use crate::state::volumes::created;
use crate::state::work::continuity::{DataChange, Database, Proof, RequiredSpace, RestoreOutcome, Write};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEW]

impl DataChange {
    pub(super) fn former_location(&self) -> Option<String> {
        match self {
            Self::Postgres { restoration, .. } | Self::Recovery { restoration, .. } => Some(restoration.former_name()),
            Self::Server { successor } => Some(successor.former_directory().to_owned()),
            Self::KeyValue { restoration, .. } => Some(restoration.former_directory()),
            Self::Bucket { .. } | Self::Volume { .. } | Self::Disk { .. } | Self::Claim { .. } => None,
        }
    }
}

// --- [DESTINATIONS]

pub(super) enum Destination<'opened> {
    Postgres { target: ServiceTarget<'opened>, server: Box<Instance<'opened>>, restoration: &'opened Restoration, recovery: Option<&'opened Recovery> },
    Server { target: ServiceTarget<'opened>, server: Box<Instance<'opened>>, successor: &'opened Successor },
    KeyValue { server: KeyValueServer<'opened>, state: &'opened Snapshot, restoration: &'opened container::Restoration, engine: Engine, planned: (&'opened str, Option<Timestamp>) },
    Bucket { target: ServiceTarget<'opened>, restore: &'opened BucketRestore },
    Volume { docker: &'opened ProjectClient, observed: Box<Volume>, subpath: Option<String>, planned: (&'opened str, Option<Timestamp>) },
    Disk { docker: &'opened ProjectClient, observed: Box<Volume>, volume: Box<Directory>, restore: Uuid, directory: Uuid },
    Claim { volume: Box<ClaimedVolume>, uid: &'opened str, copy: Folder },
}

#[derive(Debug)]
pub(super) struct Room {
    pub(super) filesystem: Filesystem,
    bytes: u64,
    needed: u64,
    replaced: Option<u64>,
}

impl Room {
    pub(super) fn left(&self, data: impl fmt::Display, free: u64) -> Result<u64, DeploymentError> {
        let room = free.saturating_add(self.replaced.unwrap_or_default());
        let when = if self.replaced.is_some() { "once the present ones are gone" } else { "beside the present ones, which stay until then" };
        let reason = || format!("needs {} for the files of its archive, and has {} {when}. Make room there or grow its disk", ByteSize(self.needed), ByteSize(room));
        room.checked_sub(self.needed).ok_or_else(|| DeploymentError::refused(data, reason()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl<'opened> Opened<'opened> {
    pub(super) async fn compare(&self, contents: &Contents, file: &NamedTempFile) -> Result<DataChange, DeploymentError> {
        match (self, contents) {
            (Self::Postgres { target, name }, Contents::Postgres(_)) => {
                let (server, dump) = (target.postgres()?, ArchivedDatabase::read(&mut File::from_std(file.reopen()?)).await?);
                let (admission, restoration) = tokio::join!(dump.admission(&server, name), Restoration::of(&server, name));
                let (Admission { required_bytes, archive: ArchivedDatabase { snapshot, major, bytes, inventory, .. }, .. }, restoration) =
                    both(admission.map_err(DeploymentError::from), restoration.map_err(DeploymentError::from))?;
                let live = Box::pin(server.inventory(name)).await?;
                let objects = inventory.changes(&live).collect();
                Ok(DataChange::Postgres { restoration, source_system: snapshot.system, major, bytes, required_bytes, excluded: snapshot.excluded, objects })
            }
            (Self::KeyValue { target, state }, Contents::KeyValue(dataset)) => {
                let (serving, volume) = (valkey::server(*target)?, key_value_volume(*target, state).await?);
                let server = serving.container();
                (server.engine == dataset.engine).ok_or_else(|| DeploymentError::refused(self, format_args!("the archive was made by {}", dataset.engine)))?;
                let (current, archived) = tokio::join!(server.statistics(), server.rehearse(dataset, File::from_std(file.reopen()?)));
                let (current, archived) = both(current.map_err(DeploymentError::from), archived.map_err(DeploymentError::from))?;
                Ok(DataChange::KeyValue {
                    restoration: container::Restoration::of(server).await?,
                    engine: dataset.engine,
                    created: created(&volume),
                    volume: volume.name,
                    current_keys: current.keys(),
                    archived_keys: archived.keys,
                    capacity: archived.capacity,
                })
            }
            (Self::Bucket { target, name }, Contents::Bucket(_)) => {
                let planning = object_storage::connected(*target, async |server| server.storage().stage_bucket(name, file.path()).await.map_err(bucket_error));
                Ok(DataChange::Bucket { restore: planning.await? })
            }
            (Self::Volume { observed, disk: None, .. }, Contents::Volume(_)) => Ok(DataChange::Volume { volume: observed.name.clone(), created: created(observed) }),
            (Self::Volume { observed, disk: Some(disk), .. }, Contents::Volume(_)) => Ok(DataChange::Disk { volume: observed.name.clone(), directory: disk.id }),
            (Self::Claim(volume), Contents::Volume(_)) => Ok(DataChange::Claim { cluster: volume.cluster.clone(), claim: volume.claim.clone(), uid: volume.uid.clone() }),
            (_, Contents::Postgres(_) | Contents::KeyValue(_) | Contents::Keys | Contents::Bucket(_) | Contents::Volume(_)) =>
                Err(DeploymentError::refused(self, "the archive holds another kind of data")),
        }
    }

    pub(super) async fn recovered(&self, recovery: Recovery) -> Result<(DataChange, RequiredSpace), DeploymentError> {
        const SIZE: &str = "SELECT pg_database_size(current_database())";
        let (Self::Postgres { target, .. } | Self::Server(target)) = self else { return Err(DeploymentError::refused(self, "has no continuous archive")) };
        let (server, base) = (target.postgres()?, recovery.backup().bytes);
        let (change, bytes) = if let Self::Postgres { name, .. } = self {
            let restoration = Restoration::of(&server, name).await?;
            let size = server.with_cluster(name, async |connection| Ok(sqlx::query_scalar::<_, i64>(SIZE).fetch_one(connection).await?)).await?;
            (DataChange::Recovery { restoration, recovery }, base.saturating_add(u64::try_from(size).unwrap_or_default()))
        } else {
            (DataChange::Server { successor: Successor::of(&server, recovery).await? }, base)
        };
        let volume = target.docker.volume(&target.volume()).await?;
        Ok((change, self.room(target.docker, volume.as_ref(), bytes).await?))
    }

    pub(super) async fn space(&self, contents: &Contents) -> Result<Option<RequiredSpace>, DeploymentError> {
        if let Some(room) = self.replacing(contents).await? {
            let available = room.filesystem.writable_bytes();
            return room.left(self, available).map(|_| Some(RequiredSpace { bytes: room.bytes, available: Some(available) }));
        }
        match (self, contents) {
            (Self::Bucket { target, .. }, Contents::Bucket(BucketArchive { bytes, .. })) => {
                let volume = target.docker.volume(&target.volume()).await?;
                self.room(target.docker, volume.as_ref(), *bytes).await.map(Some)
            }
            (Self::Claim(volume), Contents::Volume(summary)) => {
                let (bytes, available) = (needed(summary), volume.opened(async |files| Ok(files.room().await?)).await?.free);
                let reason = || format!("needs {} beside its present files until these are replaced, and has {} free. Raise its `size`", ByteSize(bytes), ByteSize(available));
                (bytes <= available).ok_or_else(|| DeploymentError::refused(self, reason()))?;
                Ok(Some(RequiredSpace { bytes, available: Some(available) }))
            }
            (Self::Postgres { .. } | Self::Server(_) | Self::KeyValue { .. } | Self::Keys { .. } | Self::Bucket { .. } | Self::Volume { .. } | Self::Claim(_), _) => Ok(None),
        }
    }

    pub(super) async fn replacing(&self, contents: &Contents) -> Result<Option<Room>, DeploymentError> {
        let (Self::Volume { docker, observed, subpath, disk }, Contents::Volume(summary)) = (self, contents) else { return Ok(None) };
        let cleared = OptionFuture::from(disk.is_none().then(|| docker.volume_bytes(observed, subpath.as_deref())));
        let (filesystem, replaced) = tokio::join!(volumes::filesystem(docker, observed), cleared);
        let (filesystem, replaced) = both(filesystem, replaced.transpose().map_err(DeploymentError::from))?;
        Ok(Some(Room { filesystem, bytes: summary.bytes, needed: needed(summary), replaced }))
    }

    pub(super) async fn room(&self, docker: &Docker, volume: Option<&Volume>, bytes: u64) -> Result<RequiredSpace, DeploymentError> {
        let filesystem = OptionFuture::from(volume.map(async |volume| volumes::filesystem(docker, volume).await)).await;
        let filesystem = filesystem.and_then(|read| read.inspect_err(|error| tracing::warn!(data = %self, %error, "could not read how much room a restore has")).ok());
        let whole = filesystem.as_ref().map(|filesystem| filesystem.capacity_bytes).filter(|whole| bytes > *whole);
        whole.map_or(Ok(()), |whole| Err(DeploymentError::refused(self, format_args!("gets {} from its archive, and all of its filesystem holds {}", ByteSize(bytes), ByteSize(whole)))))?;
        Ok(RequiredSpace { bytes, available: filesystem.map(|filesystem| filesystem.writable_bytes()) })
    }

    pub(super) fn destination(self, restore: Uuid, change: &'opened DataChange) -> Result<Destination<'opened>, DeploymentError> {
        match (self, change) {
            (Self::Postgres { target, .. }, DataChange::Postgres { restoration, .. } | DataChange::Recovery { restoration, .. }) =>
                Ok(Destination::Postgres { target, server: Box::new(target.postgres()?), restoration, recovery: change.recovery() }),
            (Self::Server(target), DataChange::Server { successor }) => Ok(Destination::Server { target, server: Box::new(target.postgres()?), successor }),
            (Self::KeyValue { target, state }, DataChange::KeyValue { restoration, engine, volume, created, .. }) =>
                Ok(Destination::KeyValue { server: valkey::server(target)?, state, restoration, engine: *engine, planned: (volume, *created) }),
            (Self::Bucket { target, .. }, DataChange::Bucket { restore }) => Ok(Destination::Bucket { target, restore }),
            (Self::Volume { docker, observed, subpath, disk: None }, DataChange::Volume { volume, created }) => Ok(Destination::Volume { docker, observed, subpath, planned: (volume, *created) }),
            (Self::Volume { docker, observed, disk: Some(volume), .. }, DataChange::Disk { directory, .. }) => Ok(Destination::Disk { docker, observed, volume, restore, directory: *directory }),
            (Self::Claim(volume), DataChange::Claim { uid, .. }) => Ok(Destination::Claim { volume, uid, copy: Folder::new(restore.to_string())? }),
            (opened, _) => Err(DeploymentError::refused(opened, "the plan restores another kind of data to it")),
        }
    }
}

impl Contents {
    fn files(&self, data: impl fmt::Display) -> Result<&Summary, DeploymentError> {
        if let Self::Volume(summary) = self { Ok(summary) } else { Err(DeploymentError::refused(data, "the archive holds another kind of data")) }
    }
}

fn needed(Summary { files, bytes, .. }: &Summary) -> u64 {
    const BLOCK: u64 = 4 << 10;
    let entries = u64::try_from(*files).unwrap_or(u64::MAX).saturating_add(1);
    bytes.saturating_add(entries.saturating_mul(BLOCK))
}

async fn key_value_volume(target: ServiceTarget<'_>, state: &Snapshot) -> Result<Volume, DeploymentError> {
    let instance: &Name = target.stored.name;
    let recorded = RecordedVolume::of(state, state.member_volume(target.stored).ok_or_else(|| DeploymentError::refused(instance, "has no recorded data volume"))?, None)?;
    let volume = recorded.observe(target.docker, EngineHome::System).await?.ok_or_else(|| DeploymentError::refused(instance, "its durable data volume is unavailable"))?;
    let name = target.container();
    let current = target.docker.container(&name).await?.ok_or(DockerError::Missing { subject: name })?;
    let data = current.inspection.mounts.iter().flatten().find(|mount| mount.destination.as_deref() == Some(container::DATA));
    let (labels, engine) = (current.labels(), ServiceEngine::from(&target.stored.ownership()?.engine));
    (target.docker.project.owns(labels) && service_engine(labels) == Some(engine) && data.and_then(|mount| mount.name.as_ref()) == Some(&volume.name))
        .ok_or_else(|| DeploymentError::refused(instance, "its container does not mount the recorded data volume"))?;
    Ok(volume)
}

fn require_planned((name, made): (&str, Option<Timestamp>), current: &Volume) -> Result<(), DeploymentError> {
    (name == current.name).ok_or_else(|| DeploymentError::refused(name, format_args!("held the data in the plan, and {} holds it now", current.name)))?;
    (made == created(current)).ok_or_else(|| DeploymentError::refused(name, "was made again after the plan"))
}

// --- [LOADING]

impl Destination<'_> {
    pub(super) async fn admit(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { server, restoration, .. } => Ok(restoration.admit(server).await?),
            Self::KeyValue { server, state, engine, planned, .. } => {
                (server.engine == *engine).ok_or_else(|| DeploymentError::refused(server.target.stored.name, format_args!("ran {engine} in the plan, and runs {}", server.engine)))?;
                require_planned(*planned, &key_value_volume(server.target, state).await?)
            }
            Self::Server { .. } | Self::Bucket { .. } => Ok(()),
            Self::Volume { observed, planned, .. } => require_planned(*planned, observed),
            Self::Disk { docker, observed, volume, directory, .. } => {
                (volume.id == *directory).ok_or_else(|| DeploymentError::refused(&volume.owner, "moved to another directory after the plan"))?;
                let (containers, uses) = (docker.volume_consumers(&observed.name).await?, volume.open::<Data>(&docker.host().machine).await?.uses().await?);
                let stops = |Use { mount_point, program, .. }: &Use| mount_point == Path::new(&observed.mountpoint) || containers.iter().any(|(id, _)| program.contains(id));
                uses.iter().find(|held| !stops(held)).map_or(Ok(()), |Use { mount_point, program, .. }| {
                    let place = mount_point.display();
                    Err(DeploymentError::refused(&volume.owner, format_args!("is mounted at {place} by `{program}`, which nothing here stops. End that program or its mount first")))
                })
            }
            Self::Claim { volume, uid, .. } => (volume.uid == *uid).ok_or_else(|| DeploymentError::refused(&volume.claim, format_args!("was made again in {} after the plan", volume.cluster))),
        }
    }

    pub(super) async fn require_copy(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { server, restoration, .. } => Ok(restoration.staged(server).await.map(drop)?),
            Self::KeyValue { server, restoration, .. } => Ok(restoration.staged(server.container()).await?),
            Self::Disk { docker, volume, restore, .. } => {
                let is_staged = matches!(volume.open::<Data>(&docker.host().machine).await?.contents.restorations.get(restore), Some(Restored::Staged(_)));
                is_staged.ok_or_else(|| DeploymentError::refused(&volume.owner, "holds the unpacked archive no longer. Plan the restore again"))
            }
            Self::Server { .. } | Self::Bucket { .. } | Self::Volume { .. } | Self::Claim { .. } => Ok(()),
        }
    }

    pub(super) async fn stage(&self, claimed: &Claimed<'_>, beside: &[&Restoration], archive: impl AsyncFnOnce() -> Result<(Contents, NamedTempFile), DeploymentError>) -> Result<(), DeploymentError> {
        self.admit().await?;
        match self {
            Self::Postgres { server, restoration, recovery: None, .. } => {
                let (_, file) = archive().await?;
                Ok(Box::pin(restoration.stage(server, File::from_std(file.reopen()?), None)).await.map(drop)?)
            }
            Self::Postgres { target, server, restoration, recovery: Some(recovery) } => {
                let together = iter::once(restoration).chain(beside).copied().collect::<Vec<_>>();
                claimed.taking_turns(target.stored.name, async |Turn { archiving }: Turn| Ok(Box::pin(server.stage_recovered(&together, &archiving, recovery, None)).await.map(drop)?)).await
            }
            Self::Server { target, server, successor } =>
                claimed.taking_turns(target.stored.name, async |Turn { archiving }: Turn| Ok(Box::pin(successor.stage(server, &archiving)).await.map(drop)?)).await,
            Self::KeyValue { server, restoration, .. } => {
                let (_, file) = archive().await?;
                Ok(restoration.stage(server.container(), File::from_std(file.reopen()?)).await?)
            }
            Self::Disk { docker, observed, volume, restore, .. } => {
                let mut data = volume.open::<Data>(&docker.host().machine).await?;
                if data.contents.restorations.contains_key(restore) {
                    return Ok(());
                }
                data.discard(*restore).await?;
                let (contents, file) = archive().await?;
                let summary = contents.files(&volume.owner)?;
                let room = Room { filesystem: volumes::filesystem(docker, observed).await?, bytes: summary.bytes, needed: needed(summary), replaced: None };
                room.left(&volume.owner, room.filesystem.writable_bytes())?;
                let remarks = data.stage(*restore, File::from_std(file.reopen()?)).await?;
                (!remarks.is_empty()).then(|| tracing::warn!(volume = %volume.owner, remarks, "the disk cannot keep every attribute of the files in the archive"));
                Ok(())
            }
            Self::Claim { volume, copy, .. } => {
                let (contents, file) = archive().await?;
                let needed = needed(contents.files(&volume.claim)?);
                volume.opened(async |files| Ok(files.stage(copy, needed, File::from_std(file.reopen()?)).await?)).await
            }
            Self::Bucket { .. } | Self::Volume { .. } => Ok(()),
        }
    }

    // --- [EXCHANGE]

    pub(super) async fn seal(&self, claimed: &Claimed<'_>) -> Result<Option<Proof>, DeploymentError> {
        match self {
            Self::Postgres { server, restoration, .. } => Ok(restoration.close(server).await.map(|()| None)?),
            Self::Server { target, server, successor } => {
                let (archiving, state) = (claimed.archiving(target.stored.name).await?, claimed.state());
                let recovered = Box::pin(successor.prepare(server, &archiving, &state.valid_logins(target.stored.name)?, UnarchivedWal::Refuse)).await?;
                Ok(Some(Box::new(recovered).into()))
            }
            Self::KeyValue { .. } | Self::Bucket { .. } | Self::Volume { .. } | Self::Disk { .. } | Self::Claim { .. } => Ok(None),
        }
    }

    pub(super) async fn install(&self, archive: impl AsyncFnOnce() -> Result<(Contents, NamedTempFile), DeploymentError>) -> Result<Option<Proof>, DeploymentError> {
        match self {
            Self::Postgres { server, restoration, .. } => Ok(Some(Box::new(restoration.install(server).await?).into())),
            Self::KeyValue { server, restoration, .. } => {
                self.admit().await?;
                Ok(restoration.install(server.container()).await.map(|()| None)?)
            }
            Self::Bucket { target, restore } => {
                let (_, file) = archive().await?;
                object_storage::connected(*target, async |server| server.storage().install_bucket(file.path(), restore).await.map(|_| None).map_err(bucket_error)).await
            }
            Self::Volume { docker, observed, subpath, .. } => {
                self.admit().await?;
                let (_, file) = archive().await?;
                Ok(docker.extract_volume(observed, subpath.as_deref(), file.reopen()?).await.map(|()| None)?)
            }
            Self::Disk { docker, volume, restore, .. } => {
                self.admit().await?;
                Ok(volume.open::<Data>(&docker.host().machine).await?.install(*restore).await.map(|_| None)?)
            }
            Self::Claim { volume, copy, .. } => {
                self.admit().await?;
                volume.exchange(copy).await.map(|()| None)
            }
            Self::Server { target, .. } => Err(DeploymentError::refused(target.stored.name, "is exchanged as a whole, and not beside other data")),
        }
    }

    pub(super) async fn serve(&self, claimed: &Claimed<'_>, outcome: RestoreOutcome) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { server, restoration, .. } => Ok(restoration.reopen(server).await?),
            Self::Server { server, successor, .. } if outcome != RestoreOutcome::Restored => Ok(successor.undo(server).await?),
            Self::Server { target, server, successor } => {
                self.seal(claimed).await?;
                let machine = target.stored.machine.ok_or_else(|| DeploymentError::refused(target.stored.name, "has no recorded machine. Apply its current placement first"))?;
                let (declared, mut left) = (claimed.require(machine)?, Vec::new());
                let starting = async |_: &Instance<'_>| {
                    left.extend(Box::pin(claimed.converge_machine(declared, true)).await?.into_errors());
                    Ok::<_, DeploymentError>(())
                };
                match Box::pin(successor.install(server, starting)).await {
                    Ok(()) => {
                        left.into_iter().for_each(|error| tracing::warn!(%machine, %error, "something beside the recovered server does not run"));
                        Ok(())
                    }
                    failed => DeploymentError::cleaned(failed, DeploymentError::all(left)),
                }
            }
            Self::KeyValue { .. } | Self::Bucket { .. } | Self::Volume { .. } | Self::Disk { .. } | Self::Claim { .. } => Ok(()),
        }
    }

    pub(super) async fn relays(&self, claimed: &Claimed<'_>, outcome: RestoreOutcome) -> Result<BTreeMap<Database, Relays>, DeploymentError> {
        match self {
            Self::Postgres { target, server, restoration, .. } => {
                let database = Database { instance: target.stored.name.clone().into(), name: restoration.database.clone() };
                let (former, copy) = if outcome == RestoreOutcome::Restored { (restoration.former_name(), database.name.clone()) } else { (database.name.clone(), restoration.copy_name()) };
                let read = async |database: String| session(server, &database, async |connection, schema| schema.relay_progress(connection, None).await).await;
                let (former, copy) = tokio::join!(read(former), read(copy));
                both(former, copy).map(|(former, copy)| BTreeMap::from([(database, Relays { former, copy })]))
            }
            Self::Server { target, server, successor } if outcome != RestoreOutcome::Restored => {
                let shares = &target.stored.ownership()?.shares;
                let reading = async |isolated: IsolatedServer<'_>| relays_in(*isolated, |database| shares.contains_key(database)).await;
                claimed.relays_beside(&claimed.state(), target.stored.name, Box::pin(successor.with_recovered(server, reading)).await?).await
            }
            Self::Server { .. } | Self::KeyValue { .. } | Self::Bucket { .. } | Self::Volume { .. } | Self::Disk { .. } | Self::Claim { .. } => Ok(BTreeMap::new()),
        }
    }

    // --- [REMOVAL]

    pub(super) async fn decide(&self, known: Option<&Proof>) -> Result<Option<Write>, DeploymentError> {
        match self {
            Self::Postgres { server, restoration, .. } => Ok(restoration.settle(server).await?.map(|copy| Write::Completed(Some(Box::new(copy).into())))),
            Self::KeyValue { server, restoration, .. } => Ok(restoration.settle(server.container()).await?.then_some(Write::Completed(None))),
            Self::Server { target, successor, .. } if target.stored.member.directory.as_ref() == Some(&successor.directory()) => Ok(Some(Write::Completed(known.cloned()))),
            Self::Server { server, successor, .. } => Ok(successor.undo(server).await.map(|()| None)?),
            Self::Disk { docker, volume, restore, .. } => {
                let mut data = volume.open::<Data>(&docker.host().machine).await?;
                match data.former(*restore) {
                    Some(_) => Ok(Some(Write::Completed(None))),
                    None => Ok(data.discard(*restore).await.map(|()| None)?),
                }
            }
            Self::Claim { volume, copy, .. } => {
                if volume.discard(copy).await? {
                    return Ok(None);
                }
                volume.exchange(copy).await.map(|()| Some(Write::Completed(None)))
            }
            Self::Bucket { .. } | Self::Volume { .. } => Ok(None),
        }
    }

    pub(super) async fn forget(&self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { server, restoration, .. } => Ok(restoration.forget(server).await?),
            Self::Server { server, successor, .. } => Ok(successor.forget(server).await?),
            Self::KeyValue { server, restoration, .. } => Ok(restoration.forget(server.container()).await?),
            Self::Disk { docker, volume, restore, .. } => Ok(volume.open::<Data>(&docker.host().machine).await?.discard(*restore).await?),
            Self::Bucket { .. } | Self::Volume { .. } | Self::Claim { .. } => Ok(()),
        }
    }
}
