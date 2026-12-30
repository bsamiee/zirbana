use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, Read};

use jiff::Timestamp;
use oci_spec::distribution::Reference;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedName};
use zirbana::resource::bucket::Bucket;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::{Kv, Request};
use zirbana_backup::Subject;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_object_storage::{BucketArchive, BucketCapture, BucketError};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::backup::Snapshot as DatabaseSnapshot;
use zirbana_valkey::container::Dataset;
use zirbana_valkey::{ADMINISTRATOR, Server};
use zirbana_volumes::catalog::Volume;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::{Summary, VersionId};

use super::refused;
use crate::DeploymentError;
use crate::containers::volumes::claims::ClaimedVolume;
use crate::containers::volumes::records::{RecordedVolume, machine};
use crate::containers::volumes::versions::opened;
use crate::host::ownership::NAMESPACE;
use crate::host::paths::EngineHome;
use crate::operator::Operator;
use crate::services::{ServiceTarget, object_storage, valkey};
use crate::state::record::Engine;
use crate::state::volumes::{Mounts, NamedStorage, NamedVolume, VolumeEntry};
use crate::state::work::continuity::{Data, Database, Omission, Resource};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

impl Database {
    const KEY_VALUE: &str = "0";

    pub(super) fn key_value(instance: RecordedName) -> Self { Self { instance, name: Self::KEY_VALUE.to_owned() } }

    pub(super) fn subject(&self) -> Subject { Subject { service: self.instance.to_string(), name: self.name.clone() } }

    pub(super) fn unmanaged(&self) -> DeploymentError { refused(self, "is no PostgreSQL database or key-value store on a machine of the environment") }
}

impl From<Database> for Data {
    fn from(database: Database) -> Self { if database.name == Database::KEY_VALUE { Self::KeyValue(database.instance) } else { Self::Database(database) } }
}

