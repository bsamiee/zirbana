use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, Read};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, copy};
use tokio::task::spawn_blocking;
use zirbana::app::process::Lifecycle;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, RecordedName};
use zirbana::resource::bucket::Bucket;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::{Kv, Request};
use zirbana_backup::{Archive, Subject};
use zirbana_docker::ProjectClient;
use zirbana_object_storage::BucketArchive;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_postgres::backup;
use zirbana_registry::{PinnedImage, RegistryError};
use zirbana_valkey::Server;
use zirbana_valkey::container::Dataset;
use zirbana_volumes::{Summary, VersionId};

use super::{Exclusion, ExclusionReason};
use crate::DeploymentError;
use crate::containers::volumes::claims::ClaimedVolume;
use crate::containers::volumes::{Directory, RecordedVolume};
use crate::host::paths::EngineHome;
use crate::operator::{Context, Operator};
use crate::services::{ServiceTarget, object_storage, valkey};
use crate::state::volumes::VolumeEntry;
use crate::state::work::continuity::{Data, Database, Omission, Resource, Selector};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Declared<'placed, P> {
    pub(crate) data: Data,
    pub(crate) owner: Address,
    pub(super) share: Option<(&'placed Instance<P>, &'placed Share)>,
}

impl<P> Declared<'_, P> {
    pub(super) fn is_read(&self) -> bool { self.share.is_some_and(|(_, share)| share.is_read()) }

    pub(super) fn exclusion(&self, state: &Snapshot, environment: &Name) -> Option<Exclusion> {
        let Self { data, owner, .. } = self;
        let reason = data.outside(state)?;
        let instance = data.instance().or_else(|| data.machine(state).ok()).unwrap_or(environment);
        Some(Exclusion { resource: owner.clone(), instance: instance.clone(), reason })
    }
}

