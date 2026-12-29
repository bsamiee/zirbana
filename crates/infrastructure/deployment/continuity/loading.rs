use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana_backup::Archive;
use zirbana_docker::DockerError;
use zirbana_docker::containers::labels;
use zirbana_jobs::postgres::restoration::RelayProgress;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_object_storage::BucketRestore;
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::{ArchiveReader, Identity, archived_database};
use zirbana_valkey::container::{self, Engine};

use super::data::{Contents, Opened, bucket_error};
use super::refused;
use crate::DeploymentError;
use crate::containers::volumes::records::RecordedVolume;
use crate::errors::both;
use crate::host::ownership::{NAMESPACE, service_engine};
use crate::services::postgres::queues::session;
use crate::services::{ServiceTarget, object_storage, valkey};
use crate::state::Snapshot;
use crate::state::record::{Retained, created};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEW]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Change {
    Postgres { system: u64, oid: u32, limit: i32, source_system: u64, reader: ArchiveReader, bytes: u64, required_bytes: u64, objects: Vec<ObjectDifference> },
    KeyValue { engine: Engine, volume: Box<Retained>, current_keys: u64, archived_keys: u64 },
    Bucket { restore: BucketRestore },
    Volume { volume: Box<Retained> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObjectDifference {
    pub object: String,
    pub archive: Value,
    pub current: Value,
}

impl Rename for Change {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            Self::KeyValue { engine, volume, current_keys, archived_keys } => Self::KeyValue { engine, volume: volume.renamed(renames), current_keys, archived_keys },
            Self::Volume { volume } => Self::Volume { volume: volume.renamed(renames) },
            unnamed @ (Self::Postgres { .. } | Self::Bucket { .. }) => unnamed,
        }
    }
}

// --- [PROGRESS]

#[derive(Debug, Clone, Copy)]
pub(super) struct Slot {
    pub(super) load: Uuid,
    pub(super) index: usize,
}

impl Slot {
    fn candidate(self) -> String { format!("copy_{}_{}", self.load.simple(), self.index) }

    fn former(self) -> String { format!("former_{}_{}", self.load.simple(), self.index) }

    fn marker(self) -> String { format!("{} {}", self.load, self.index) }