impl Data {
    pub(super) fn of(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Self> {
        let (server, name) = (instance.name().clone().into(), share.object().to_owned());
        match (instance.hosting.engine()?, &share.kind) {
            (ServiceEngine::Postgres, ShareKind::Database { .. }) => Some(Self::Database(Database { instance: server, name })),
            (ServiceEngine::Valkey | ServiceEngine::Redis, ShareKind::Prefix) if instance.category == ServiceKind::Resource(ResourceKind::Kv) => Some(Self::KeyValue(server)),
            (ServiceEngine::Seaweedfs | ServiceEngine::Rustfs, ShareKind::Bucket(_)) => Some(Self::Bucket { owner: share.owner.clone(), instance: server, name, writable: !share.is_read() }),
            _ => None,
        }
    }

    pub(crate) const fn database(&self) -> Option<&Database> { if let Self::Database(database) = self { Some(database) } else { None } }

    pub(crate) const fn owner(&self) -> Option<&Address> {
        match self {
            Self::Database(_) | Self::KeyValue(_) | Self::Keys { .. } => None,
            Self::Bucket { owner, .. } | Self::Volume(owner) => Some(owner),
        }
    }

    pub(crate) const fn instance(&self) -> Option<&Name> {
        match self {
            Self::Database(Database { instance, .. }) | Self::KeyValue(instance) | Self::Keys { instance, .. } | Self::Bucket { instance, .. } => Some(&instance.0),
            Self::Volume(_) => None,
        }
    }

    pub(super) fn server(&self, state: &Snapshot) -> Option<Address> { self.instance().map(|instance| state.services.address(instance)) }

    pub(super) fn volume<'state>(&self, state: &'state Snapshot) -> Option<VolumeEntry<'state>> {
        match self {
            Self::Volume(owner) => state.volumes.named_at(owner).map(VolumeEntry::from),
            Self::Database(_) | Self::KeyValue(_) | Self::Keys { .. } | Self::Bucket { .. } => None,
        }
    }

    pub(super) fn shared<'state>(&self, state: &'state Snapshot) -> Option<(&'state Id<{ Kind::Volume }>, &'state NamedVolume)> {
        self.volume(state)?.named().filter(|(_, recorded)| matches!(recorded.storage, NamedStorage::Shared { .. } | NamedStorage::Cluster { .. }))
    }

    pub(super) fn claimed<'state>(&self, state: &'state Snapshot) -> Option<(&'state Id<{ Kind::Cluster }>, &'state Id<{ Kind::Volume }>, &'state NamedVolume)> {
        let (id, recorded) = self.volume(state)?.named()?;
        if let NamedStorage::Cluster { cluster, .. } = &recorded.storage { Some((cluster, id, recorded)) } else { None }
    }

    pub(super) fn target(&self, state: &Snapshot) -> Result<ComputeTarget, DeploymentError> {
        match self.claimed(state) {
            Some((cluster, ..)) => Ok(cluster.clone().into()),
            None => Ok(Id::<{ Kind::Machine }>::try_from(self.machine(state)?.clone())?.into()),
        }
    }

    pub(crate) fn version(&self, state: &Snapshot) -> Option<VersionId> {
        let (_, recorded) = self.shared(state)?;
        if let NamedStorage::Shared { mounts: Mounts::Versions { published, .. }, .. } = &recorded.storage { Some((*published)?.version) } else { None }
    }

    pub(super) fn machine<'state>(&self, state: &'state Snapshot) -> Result<&'state Name, DeploymentError> {
        let volume = self.volume(state);
        let machine = match self.instance() {
            Some(instance) => state.writer(instance)?.machine.map(Id::name),
            None => volume.and_then(|volume| volume.machine().or_else(|| shared_machine(state, volume))),
        };
        machine.ok_or_else(|| match volume {
            Some(volume) => refused(self, format_args!("is recorded as {volume}, and no machine in service has files of it that an archive could hold")),
            None => refused(self, "has no recorded machine. Apply its current placement first"),
        })
    }

    pub(super) async fn docker(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<Docker, DeploymentError> {
        operator.docker(operator.environment.map(|_| self.machine(state)).transpose()?, state).await
    }

    pub(crate) fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Database(database) => database.subject(),
            Self::KeyValue(instance) => Database::key_value(instance.clone()).subject(),
            Self::Keys { instance, namespace } => Subject { service: instance.to_string(), name: namespace.clone() },
            Self::Bucket { owner, .. } | Self::Volume(owner) => archived_subject(state, owner),
        }
    }

    pub(crate) fn covered(&self, state: &Snapshot) -> bool {
        let awaits_version = self.shared(state).is_some_and(|(_, recorded)| recorded.awaits_version());
        !awaits_version && self.owner().is_none_or(|owner| covered(state, owner))
    }

    pub(super) async fn in_cluster(&self, operator: &Operator<'_>, state: &Snapshot, claim: Option<&Claim>) -> Result<Option<Opened<'static>>, DeploymentError> {
        let Some((_, id, recorded)) = self.claimed(state) else { return Ok(None) };
        self.covered(state).ok_or_else(|| refused(self, "another resource owns its data or archive history"))?;
        Ok(ClaimedVolume::of(operator, state, (id, recorded), claim).await?.map(Box::new).map(Opened::Claim))
    }

    pub(crate) async fn open<'opened>(
        &'opened self,
        place: (&'opened Docker, &'opened Project, EngineHome<'_>),
        state: &'opened Snapshot,
        bound: NonZero<usize>,
    ) -> Result<Opened<'opened>, DeploymentError> {
        let volume = self.volume(state).map(|volume| RecordedVolume::of(state, volume)).transpose()?;
        self.open_recorded(place, state, volume.as_ref(), bound).await
    }

    pub(super) async fn open_recorded<'opened>(
        &'opened self,
        (docker, project, home): (&'opened Docker, &'opened Project, EngineHome<'_>),
        state: &'opened Snapshot,
        volume: Option<&RecordedVolume>,
        bound: NonZero<usize>,
    ) -> Result<Opened<'opened>, DeploymentError> {
        self.covered(state).ok_or_else(|| refused(self, "another resource owns its data or archive history"))?;
        let server = |instance: &'opened Name| Ok::<_, DeploymentError>(ServiceTarget { docker, project, stored: state.writer(instance)?, bound });
        let running = |instance: &'opened Name, is_expected: fn(&Engine) -> bool| {
            let target = server(instance)?;
            let engine = &target.stored.ownership()?.engine;
            is_expected(engine).ok_or_else(|| refused(self, format_args!("its server runs {engine}. Apply the definition first")))?;
            Ok::<_, DeploymentError>(target)
        };
        match self {
            Self::Database(Database { instance, name }) => Ok(Opened::Postgres { target: running(instance, |engine| matches!(engine, Engine::Postgres(_)))?, name }),
            Self::KeyValue(instance) => Ok(Opened::KeyValue { target: running(instance, |engine| matches!(engine, Engine::KeyValue(_)))?, state }),
            Self::Keys { instance, namespace } => Ok(Opened::Keys { target: server(instance)?, namespace }),
            Self::Bucket { instance, name, .. } => Ok(Opened::Bucket { target: server(instance)?, name }),
            Self::Volume(owner) => {
                let volume = volume.ok_or_else(|| refused(owner, "apply its volume before using its archives"))?;
                let observed = volume.observe(project, docker, home).await?.ok_or_else(|| refused(owner, "its retained volume is missing"))?;
                let source = volume.entry().named().map(|(_, recorded)| recorded.source());
                let is_published = source.as_ref().is_some_and(|source| source.read_only);
                (!is_published).ok_or_else(|| refused(owner, "holds versions, which never change. `zirbana volume publish` with `archive:UUID` brings the one of an archive back"))?;
                let disk = volume.on_disk().map(|(mount, directory)| Box::new(VolumeOnDisk { owner: owner.clone(), mount: mount.clone(), directory }));
                Ok(Opened::Volume { docker, project, observed: Box::new(observed), subpath: source.and_then(|source| source.subpath), disk })
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Declared<'placed, P> {
    pub(crate) data: Data,
    pub(crate) owner: Address,
    pub(super) share: Option<(&'placed Instance<P>, &'placed Share)>,
}

impl<P> Declared<'_, P> {
    pub(super) fn is_read(&self) -> bool { self.share.is_some_and(|(_, share)| share.is_read()) }
}