pub(crate) enum Opened<'opened> {
    Postgres { target: ServiceTarget<'opened>, name: &'opened str },
    Server(ServiceTarget<'opened>),
    KeyValue { target: ServiceTarget<'opened>, state: &'opened Snapshot },
    Keys { target: ServiceTarget<'opened>, namespace: &'opened str },
    Bucket { target: ServiceTarget<'opened>, name: &'opened str },
    Volume { docker: &'opened ProjectClient, observed: Box<bollard::models::Volume>, subpath: Option<String>, disk: Option<Box<Directory>> },
    Claim(Box<ClaimedVolume>),
}

impl Opened<'_> {
    pub(crate) async fn capture(&self, omits: impl Fn(&[u8]) -> bool, taken: impl FnOnce(Timestamp)) -> Result<Captured, DeploymentError> {
        let file = NamedTempFile::new()?;
        let mut output = File::from_std(file.reopen()?);
        let (at, contents) = match self {
            Self::Postgres { target, name } => {
                let snapshot = Box::pin(target.postgres()?.dump(name, &mut output, taken)).await?;
                (snapshot.captured, Contents::Postgres(snapshot))
            }
            Self::Server(target) => return Err(DeploymentError::refused(target.stored.name, "is archived as a whole by its continuous archive alone")),
            Self::KeyValue { target, .. } => {
                let dataset = dataset(*target, &mut output, taken).await?;
                (dataset.captured, Contents::KeyValue(dataset))
            }
            Self::Keys { target, namespace } => {
                let whole = NamedTempFile::new()?;
                let dataset = dataset(*target, &mut File::from_std(whole.reopen()?), taken).await?;
                let image = target.docker.image_of(&target.container()).await?.id.to_string();
                let exporting = async |server: Server| Ok::<_, DeploymentError>(server.export_keys(namespace, omits, &mut output).await?);
                dataset.with_server(target.docker, &image, File::from_std(whole.reopen()?), exporting).await?;
                (dataset.captured, Contents::Keys)
            }
            Self::Bucket { target, name } => {
                let archiving = object_storage::connected(*target, async |server| {
                    let captured = Timestamp::now();
                    let snapshot = server.storage().snapshot_bucket(name, omits).await?;
                    let (is_versioned, archiving) = (snapshot.is_versioned(), snapshot.capture(file.reopen()?));
                    let archive = if is_versioned {
                        taken(captured);
                        archiving.await
                    } else {
                        archiving.await.inspect(|_| taken(captured))
                    };
                    Ok((captured, Contents::Bucket(archive?)))
                });
                archiving.await?
            }
            Self::Volume { docker, observed, subpath, .. } => {
                let (captured, archive) = (Timestamp::now(), File::from_std(file.reopen()?));
                docker.with_volume(observed, subpath.as_deref(), async |mounted| mounted.archive(archive).await).await?;
                taken(captured);
                (captured, Contents::Volume(summary(file.reopen()?).await?))
            }
            Self::Claim(volume) => {
                let captured = Timestamp::now();
                volume.opened(async |files| Ok(copy(&mut files.read(None).await?, &mut output).await?)).await?;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Contents {
    Postgres(backup::Snapshot),
    KeyValue(Dataset),
    Keys,
    Bucket(BucketArchive),
    Volume(Summary),
}

impl Contents {
    pub(crate) const fn version(&self) -> Option<VersionId> { if let Self::Volume(Summary { id, .. }) = self { Some(*id) } else { None } }

    pub(super) fn image(&self) -> Option<Result<PinnedImage, RegistryError>> {
        let (Self::Postgres(backup::Snapshot { image, .. }) | Self::KeyValue(Dataset { image, .. })) = self else { return None };
        Some(image.parse())
    }

    pub(super) fn is_from(&self, engine: ServiceEngine) -> bool {
        match self {
            Self::Postgres(_) => engine == ServiceEngine::Postgres,
            Self::KeyValue(dataset) => engine == ServiceEngine::KeyValue(dataset.engine),
            Self::Keys | Self::Bucket(_) | Self::Volume(_) => true,
        }
    }

    pub(super) fn of(archive: &Archive, data: &Data) -> Result<Self, DeploymentError> {
        let contents: Self = archive.read_description()?;
        let is_same = match (&contents, data) {
            (Self::Postgres(snapshot), Data::Database(database)) => snapshot.database == database.name,
            (Self::KeyValue(_), Data::KeyValue(_)) | (Self::Keys, Data::Keys { .. }) | (Self::Bucket(_), Data::Bucket { .. }) | (Self::Volume(_), Data::Volume(_)) => true,
            (Self::Postgres(_) | Self::KeyValue(_) | Self::Keys | Self::Bucket(_) | Self::Volume(_), _) => false,
        };
        is_same.then_some(contents).ok_or_else(|| DeploymentError::refused(data, "the archive holds another kind of data or another database"))
    }
}

#[derive(Debug)]
pub(crate) struct Captured {
    pub(crate) at: Timestamp,
    pub(crate) contents: Contents,
    pub(crate) file: NamedTempFile,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SOURCES]

impl Database {
    const KEY_VALUE: &str = "0";

    pub(crate) fn key_value(instance: RecordedName) -> Self { Self { instance, name: Self::KEY_VALUE.to_owned() } }

    pub(super) fn subject(&self) -> Subject { Subject { service: self.instance.to_string(), name: self.name.clone() } }
    pub(super) fn unmanaged(&self) -> DeploymentError { DeploymentError::refused(self, "is no PostgreSQL database or key-value store on a machine of the environment") }
}

impl From<Database> for Data {
    fn from(database: Database) -> Self { if database.name == Database::KEY_VALUE { Self::KeyValue(database.instance) } else { Self::Database(database) } }
}

impl Data {
    pub(super) fn of(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Self> {
        let (server, name) = (instance.name().clone().into(), share.object().to_owned());
        match (instance.hosting.engine()?, &share.kind) {
            (ServiceEngine::Postgres, ShareKind::Database { .. }) => Some(Self::Database(Database { instance: server, name })),
            (ServiceEngine::KeyValue(_), ShareKind::Prefix) if instance.category == ServiceKind::Resource(ResourceKind::Kv) => Some(Self::KeyValue(server)),
            (ServiceEngine::ObjectStorage(_), ShareKind::Bucket(_)) => Some(Self::Bucket { owner: share.owner.clone(), instance: server, name, writable: !share.is_read() }),
            _ => None,
        }
    }

    pub(super) fn copied(instance: &Instance<impl ServicePlacement>, share: &Share) -> Option<Self> {
        match (Self::of(instance, share), &share.kind) {
            (Some(Self::KeyValue(instance)), _) => Some(Self::Keys { instance, namespace: share.object().to_owned() }),
            (None, ShareKind::Database { .. }) => Some(Self::Database(Database { instance: instance.name().clone().into(), name: share.object().to_owned() })),
            (data, _) => data,
        }
    }

    pub(crate) const fn database(&self) -> Option<&Database> { if let Self::Database(database) = self { Some(database) } else { None } }

    pub(crate) const fn owner(&self) -> Option<&Address> {
        match self {
            Self::Database(_) | Self::KeyValue(_) | Self::Keys { .. } | Self::Server(_) => None,
            Self::Bucket { owner, .. } | Self::Volume(owner) => Some(owner),
        }
    }

    pub(crate) const fn instance(&self) -> Option<&Name> {
        match self {
            Self::Database(Database { instance, .. }) | Self::KeyValue(instance) | Self::Keys { instance, .. } | Self::Bucket { instance, .. } | Self::Server(instance) => Some(&instance.0),
            Self::Volume(_) => None,
        }
    }

    pub(crate) fn object(&self) -> Option<(&Name, &str)> {
        match self {
            Self::Database(Database { instance, name }) | Self::Keys { instance, namespace: name } | Self::Bucket { instance, name, .. } => Some((instance, name)),
            Self::KeyValue(_) | Self::Volume(_) | Self::Server(_) => None,
        }
    }

    pub(crate) fn version(&self, state: &Snapshot) -> Option<VersionId> { Some(self.volume(state)?.published()?.version) }
    pub(crate) fn subject(&self, state: &Snapshot) -> Subject { Selector::from(self).subject(state) }
    pub(crate) fn excluded(&self, state: &Snapshot) -> Option<ExclusionReason> { exclusion(state, self.owner()?) }
    pub(crate) fn covered(&self, state: &Snapshot) -> bool { self.excluded(state).is_none() }

    pub(super) const fn is_postgres(&self) -> bool { matches!(self, Self::Database(_) | Self::Server(_)) }
    pub(super) fn holds(&self, database: &Database) -> bool { self.database() == Some(database) || matches!(self, Self::Server(instance) if database.instance == *instance) }

    pub(super) fn server(&self, state: &Snapshot) -> Option<Address> { self.instance().map(|instance| state.services.address(instance)) }
    pub(super) fn outside(&self, state: &Snapshot) -> Option<ExclusionReason> { self.excluded(state).or_else(|| self.is_awaited(state).then_some(ExclusionReason::Awaited)) }

    pub(super) fn is_awaited(&self, state: &Snapshot) -> bool {
        let is_read = matches!(self, Self::Bucket { writable: false, .. });
        state.awaited_archives().any(|(awaited, _)| Selector::from(awaited) == Selector::from(self) || is_read && awaited.object() == self.object())
    }

    pub(super) fn volume<'state>(&self, state: &'state Snapshot) -> Option<VolumeEntry<'state>> {
        match self {
            Self::Volume(owner) => state.volumes.at(owner),
            Self::Database(_) | Self::KeyValue(_) | Self::Keys { .. } | Self::Bucket { .. } | Self::Server(_) => None,
        }
    }

    pub(super) fn shared<'state>(&self, state: &'state Snapshot) -> Option<&'state Id<{ Kind::Volume }>> {
        self.volume(state).filter(|volume| volume.shared_filesystem().is_some() || volume.claim().is_some())?.id()
    }

    pub(super) fn target(&self, state: &Snapshot) -> Result<ComputeTarget, DeploymentError> {
        match self.volume(state).and_then(|volume| volume.claim()) {
            Some((cluster, _)) => Ok(cluster.clone().into()),
            None => Ok(Id::<{ Kind::Machine }>::from(self.machine(state)?.clone()).into()),
        }
    }

    pub(super) fn machine<'state>(&self, state: &'state Snapshot) -> Result<&'state Name, DeploymentError> {
        let volume = self.volume(state);
        let machine = match self.instance() {
            Some(instance) => state.writer(instance)?.machine.map(Id::name),
            None => volume.and_then(|volume| volume.machine().or_else(|| volume.machines().find(|machine| !state.target(*machine).is_down()))),
        };
        machine.ok_or_else(|| match volume {
            Some(volume) => DeploymentError::refused(self, format_args!("is recorded as {volume}, and no machine in service has files of it that an archive could hold")),
            None => DeploymentError::refused(self, "has no recorded machine. Apply its current placement first"),
        })
    }

    pub(crate) async fn open<'opened>(
        &'opened self,
        docker: &'opened ProjectClient,
        home: EngineHome<'_>,
        state: &'opened Snapshot,
        recorded: Option<&RecordedVolume>,
    ) -> Result<Opened<'opened>, DeploymentError> {
        self.require_covered(state)?;
        let server = |instance: &'opened Name| Ok::<_, DeploymentError>(ServiceTarget { docker, stored: state.writer(instance)? });
        let running = |instance: &'opened Name, is_expected: fn(ServiceEngine) -> bool| {
            let target = server(instance)?;
            let engine = target.stored.ownership()?.engine;
            is_expected(engine).ok_or_else(|| DeploymentError::refused(self, format_args!("its server runs {engine}. Apply the definition first")))?;
            Ok::<_, DeploymentError>(target)
        };
        match self {
            Self::Database(Database { instance, name }) => Ok(Opened::Postgres { target: running(instance, |engine| engine == ServiceEngine::Postgres)?, name }),
            Self::Server(instance) => Ok(Opened::Server(running(instance, |engine| engine == ServiceEngine::Postgres)?)),
            Self::KeyValue(instance) => Ok(Opened::KeyValue { target: running(instance, |engine| matches!(engine, ServiceEngine::KeyValue(_)))?, state }),
            Self::Keys { instance, namespace } => Ok(Opened::Keys { target: server(instance)?, namespace }),
            Self::Bucket { instance, name, .. } => Ok(Opened::Bucket { target: server(instance)?, name }),
            Self::Volume(owner) => {
                let present = if recorded.is_none() { self.volume(state).map(|volume| RecordedVolume::of(state, volume, None)).transpose()? } else { None };
                let volume = recorded.or(present.as_ref()).ok_or_else(|| DeploymentError::refused(owner, "apply its volume before using its archives"))?;
                let observed = volume.observe(docker, home).await?.ok_or_else(|| DeploymentError::refused(owner, "its retained volume is missing"))?;
                let source = volume.entry().source();
                (!source.read_only)
                    .ok_or_else(|| DeploymentError::refused(owner, "holds versions, which never change. `zirbana volume publish` with `archive:UUID` brings the one of an archive back"))?;
                let disk = volume.on_disk().cloned().map(Box::new);
                Ok(Opened::Volume { docker, observed: Box::new(observed), subpath: source.subpath, disk })
            }
        }
    }

    pub(super) async fn docker(&self, context: &Context<'_>, state: &Snapshot) -> Result<ProjectClient, DeploymentError> {
        context.docker((!context.environment.is_local()).then(|| self.machine(state)).transpose()?, state).await
    }

    pub(super) fn require_covered(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        self.excluded(state).map_or(Ok(()), |reason| Err(DeploymentError::refused(self, format_args!("is outside the coverage of archives ({reason})"))))
    }

    pub(super) async fn open_placed<'opened>(
        &'opened self,
        operator: &Operator<'_>,
        state: &'opened Snapshot,
        claim: Option<&Claim>,
        docker: impl AsyncFnOnce() -> Result<&'opened ProjectClient, DeploymentError>,
    ) -> Result<Opened<'opened>, DeploymentError> {
        self.require_covered(state)?;
        if let Some(id) = self.volume(state).and_then(VolumeEntry::id)
            && let Some(volume) = operator.claimed_volume(state, id, claim).await?
        {
            return Ok(Opened::Claim(Box::new(volume)));
        }
        self.open(docker().await?, operator.home(), state, None).await
    }
}