    pub(super) fn former_location(self, change: &Change) -> Option<String> {
        match change {
            Change::Postgres { .. } => Some(self.former()),
            Change::KeyValue { .. } => Some(container::Restoration(self.load).former_data()),
            Change::Bucket { .. } | Change::Volume { .. } => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Loaded {
    Started { oid: Option<u32> },
    Database(Box<LoadedDatabase>),
    Keys,
    Preserved(Box<Archive>),
    Exchanged(Option<Box<LoadedDatabase>>),
}

#[derive(Serialize, Deserialize)]
pub(super) struct LoadedDatabase {
    oid: u32,
    comment: Option<String>,
    pub(super) relay: RelayProgress,
    pub(super) verified: VerifiedRestore,
}

impl Loaded {
    pub(super) fn exchanged(self) -> Self {
        match self {
            Self::Database(database) => Self::Exchanged(Some(database)),
            Self::Started { .. } | Self::Keys | Self::Preserved(_) => Self::Exchanged(None),
            exchanged @ Self::Exchanged(_) => exchanged,
        }
    }

    pub(super) fn database(&self) -> Option<&LoadedDatabase> {
        match self {
            Self::Database(database) | Self::Exchanged(Some(database)) => Some(database),
            Self::Started { .. } | Self::Keys | Self::Preserved(_) | Self::Exchanged(None) => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Access {
    Closing,
    Exchanging,
    Restored,
    Returned,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVIEW]

impl Opened<'_> {
    pub(super) async fn compare(&self, contents: &Contents, file: &NamedTempFile) -> Result<Change, DeploymentError> {
        match (self, contents) {
            (Self::Postgres { target, name }, Contents::Postgres(snapshot)) => {
                let server = target.postgres()?;
                let requested = [*name];
                let dump = archived(file).await?;
                let (required_bytes, current) = tokio::join!(dump.required_bytes(&server, name), server.database_copies(&requested));
                let (required_bytes, current) = both(required_bytes.map_err(DeploymentError::from), current.map_err(DeploymentError::from))?;
                let current = current.get(*name).ok_or_else(|| refused(name, "its database changed while it was read"))?;
                let Identity { system, oid } = current.identity;
                server.system.is_none_or(|recorded| recorded == system).ok_or_else(|| refused(name, "its recorded cluster changed"))?;
                let live = Box::pin(server.inventory(name)).await?;
                let objects = dump.inventory.changes(&live).map(|changed| ObjectDifference { object: changed.object, archive: changed.expected, current: changed.actual }).collect();
                Ok(Change::Postgres { system, oid, limit: current.limit, source_system: snapshot.system, reader: dump.reader, bytes: dump.bytes, required_bytes, objects })
            }
            (Self::KeyValue { target, state }, Contents::KeyValue(dataset)) => {
                let (container, volume) = (target.container(), key_value_volume(*target, state).await?);
                let server = valkey::server(*target, &container)?;
                (server.engine == dataset.engine).ok_or_else(|| refused(self, format_args!("the archive was made by {}", dataset.engine)))?;
                let (image, namespace) = (target.docker.image_of(&container).await?, NAMESPACE);
                let loading = dataset.rehearse(target.docker, &namespace, image.id.as_ref(), File::from_std(file.reopen()?));
                let (current, archived) = tokio::join!(server.statistics(), loading);
                let (current, archived_keys) = both(current.map_err(DeploymentError::from), archived.map_err(DeploymentError::from))?;
                Ok(Change::KeyValue { engine: dataset.engine, volume: Box::new(volume), current_keys: current.keys(), archived_keys })
            }
            (Self::Bucket { target, name }, Contents::Bucket(_)) => {
                let planning = object_storage::connected(*target, async |server| server.storage().plan_bucket_restore(name, file.path(), target.bound).await.map_err(bucket_error));
                Ok(Change::Bucket { restore: planning.await? })
            }
            (Self::Volume { identity, .. }, Contents::Volume) => Ok(Change::Volume { volume: Box::new(identity.clone()) }),
            _ => Err(refused("the archive", "it holds another kind of data than its target")),
        }
    }

    pub(super) async fn require(&self, change: &Change, is_sealed: bool) -> Result<(), DeploymentError> {
        match (self, change) {
            (Self::Postgres { target, name }, Change::Postgres { system, oid, limit, .. }) => {
                let (planned, copies) = (Identity { system: *system, oid: *oid }, target.postgres()?.database_copies(&[name]).await?);
                let current = copies.get(*name).ok_or_else(|| refused(self, "is no longer on its server"))?;
                (current.identity == planned)
                    .ok_or_else(|| refused(self, format_args!("was database {oid} of cluster {system} in the plan, and is {} of {}", current.identity.oid, current.identity.system)))?;
                (current.limit == *limit || is_sealed && current.limit == 0).ok_or_else(|| refused(self, format_args!("had the connection limit {limit} in the plan, and has {}", current.limit)))
            }
            (Self::KeyValue { target, state }, Change::KeyValue { engine, volume, .. }) => {
                let current = target.stored.ownership()?.engine;
                (valkey::software(current) == Some(*engine)).ok_or_else(|| refused(self, format_args!("ran {engine} in the plan, and runs {current}")))?;
                self.require_volume(volume, &key_value_volume(*target, state).await?)
            }
            (Self::Volume { identity, .. }, Change::Volume { volume }) => self.require_volume(volume, identity),
            (Self::Bucket { .. }, Change::Bucket { .. }) => Ok(()),
            _ => Err(refused(self, "the plan restores another kind of data to it")),
        }
    }

    fn require_volume(&self, planned: &Retained, current: &Retained) -> Result<(), DeploymentError> {
        (planned.volume == current.volume).ok_or_else(|| refused(self, format_args!("had its data in volume {} in the plan, and has it in {}", planned.volume, current.volume)))?;
        (planned == current).ok_or_else(|| refused(self, format_args!("volume {} was made again or moved to another disk after the plan", current.volume)))
    }
}

async fn archived(file: &NamedTempFile) -> Result<zirbana_postgres::docker::ArchivedDatabase, DeploymentError> {
    let file = file.reopen()?;
    Ok(spawn_blocking(move || archived_database(file)).await.map_err(std::io::Error::from)??)
}

async fn key_value_volume(target: ServiceTarget<'_>, state: &Snapshot) -> Result<Retained, DeploymentError> {
    let instance: &Name = target.stored.name;
    let (point, volume) = state.service_volume(instance).ok_or_else(|| refused(instance, "has no recorded data volume"))?;
    let recorded = RecordedVolume::of(state, (point, volume))?;
    let mounted = recorded.observe(target.project, target.docker).await?.ok_or_else(|| refused(instance, "its durable data volume is unavailable"))?;
    let name = target.container();
    let current = target.docker.container(&name).await?.ok_or(DockerError::Missing { subject: name })?;
    let data = current.mounts.iter().flatten().find(|mount| mount.destination.as_deref() == Some(container::DATA));
    let labels = labels(&current);
    let engine = target.stored.ownership()?.engine;
    (target.project.owns(labels) && service_engine(labels) == Some(engine) && data.and_then(|mount| mount.name.as_ref()) == Some(&volume.volume))
        .ok_or_else(|| refused(instance, "its container does not mount the recorded data volume"))?;
    Ok(Retained { created: created(&mounted), ..volume.clone() })
}

// --- [LOADING]

impl Opened<'_> {
    pub(super) async fn start(&self, change: &Change) -> Result<Option<Loaded>, DeploymentError> {
        match (self, change) {
            (Self::Postgres { target, .. }, Change::Postgres { system, .. }) => Ok(Some(Loaded::Started { oid: Some(target.postgres()?.recovery_identity(*system).await?.oid) })),
            (Self::KeyValue { .. }, _) => Ok(Some(Loaded::Started { oid: None })),
            _ => Ok(None),
        }
    }

    pub(super) async fn load(&self, slot: Slot, (change, started): (&Change, Loaded), contents: &Contents, file: &NamedTempFile) -> Result<Loaded, DeploymentError> {
        match (self, change, started, contents) {
            (Self::Postgres { target, name }, Change::Postgres { system, .. }, Loaded::Started { oid: Some(oid) }, Contents::Postgres(_)) => {
                let server = target.postgres()?;
                let (candidate, marker, identity) = (slot.candidate(), slot.marker(), Identity { system: *system, oid });
                let archive = archived(file).await?;
                let verified = match server.database_copies(&[&candidate]).await?.get(&candidate) {
                    None => Box::pin(server.stage_recovery(File::from_std(file.reopen()?), &candidate, &marker, identity)).await?,
                    Some(copy) if copy.identity == identity && copy.limit == 0 && copy.comment.as_deref() == Some(marker.as_str()) =>
                        archive.inventory.verify(&Box::pin(server.inventory(&candidate)).await?)?,
                    Some(_) => return Err(refused(name, "another database has the name of its recovered copy")),
                };
                let schema = Schema::default();
                let relay = session(&server, &candidate, Some(*system), async |connection| schema.relay_progress(connection).await).await?;
                Ok(Loaded::Database(Box::new(LoadedDatabase { oid, comment: archive.comment().map(str::to_owned), relay, verified })))
            }
            (Self::KeyValue { target, .. }, Change::KeyValue { .. }, Loaded::Started { .. }, Contents::KeyValue(dataset)) => {
                let container = target.container();
                let image = target.docker.image_of(&container).await?;
                dataset.rehearse(target.docker, &NAMESPACE, image.id.as_ref(), File::from_std(file.reopen()?)).await?;
                container::Restoration(slot.load).stage(valkey::server(*target, &container)?, File::from_std(file.reopen()?)).await?;
                Ok(Loaded::Keys)
            }
            (.., loaded, _) => Ok(loaded),
        }
    }

    pub(super) async fn admit(&self, slot: Slot, change: &Change, loaded: Option<&Loaded>, is_sealed: bool) -> Result<(), DeploymentError> {
        self.require(change, is_sealed).await?;
        let (Self::Postgres { target, name }, Some(database)) = (self, loaded.and_then(Loaded::database)) else { return Ok(()) };
        let (server, candidate) = (target.postgres()?, slot.candidate());
        let copies = server.database_copies(&[&candidate]).await?;
        let staged = copies.get(&candidate).filter(|copy| copy.identity.oid == database.oid && copy.limit == 0 && copy.comment == Some(slot.marker()));
        staged.ok_or_else(|| refused(name, "its recovered database changed during preparation"))?;
        Ok(server.admit_exchange(&candidate, name, &slot.former()).await?)
    }

    pub(super) async fn discard(&self, slot: Slot, change: &Change, loaded: &Loaded) -> Result<(), DeploymentError> {
        let oid = match loaded {
            Loaded::Started { oid } => *oid,
            loaded => loaded.database().map(|database| database.oid),
        };
        match (self, change, oid) {
            (Self::Postgres { target, .. }, Change::Postgres { system, .. }, Some(oid)) =>
                Ok(target.postgres()?.discard_staged_recovery(&slot.candidate(), &slot.marker(), Identity { system: *system, oid }).await?),
            (Self::KeyValue { target, .. }, Change::KeyValue { .. }, _) => {
                self.require(change, false).await?;
                Ok(container::Restoration(slot.load).discard(valkey::server(*target, &target.container())?).await?)
            }
            _ => Ok(()),
        }
    }
}

// --- [EXCHANGE]

impl Opened<'_> {
    pub(super) async fn set_connections(&self, change: &Change, loaded: Option<&Loaded>, access: Access) -> Result<(), DeploymentError> {
        let (Self::Postgres { target, name }, Change::Postgres { system, oid, limit, .. }, Some(database)) = (self, change, loaded.and_then(Loaded::database)) else { return Ok(()) };
        let server = target.postgres()?;
        let changed = || refused(name, "its cluster, database or connection limit changed during the restore");
        let copies = server.database_copies(&[name]).await?;
        let current = copies.get(*name).filter(|copy| copy.identity.system == *system && [0, *limit].contains(&copy.limit)).ok_or_else(changed)?;
        let (expected, desired): (&[u32], i32) = match access {
            Access::Closing => (&[*oid], 0),
            Access::Exchanging => (&[*oid, database.oid], 0),
            Access::Restored => (&[database.oid], *limit),
            Access::Returned => (&[*oid], *limit),
        };
        expected.contains(&current.identity.oid).ok_or_else(changed)?;
        if current.limit != desired {
            server.restore_connections(name, current.identity, desired).await?;
        }
        Ok(())
    }

    pub(super) async fn exchange(&self, slot: Slot, change: &Change, loaded: Option<&Loaded>, file: Option<&NamedTempFile>) -> Result<(), DeploymentError> {
        let unavailable = || refused(self, "its archive was not read before the exchange");
        match (self, change) {
            (Self::Postgres { target, name }, Change::Postgres { system, oid, .. }) => {
                let database = loaded.and_then(Loaded::database).ok_or_else(|| refused(name, "no recovered database was recorded"))?;
                let (server, candidate, former) = (target.postgres()?, slot.candidate(), slot.former());
                let previous = Identity { system: *system, oid: *oid };
                let copies = server.database_copies(&[name, &candidate, &former]).await?;
                match [*name, &candidate, &former].map(|name| copies.get(name)) {
                    [Some(serving), None, Some(retired)] if serving.identity.oid == database.oid && retired.identity == previous => Ok(()),
                    [Some(serving), Some(staged), None] if serving.identity == previous && staged.identity.oid == database.oid && staged.limit == 0 && staged.comment == Some(slot.marker()) =>
                        Ok(Box::pin(server.replace((&candidate, database.oid), (name, previous), &former, database.comment.as_deref())).await?),
                    _ => Err(refused(name, "its live, recovered or former database changed during the restore")),
                }
            }
            (Self::KeyValue { target, .. }, Change::KeyValue { .. }) => {
                self.require(change, false).await?;
                Ok(container::Restoration(slot.load).install(valkey::server(*target, &target.container())?).await?)
            }
            (Self::Bucket { target, name }, Change::Bucket { restore }) => {
                let archive = file.ok_or_else(unavailable)?.path();
                object_storage::connected(*target, async |server| server.storage().restore_bucket(name, archive, restore, target.bound).await.map(drop).map_err(bucket_error)).await
            }
            (Self::Volume { docker, project, observed, .. }, Change::Volume { .. }) => {
                self.require(change, false).await?;
                Ok(docker.extract_volume(project, observed, file.ok_or_else(unavailable)?.reopen()?).await?)
            }
            _ => Err(refused(self, "its kind of data changed after review")),
        }
    }

    pub(super) async fn require_former(&self, slot: Slot, change: &Change) -> Result<(), DeploymentError> {
        let (Self::Postgres { target, .. }, Change::Postgres { system, oid, .. }) = (self, change) else { return self.require(change, false).await };
        let (former, identity) = (slot.former(), Identity { system: *system, oid: *oid });
        let copies = target.postgres()?.database_copies(&[&former]).await?;
        copies.get(&former).is_none_or(|copy| copy.identity == identity).ok_or_else(|| refused(self, "its former database changed after review"))
    }

    pub(super) async fn forget(&self, slot: Slot, change: &Change) -> Result<(), DeploymentError> {
        match (self, change) {
            (Self::Postgres { target, .. }, Change::Postgres { system, oid, .. }) => Ok(target.postgres()?.discard_recovery(&slot.former(), Identity { system: *system, oid: *oid }).await?),
            (Self::KeyValue { target, .. }, Change::KeyValue { .. }) => Ok(container::Restoration(slot.load).discard(valkey::server(*target, &target.container())?).await?),
            _ => Ok(()),
        }
    }
}