impl Resource {
    pub(crate) fn omits(&self, name: &[u8]) -> bool { matches!(&self.omission, Some(Omission::Names(copies)) if copies.omits(name)) }

    pub(super) fn omitted_tables(&self) -> BTreeSet<String> {
        match &self.omission {
            Some(Omission::Tables(patterns)) => patterns.iter().map(ToString::to_string).collect(),
            Some(Omission::Names(_)) | None => BTreeSet::new(),
        }
    }
}

// --- [CONTENTS]

pub(crate) struct VolumeOnDisk {
    owner: Address,
    mount: Mount,
    directory: Uuid,
}

impl VolumeOnDisk {
    pub(super) async fn replace(&self, docker: &Docker, restore: Uuid, archive: File) -> Result<(), DeploymentError> {
        let Self { owner, mount, directory } = self;
        let Volume::Data(data) = opened(&machine(docker), mount, (owner, *directory)).await? else { return Err(refused(owner, "holds versions")) };
        let restoration = data.restoration(restore);
        let remarks = restoration.stage(archive).await?;
        (!remarks.is_empty()).then(|| tracing::warn!(volume = %owner, remarks, "the disk cannot keep every attribute of the files in the archive"));
        restoration.replace().await?;
        Ok(restoration.discard().await?)
    }
}

pub(crate) enum Opened<'opened> {
    Postgres { target: ServiceTarget<'opened>, name: &'opened str },
    KeyValue { target: ServiceTarget<'opened>, state: &'opened Snapshot },
    Keys { target: ServiceTarget<'opened>, namespace: &'opened str },
    Bucket { target: ServiceTarget<'opened>, name: &'opened str },
    Volume { docker: &'opened Docker, project: &'opened Project, observed: Box<bollard::models::Volume>, subpath: Option<String>, disk: Option<Box<VolumeOnDisk>> },
    Claim(Box<ClaimedVolume>),
}

impl fmt::Display for Opened<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres { target, name } => write!(out, "{}/{name}", target.stored.name),
            Self::KeyValue { target, .. } => target.stored.name.fmt(out),
            Self::Keys { target, namespace } => write!(out, "{}/{namespace}", target.stored.name),
            Self::Bucket { target, name } => write!(out, "bucket {name} on {}", target.stored.name),
            Self::Volume { observed, .. } => write!(out, "volume {}", observed.name),
            Self::Claim(volume) => write!(out, "claim {} in {}", volume.claim.name, volume.cluster),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Contents {
    Postgres(DatabaseSnapshot),
    KeyValue(Dataset),
    Keys,
    Bucket(BucketArchive),
    Volume(Summary),
}

impl Contents {
    pub(crate) fn holds(&self, version: VersionId) -> bool { matches!(self, Self::Volume(Summary { id, .. }) if *id == version) }

    pub(super) fn image(&self) -> Option<Result<Reference, DockerError>> {
        let (Self::Postgres(DatabaseSnapshot { image, .. }) | Self::KeyValue(Dataset { image, .. })) = self else { return None };
        let reference = image.parse::<Reference>().ok().filter(|reference| reference.digest().is_some());
        Some(reference.ok_or_else(|| DockerError::Missing { subject: format!("a portable repository digest of `{image}`") }))
    }