impl Omission {
    pub(super) fn of(request: &Request) -> Option<Self> {
        match request {
            Request::Postgres(Postgres { copies, .. }) => Some(Self::Tables(copies.as_ref()?.omit.clone())),
            Request::Kv(Kv { copies, .. }) | Request::Bucket(Bucket { copies, .. }) => copies.clone().map(Self::Names),
            _ => None,
        }
    }

    pub(crate) fn omits(&self, name: &[u8]) -> bool { matches!(self, Self::Names(copies) if copies.omits(name)) }

    pub(super) fn tables(&self) -> BTreeSet<String> { if let Self::Tables(patterns) = self { patterns.iter().map(ToString::to_string).collect() } else { BTreeSet::new() } }
}

impl Context<'_> {
    pub(crate) fn copied_resources<'placed, P: ServicePlacement + 'placed>(
        &self,
        instances: impl IntoIterator<Item = &'placed Instance<P>, IntoIter: Clone>,
        volumes: impl IntoIterator<Item = Address>,
    ) -> BTreeMap<Address, Resource> {
        let omissions = self.document.apps.iter().flat_map(|app| app.resources.iter().filter_map(move |(key, request)| Some((app.address(key)?, Omission::of(request)?))));
        let mut omissions = omissions.collect::<BTreeMap<_, _>>();
        let writable = declared(instances, volumes).filter(|source| !source.is_read());
        let resources = writable.map(|Declared { data, owner, share }| {
            let data = share.and_then(|(instance, share)| Data::copied(instance, share)).unwrap_or(data);
            let omission = omissions.remove(&owner);
            (owner.clone(), Resource { owner, data, omission, .. })
        });
        resources.collect()
    }
}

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

