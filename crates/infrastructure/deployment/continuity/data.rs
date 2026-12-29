use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use oci_spec::distribution::Reference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Address, Kind};
use zirbana::resource::bucket::Bucket;
use zirbana::resource::postgres::{Postgres, TablePattern};
use zirbana::resource::{Copies, Kv, Request};
use zirbana_backup::Subject;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_object_storage::{BucketArchive, BucketCapture, BucketError};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::backup::Snapshot as DatabaseSnapshot;
use zirbana_valkey::container::Dataset;
use zirbana_valkey::{ADMINISTRATOR, Server};

use super::refused;
use crate::DeploymentError;
use crate::containers::volumes::records::RecordedVolume;
use crate::host::ownership::NAMESPACE;
use crate::operator::Operator;
use crate::services::{ServiceTarget, object_storage, valkey};
use crate::state::Snapshot;
use crate::state::record::{MountPoint, Retained, created};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, clap::Args, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{instance}/{name}")]
pub struct Database {
    #[arg(long, required = false, requires = "name")]
    pub instance: Name,
    #[arg(long = "database", required = false, requires = "instance")]
    pub name: String,
}

impl Database {
    pub(super) const KEY_VALUE: &str = "0";

    pub(super) fn of(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Self> {
        let name = match (instance.placed.engine()?, &share.kind) {
            (ServiceEngine::Postgres, ShareKind::Database { .. }) => share.object(),
            (ServiceEngine::Valkey | ServiceEngine::Redis, ShareKind::Prefix) if instance.category == ServiceKind::Resource(ResourceKind::Kv) => Self::KEY_VALUE,
            _ => return None,
        };
        Some(Self { instance: instance.name().clone(), name: name.to_owned() })
    }

    pub(super) fn subject(&self) -> Subject { Subject { service: self.instance.to_string(), name: self.name.clone() } }

    pub(super) fn unmanaged(&self) -> DeploymentError { refused(self, "is no PostgreSQL database or key-value store on a machine of the environment") }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Data {
    Database(Database),
    #[display("{instance}/{namespace}")]
    Keys {
        instance: Name,
        namespace: String,
    },
    #[display("{owner}")]
    Bucket {
        owner: Address,
        instance: Name,
        name: String,
        writable: bool,
    },
    Volume(Address),
}

impl Rename for Data {
    fn renamed(self, renames: &Renames) -> Self {
        match self {
            unnamed @ (Self::Database(_) | Self::Keys { .. }) => unnamed,
            Self::Bucket { owner, instance, name, writable } => Self::Bucket { owner: owner.renamed(renames), instance, name, writable },
            Self::Volume(owner) => Self::Volume(owner.renamed(renames)),
        }
    }
}

impl Data {
    pub(crate) const fn database(&self) -> Option<&Database> { if let Self::Database(database) = self { Some(database) } else { None } }

    pub(crate) const fn owner(&self) -> Option<&Address> {
        match self {
            Self::Database(_) | Self::Keys { .. } => None,
            Self::Bucket { owner, .. } | Self::Volume(owner) => Some(owner),
        }
    }

    pub(crate) const fn instance(&self) -> Option<&Name> {
        match self {
            Self::Database(Database { instance, .. }) | Self::Keys { instance, .. } | Self::Bucket { instance, .. } => Some(instance),
            Self::Volume(_) => None,
        }
    }

    pub(super) fn server(&self, state: &Snapshot) -> Option<Address> { self.instance().map(|instance| state.services.address(instance)) }

    pub(super) fn retained<'state>(&self, state: &'state Snapshot) -> Result<Option<(&'state MountPoint, &'state Retained)>, DeploymentError> {
        if let Self::Volume(owner) = self { state.volumes.named(owner) } else { Ok(None) }
    }

    pub(super) fn machine<'state>(&self, state: &'state Snapshot) -> Result<&'state Name, DeploymentError> {
        let machine = match self.instance() {
            Some(instance) => state.home(instance),
            None => self.retained(state)?.and_then(|(point, _)| point.replica.machine.as_ref()),
        };
        machine.ok_or_else(|| refused(self, "has no recorded machine. Apply its current placement first"))
    }

    pub(super) async fn docker(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<Docker, DeploymentError> {
        operator.docker(operator.environment.map(|_| self.machine(state)).transpose()?, state).await
    }

    pub(crate) fn subject(&self, state: &Snapshot) -> Subject {
        match self {
            Self::Database(database) => database.subject(),
            Self::Keys { instance, namespace } => Subject { service: instance.to_string(), name: namespace.clone() },
            Self::Bucket { owner, .. } | Self::Volume(owner) => archived_subject(state, owner),
        }
    }

    pub(crate) fn covered(&self, state: &Snapshot) -> bool { self.owner().is_none_or(|owner| covered(state, owner)) }

    pub(crate) async fn open<'opened>(&'opened self, docker: &'opened Docker, project: &'opened Project, state: &'opened Snapshot, bound: NonZero<usize>) -> Result<Opened<'opened>, DeploymentError> {
        let volume = self.retained(state)?.map(|retained| RecordedVolume::of(state, retained)).transpose()?;
        self.open_recorded((docker, project), state, volume.as_ref(), bound).await
    }

    pub(super) async fn open_recorded<'opened>(
        &'opened self,
        (docker, project): (&'opened Docker, &'opened Project),
        state: &'opened Snapshot,
        volume: Option<&RecordedVolume>,
        bound: NonZero<usize>,
    ) -> Result<Opened<'opened>, DeploymentError> {
        self.covered(state).ok_or_else(|| refused(self, "another resource owns its data or archive history"))?;
        let server = |instance: &'opened Name| Ok::<_, DeploymentError>(ServiceTarget { docker, project, stored: state.services.stored(instance)?, bound });
        match self {
            Self::Database(database) => {
                let target = server(&database.instance)?;
                match target.stored.ownership()?.engine {
                    ServiceEngine::Postgres => Ok(Opened::Postgres { target, name: &database.name }),
                    ServiceEngine::Valkey | ServiceEngine::Redis => Ok(Opened::KeyValue { target, state }),
                    engine => Err(refused(self, format_args!("no backup covers what {engine} holds"))),
                }
            }
            Self::Keys { instance, namespace } => Ok(Opened::Keys { target: server(instance)?, namespace }),
            Self::Bucket { instance, name, .. } => Ok(Opened::Bucket { target: server(instance)?, name }),
            Self::Volume(owner) => {
                let volume = volume.ok_or_else(|| refused(owner, "apply its volume before using its archives"))?;
                let observed = volume.observe(project, docker).await?.ok_or_else(|| refused(owner, "its retained volume is missing"))?;
                let identity = Retained { created: created(&observed), ..volume.retained.clone() };
                Ok(Opened::Volume { docker, project, observed: Box::new(observed), identity })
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Resource {
    pub(crate) owner: Address,
    pub(crate) data: Data,
    omission: Option<Omission>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Omission {
    Tables(BTreeSet<TablePattern>),
    Names(Copies),
}

impl Rename for Resource {
    fn renamed(self, renames: &Renames) -> Self { Self { owner: self.owner.renamed(renames), data: self.data.renamed(renames), ..self } }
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

pub(crate) enum Opened<'opened> {
    Postgres { target: ServiceTarget<'opened>, name: &'opened str },
    KeyValue { target: ServiceTarget<'opened>, state: &'opened Snapshot },
    Keys { target: ServiceTarget<'opened>, namespace: &'opened str },
    Bucket { target: ServiceTarget<'opened>, name: &'opened str },
    Volume { docker: &'opened Docker, project: &'opened Project, observed: Box<bollard::models::Volume>, identity: Retained },
}

impl fmt::Display for Opened<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres { target, name } => write!(out, "{}/{name}", target.stored.name),
            Self::KeyValue { target, .. } => target.stored.name.fmt(out),
            Self::Keys { target, namespace } => write!(out, "{}/{namespace}", target.stored.name),
            Self::Bucket { target, name } => write!(out, "bucket {name} on {}", target.stored.name),
            Self::Volume { identity, .. } => write!(out, "volume {}", identity.volume),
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
    Volume,
}

impl Contents {
    pub(super) fn image(&self) -> Option<Result<Reference, DockerError>> {
        let (Self::Postgres(DatabaseSnapshot { image, .. }) | Self::KeyValue(Dataset { image, .. })) = self else { return None };
        let reference = image.parse::<Reference>().ok().filter(|reference| reference.digest().is_some());
        Some(reference.ok_or_else(|| DockerError::Missing { subject: format!("a portable repository digest of `{image}`") }))
    }

    pub(super) fn require(&self, data: &Data) -> Result<(), DeploymentError> {
        let is_same = match (self, data) {
            (Self::Postgres(snapshot), Data::Database(database)) => snapshot.database == database.name,
            (Self::KeyValue(_), Data::Database(database)) => database.name == Database::KEY_VALUE,
            (Self::Keys, Data::Keys { .. }) | (Self::Bucket(_), Data::Bucket { .. }) | (Self::Volume, Data::Volume(_)) => true,
            (Self::Postgres(_) | Self::KeyValue(_) | Self::Keys | Self::Bucket(_) | Self::Volume, _) => false,
        };
        is_same.ok_or_else(|| refused(data, "the archive holds another kind of data or another database"))
    }

    pub(super) fn is_from(&self, engine: ServiceEngine) -> bool {
        match self {
            Self::Postgres(_) => engine == ServiceEngine::Postgres,
            Self::KeyValue(dataset) => valkey::software(engine) == Some(dataset.engine),
            Self::Keys | Self::Bucket(_) | Self::Volume => true,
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
    let shared = instances.flat_map(|instance| {
        instance.shares.iter().filter_map(move |share| {
            let is_bucket = matches!((instance.placed.engine()?, &share.kind), (ServiceEngine::Seaweedfs | ServiceEngine::Rustfs, ShareKind::Bucket(_)));
            let bucket = is_bucket.then(|| Data::Bucket { owner: share.owner.clone(), instance: instance.name().clone(), name: share.object().to_owned(), writable: !share.is_read() });
            let data = Database::of(instance, share).map(Data::Database).or(bucket)?;
            Some(Declared { data, owner: share.owner.clone(), share: Some((instance, share)) })
        })
    });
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
            (Data::Database(Database { instance, name }), Some((_, share))) if name == Database::KEY_VALUE => Data::Keys { instance, namespace: share.object().to_owned() },
            (data, _) => data,
        };
        let omission = omissions.remove(&owner);
        (owner.clone(), Resource { owner, data, omission })
    });
    resources.collect()
}

pub(super) fn owns_archive(state: &Snapshot, owner: &Address) -> bool {
    let archive = state.archive_owners.get(owner).unwrap_or(owner);
    !state.volumes.archive_excluded(owner) && state.archive_owners.iter().all(|(current, original)| current == owner || original != archive)
}

pub(super) fn covered(state: &Snapshot, owner: &Address) -> bool {
    owns_archive(state, owner) && (owner.kind() != Kind::Volume || state.services.instances.values().filter_map(|held| held.volume.as_deref()).all(|volume| state.volumes.owner(volume) != Some(owner)))
}

pub(super) fn archived_subject(state: &Snapshot, owner: &Address) -> Subject {
    let owner = state.archive_owners.get(owner).unwrap_or(owner);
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
                    let (is_versioned, archiving) = (snapshot.is_versioned(), snapshot.archive(file.reopen()?, target.bound));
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
            Self::Volume { docker, project, observed, .. } => {
                let captured = Timestamp::now();
                docker.archive_volume(project, observed, file.reopen()?).await?;
                taken(captured);
                (captured, Contents::Volume)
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
    let copying = server.snapshot(login, async |dataset, snapshot| {
        taken(dataset.captured);
        snapshot.write(output).await?;
        Ok::<_, DeploymentError>(dataset)
    });
    copying.await
}

pub(super) fn bucket_error(source: BucketError) -> DeploymentError {
    match source {
        BucketError::Transfer(source) => source.into(),
        BucketError::Unsupported(_) => refused("bucket transfer", source),
        BucketError::Changed(_) | BucketError::Concurrent(_) | BucketError::Plan =>
            refused("bucket transfer", format_args!("{source}. Pause writers and retry. For a restore, review the remaining changes before applying them")),
        source => std::io::Error::other(source).into(),
    }
}