    pub(super) fn require(&self, data: &Data) -> Result<(), DeploymentError> {
        let is_same = match (self, data) {
            (Self::Postgres(snapshot), Data::Database(database)) => snapshot.database == database.name,
            (Self::KeyValue(_), Data::KeyValue(_)) | (Self::Keys, Data::Keys { .. }) | (Self::Bucket(_), Data::Bucket { .. }) | (Self::Volume(_), Data::Volume(_)) => true,
            (Self::Postgres(_) | Self::KeyValue(_) | Self::Keys | Self::Bucket(_) | Self::Volume(_), _) => false,
        };
        is_same.ok_or_else(|| refused(data, "the archive holds another kind of data or another database"))
    }

    pub(super) fn is_from(&self, engine: &Engine) -> bool {
        match self {
            Self::Postgres(_) => matches!(engine, Engine::Postgres(_)),
            Self::KeyValue(dataset) => *engine == Engine::KeyValue(dataset.engine),
            Self::Keys | Self::Bucket(_) | Self::Volume(_) => true,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Captured {
    pub(crate) at: Timestamp,
    pub(crate) contents: Contents,
    pub(crate) file: NamedTempFile,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn declared<'placed, P: ServicePlacement + 'placed>(
    instances: impl IntoIterator<Item = &'placed Instance<P>, IntoIter: Clone>,
    volumes: impl IntoIterator<Item = Address>,
) -> impl Iterator<Item = Declared<'placed, P>> {
    let instances = instances.into_iter();
    let managed = instances.clone().filter_map(|instance| Some(Address::from(instance.volume.as_ref()?))).collect::<BTreeSet<_>>();
    let shared =
        instances.flat_map(|instance| instance.shares.iter().filter_map(move |share| Some(Declared { data: Data::of(instance, share)?, owner: share.owner.clone(), share: Some((instance, share)) })));
    let volumes = volumes.into_iter().filter(move |owner| !managed.contains(owner)).map(|owner| Declared { data: Data::Volume(owner.clone()), owner, share: None });
    shared.chain(volumes)
}

pub(crate) fn sources<'placed, P: 'placed>(declared: impl IntoIterator<Item = Declared<'placed, P>>) -> BTreeMap<Data, BTreeSet<Address>> {
    zirbana::errors::grouped(declared.into_iter().map(|Declared { data, owner, .. }| (data, [owner])))
}

pub(crate) fn resources<'placed, P: ServicePlacement + 'placed>(
    document: &Document,
    instances: impl IntoIterator<Item = &'placed Instance<P>, IntoIter: Clone>,
    volumes: impl IntoIterator<Item = Address>,
) -> BTreeMap<Address, Resource> {
    let omissions = document.apps.iter().flat_map(|app| {
        app.resources.iter().filter_map(move |(key, request)| {
            let omission = match request {
                Request::Postgres(Postgres { copies, .. }) => Omission::Tables(copies.as_ref()?.omit.clone()),
                Request::Kv(Kv { copies, .. }) | Request::Bucket(Bucket { copies, .. }) => Omission::Names(copies.clone()?),
                _ => return None,
            };
            Some((app.address(key)?, omission))
        })
    });
    let mut omissions = omissions.collect::<BTreeMap<_, _>>();
    let writable = declared(instances, volumes).filter(|source| !source.is_read());
    let resources = writable.map(|Declared { data, owner, share }| {
        let data = match (data, share) {
            (Data::KeyValue(instance), Some((_, share))) => Data::Keys { instance, namespace: share.object().to_owned() },
            (data, _) => data,
        };
        let omission = omissions.remove(&owner);
        (owner.clone(), Resource { owner, data, omission })
    });
    resources.collect()
}

fn archive_owner<'state>(state: &'state Snapshot, owner: &'state Address) -> &'state Address { state.archive_owners.get(owner).map_or(owner, |original| &original.0) }

pub(super) fn owns_archive(state: &Snapshot, owner: &Address) -> bool {
    let archive = archive_owner(state, owner);
    state.volumes.named_at(owner).is_none_or(|(_, volume)| volume.archive.is_some()) && state.archive_owners.iter().all(|(current, original)| current == owner || original.0 != *archive)
}

fn shared_machine<'state>(state: &'state Snapshot, volume: VolumeEntry<'state>) -> Option<&'state Name> { volume.machines().find(|machine| !state.is_down(machine)) }

pub(super) fn covered(state: &Snapshot, owner: &Address) -> bool {
    let held_by_services = state.volumes.named_at(owner).is_some_and(|(_, recorded)| state.services.occupants(&recorded.volume).next().is_some());
    owns_archive(state, owner) && !held_by_services
}

pub(super) fn archived_subject(state: &Snapshot, owner: &Address) -> Subject {
    let owner = archive_owner(state, owner);
    Subject { service: owner.to_string(), name: owner.kind().to_string() }
}

impl Opened<'_> {
    pub(crate) async fn capture(&self, omits: impl Fn(&[u8]) -> bool, taken: impl FnOnce(Timestamp)) -> Result<Captured, DeploymentError> {
        let file = NamedTempFile::new()?;
        let mut output = File::from_std(file.reopen()?);
        let (at, contents) = match self {
            Self::Postgres { target, name } => {
                let server = target.postgres()?;
                let dumping = server.snapshot(name, async |dump| {
                    taken(dump.snapshot.captured);
                    dump.write(&mut output).await
                });
                let snapshot = Box::pin(dumping).await?;
                (snapshot.captured, Contents::Postgres(snapshot))
            }
            Self::KeyValue { target, .. } => {
                let dataset = dataset(*target, &mut output, taken).await?;
                (dataset.captured, Contents::KeyValue(dataset))
            }
            Self::Keys { target, namespace } => {
                let whole = NamedTempFile::new()?;
                let dataset = dataset(*target, &mut File::from_std(whole.reopen()?), taken).await?;
                let image = target.docker.image_of(&target.container()).await?.id.to_string();
                let exporting = async |server: Server| Ok::<_, DeploymentError>(server.export_keys(namespace, omits, &mut output).await?);
                dataset.with_server(target.docker, &NAMESPACE, &image, File::from_std(whole.reopen()?), exporting).await?;
                (dataset.captured, Contents::Keys)
            }
            Self::Bucket { target, name } => {
                let archiving = object_storage::connected(*target, async |server| {
                    let captured = Timestamp::now();
                    let snapshot = server.storage().snapshot_bucket(name, omits).await.map_err(bucket_error)?;
                    let (is_versioned, archiving) = (snapshot.is_versioned(), snapshot.capture(file.reopen()?, target.bound));
                    let archive = if is_versioned {
                        taken(captured);
                        archiving.await
                    } else {
                        archiving.await.inspect(|_| taken(captured))
                    };
                    let archive = archive.and_then(BucketCapture::complete).map_err(bucket_error)?;
                    Ok((captured, Contents::Bucket(archive)))
                });
                archiving.await?
            }
            Self::Volume { docker, project, observed, subpath, .. } => {
                let captured = Timestamp::now();
                docker.archive_volume(project, observed, subpath.as_deref(), file.reopen()?).await?;
                taken(captured);
                (captured, Contents::Volume(summary(file.reopen()?).await?))
            }
            Self::Claim(volume) => {
                let captured = Timestamp::now();
                volume.read(&mut output).await?;
                output.flush().await?;
                taken(captured);
                (captured, Contents::Volume(summary(file.reopen()?).await?))
            }
        };
        output.flush().await?;
        contents.image().transpose()?;
        Ok(Captured { at, contents, file })
    }
}

async fn dataset(target: ServiceTarget<'_>, output: &mut File, taken: impl FnOnce(Timestamp)) -> Result<Dataset, DeploymentError> {
    let (container, login) = (target.container(), target.stored.administrator(ADMINISTRATOR)?);
    let server = valkey::server(target, &container)?;
    let copying = server.capture(login.into(), Ready::within().into(), async |dataset, snapshot| {
        taken(dataset.captured);
        snapshot.write(output).await?;
        Ok::<_, DeploymentError>(dataset)
    });
    copying.await
}

pub(super) async fn summary(archive: impl Read + Send + 'static) -> Result<Summary, DeploymentError> {
    let reading = spawn_blocking(move || {
        let mut archive = BufReader::new(archive);
        let summary = Summary::read(&mut archive)?;
        io::copy(&mut archive, &mut io::sink()).map(|_| summary)
    });
    Ok(reading.await.map_err(io::Error::from)??)
}

pub(super) fn bucket_error(source: BucketError) -> DeploymentError {
    match source {
        BucketError::Transfer(source) => source.into(),
        BucketError::Unsupported(_) | BucketError::Changed(_) | BucketError::Concurrent(_) | BucketError::Plan => refused("bucket transfer", source),
        source => io::Error::other(source).into(),
    }
}