pub(super) fn sources<'placed, P: 'placed>(declared: impl IntoIterator<Item = Declared<'placed, P>>) -> BTreeMap<Data, BTreeSet<Address>> {
    zirbana::errors::grouped(declared.into_iter().map(|Declared { data, owner, .. }| (data, [owner])))
}

// --- [EXCLUSIONS]

pub(super) fn archive_owner<'state>(state: &'state Snapshot, owner: &'state Address) -> &'state Address { state.archive_owners.get(owner).map_or(owner, |original| &original.0) }

pub(super) fn owns_archive(state: &Snapshot, owner: &Address) -> bool {
    let archive = archive_owner(state, owner);
    state.volumes.at(owner).is_none_or(|volume| volume.archive.is_some()) && state.archive_owners.iter().all(|(current, original)| current == owner || original.0 != *archive)
}

pub(super) fn exclusion(state: &Snapshot, owner: &Address) -> Option<ExclusionReason> {
    match state.volumes.at(owner) {
        _ if !owns_archive(state, owner) => Some(ExclusionReason::Occupied),
        Some(volume) if state.services.occupants(volume.name()).next().is_some() => Some(ExclusionReason::RetainedService),
        Some(volume) if volume.awaits_version() => Some(ExclusionReason::Unpublished),
        Some(_) | None => None,
    }
}

// --- [CAPTURE]

pub(super) async fn summary(archive: impl Read + Send + 'static) -> Result<Summary, DeploymentError> {
    let reading = spawn_blocking(move || {
        let mut archive = BufReader::new(archive);
        let summary = Summary::read(&mut archive)?;
        io::copy(&mut archive, &mut io::sink()).map(|_| summary)
    });
    Ok(reading.await.map_err(io::Error::from)??)
}

async fn dataset(target: ServiceTarget<'_>, output: &mut File, taken: impl FnOnce(Timestamp)) -> Result<Dataset, DeploymentError> {
    let (server, login) = (valkey::server(target)?, target.stored.administrator()?);
    let container = server.container();
    let copying = container.capture(login.into(), Lifecycle::START_TIMEOUT.into(), async |dataset, snapshot| {
        taken(dataset.captured);
        snapshot.write(output).await?;
        Ok::<_, DeploymentError>(dataset)
    });
    copying.await
}
