use core::{future::ready, num::NonZero};

use async_trait::async_trait;
use bytesize::GIB;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use google_cloud_filestore_v1::client::CloudFilestoreManager;
use google_cloud_filestore_v1::model::{self, CreateInstanceRequest, CreateSnapshotRequest, DeleteInstanceRequest, DeleteSnapshotRequest, FileShareConfig, Instance, NetworkConfig};
use google_cloud_filestore_v1::model::{UpdateInstanceRequest, UpdateSnapshotRequest, instance, network_config, snapshot};
use google_cloud_gax::paginator::Paginator;
use google_cloud_wkt::FieldMask;
use jiff::Timestamp;
use url::Host;
use uuid::Uuid;
use zirbana_accounts::google::{Mutation, Project, items, optional};
use zirbana_accounts::{
    Condition, Discovery, Guarantees, Idempotency, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Scope, Submission, Supplier,
};

use super::{Capabilities, ConnectMode, Connection, Files, MountTarget, MountTargets, Redundancy, Request, Setting, SettingName, SharedFilesystem, Snapshot, Tls};
use crate::export::{Export, Locality, Network, Transport, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Google;

const SHARE: &str = "share";

const CAPABILITIES: Capabilities = Capabilities {
    mount_targets: MountTargets::Included,
    needed: &[SettingName::Capacity, SettingName::Network],
    fixed: &[SettingName::Redundancy, SettingName::Tier, SettingName::Network],
    changeable: &[SettingName::Capacity, SettingName::Iops],
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FilestoreInstance(Instance);

#[derive(Debug, Clone)]
pub struct FilestoreSnapshot(model::Snapshot);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILESYSTEMS]

#[async_trait]
impl Natives<FilestoreInstance> for Project {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<FilestoreInstance, ProviderError>> { instances(self).map_ok(FilestoreInstance).boxed() }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<FilestoreInstance>, ProviderError> {
        let native = if id.contains('/') {
            let client = self.client.open(CloudFilestoreManager::builder()).await?;
            optional(client.get_instance().set_name(id).send().await, "read the Filestore instance")?
        } else {
            let named = instances(self).try_filter(|native| ready(native.name.rsplit('/').next() == Some(id)));
            PROVIDER.unique(id, named.try_collect::<Vec<_>>().await?)?
        };
        Ok(native.map(FilestoreInstance))
    }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { DeleteInstanceRequest::new().set_name(&found.identity.id).submit(self).await }
}

#[async_trait]
impl Kind<Project> for SharedFilesystem {
    type Native = FilestoreInstance;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { CAPABILITIES }

    fn observe(_: &Project, FilestoreInstance(native): FilestoreInstance, (): &()) -> Result<Observation<Self>, ProviderError> {
        let location = location_of(&native.name).ok_or_else(|| ProviderError::incomplete(PROVIDER, &native.name))?;
        let share = native.file_shares.into_iter().next();
        let (network, address) = native.networks.into_iter().next().map_or_default(|config| (Some(config.network), config.ip_addresses.into_iter().next()));
        let capacity = share.as_ref().and_then(|share| NonZero::new(u64::try_from(share.capacity_gb).ok()?.checked_mul(GIB)?));
        let iops = native.performance_config.and_then(|config| NonZero::new(config.fixed_iops()?.max_iops.try_into().ok()?));
        let host = address.and_then(|address| Host::parse(&address).ok()).filter(|_| native.protocol == instance::FileProtocol::NfsV41);
        let export = host.zip(share).map(|(host, share)| Export {
            host,
            path: format!("/{}", share.name),
            version: Version::V4_1,
            locality: Locality { zone: location.zone.clone(), .. },
            transport: Transport::Plain { network: Network::Supplier },
            ..
        });
        let observed = Self {
            redundancy: Some(if location.zone.is_some() { Redundancy::Zonal } else { Redundancy::Regional }),
            tier: native.tier.name().map(str::to_owned),
            network,
            capacity,
            iops,
            tls: Tls::Unsupported,
            export,
            created_at: native.create_time.and_then(timestamp),
            ..
        };
        let condition = match native.state {
            instance::State::Ready => Condition::Ready,
            instance::State::Deleting => Condition::Leaving,
            instance::State::Error | instance::State::Suspended if native.status_message.is_empty() => Condition::Failed(format!("the Filestore instance is {}", native.state)),
            instance::State::Error | instance::State::Suspended => Condition::Failed(native.status_message),
            _ => Condition::Pending,
        };
        let immutable = identity(&native.name, native.create_time);
        let revision = Some(native.etag).filter(|etag| !etag.is_empty());
        Ok(Observation { location, revision, ..Observation::new(native.name, immutable, Owner::among(&native.labels), condition, observed) })
    }

    fn check(_: &Project, request: &Request<'_>) -> Result<(), ProviderError> { request.check(PROVIDER, CAPABILITIES) }

    fn id(project: &Project, request: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        Ok(Some(format!("{}/instances/{}", parent(project, request.redundancy)?, instance_id(owner))))
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (parent, id) = (parent(project, request.redundancy)?, instance_id(owner));
        let network = request.connection.map(|Connection { network, mode, range }| {
            let mode = match mode {
                ConnectMode::DirectPeering => network_config::ConnectMode::DirectPeering,
                ConnectMode::PrivateServiceAccess => network_config::ConnectMode::PrivateServiceAccess,
            };
            NetworkConfig::new().set_network(network).set_modes([network_config::AddressMode::ModeIpv4]).set_connect_mode(mode).set_reserved_ip_range(range.unwrap_or_default())
        });
        let capacity = request.capacity.map(|capacity| PROVIDER.gibibytes::<i64>(capacity)).transpose()?;
        let native = Instance::new()
            .set_tier(tier_of(request.redundancy, request.tier))
            .set_protocol(instance::FileProtocol::NfsV41)
            .set_labels([(Owner::KEY, owner.to_string())])
            .set_file_shares([capacity.into_iter().fold(FileShareConfig::new().set_name(SHARE), FileShareConfig::set_capacity_gb)])
            .set_networks(network)
            .set_or_clear_performance_config(request.iops.map(performance));
        let operation = CreateInstanceRequest::new().set_parent(&parent).set_instance_id(&id).set_instance(native).submit(project).await?;
        Ok(Submission::new(format!("{parent}/instances/{id}"), operation))
    }

    async fn mark(project: &Project, filesystem: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        let FilestoreInstance(native) = Self::current(project, filesystem).await?;
        let labels = native.labels.into_iter().chain([(Owner::KEY.to_owned(), owner.to_string())]);
        update(project, Instance::new().set_name(native.name).set_etag(native.etag).set_labels(labels), ["labels"]).await
    }

    async fn apply(project: &Project, filesystem: &Observation<Self>, desired: &Request<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let changes = filesystem.observed.changes(*desired, CAPABILITIES).collect::<Vec<_>>();
        let capacity = changes.iter().find_map(|(change, _)| if let Setting::Capacity(bytes) = change { Some(PROVIDER.gibibytes::<i64>(*bytes)) } else { None }).transpose()?;
        let iops = changes.iter().find_map(|(change, _)| if let Setting::Iops(iops) = change { Some(performance(*iops)) } else { None });
        let FilestoreInstance(native) = Self::current(project, filesystem).await?;
        let fields = [capacity.map(|_| "file_shares"), iops.as_ref().map(|_| "performance_config")];
        let shares = native.file_shares.into_iter().map(|share| capacity.into_iter().fold(share, FileShareConfig::set_capacity_gb));
        let changed = Instance::new().set_name(native.name).set_etag(native.etag).set_file_shares(shares).set_or_clear_performance_config(iops);
        update(project, changed, fields.into_iter().flatten()).await
    }
}

fn instance_id(owner: Uuid) -> String { Owner::name("filesystem", owner) }

pub(crate) fn tier_of(redundancy: Redundancy, declared: Option<&str>) -> instance::Tier {
    let usual = match redundancy {
        Redundancy::Regional => instance::Tier::Regional,
        Redundancy::Zonal => instance::Tier::Zonal,
    };
    declared.map_or(usual, instance::Tier::from)
}

fn parent(project: &Project, redundancy: Redundancy) -> Result<String, ProviderError> {
    let location = match redundancy {
        Redundancy::Regional => project.region()?,
        Redundancy::Zonal => project.location.zone.as_deref().ok_or_else(|| PROVIDER.refuse("a zonal Filestore instance", "it needs a zone"))?,
    };
    Ok(format!("projects/{}/locations/{location}", project.id))
}

fn performance(iops: NonZero<u32>) -> instance::PerformanceConfig { instance::PerformanceConfig::new().set_fixed_iops(instance::FixedIOPS::new().set_max_iops(iops.get())) }

fn instances(project: &Project) -> BoxStream<'_, Result<Instance, ProviderError>> {
    const LISTING: &str = "list the Filestore instances";
    let rows = async move {
        let client = project.client.open(CloudFilestoreManager::builder()).await?;
        let pages = client.list_instances().set_parent(format!("projects/{}/locations/-", project.id)).by_page();
        let pages = stream::unfold(pages, async |mut pages| pages.next().await.map(|page| (page, pages)));
        let rows = pages.map_err(ProviderError::sdk(PROVIDER, LISTING)).map_ok(|page| {
            let unread = page.unreachable.into_iter().map(|location| Err(ProviderError::unread(location)(ProviderError::sdk(PROVIDER, LISTING)("the location gave no answer"))));
            stream::iter(page.instances.into_iter().map(Ok).chain(unread))
        });
        Ok::<_, ProviderError>(rows.try_flatten())
    };
    rows.try_flatten_stream().boxed()
}

async fn update(project: &Project, native: Instance, fields: impl IntoIterator<Item = &'static str> + Send) -> Result<Operation, ProviderError> {
    UpdateInstanceRequest::new().set_update_mask(FieldMask::default().set_paths(fields)).set_instance(native).submit(project).await
}

fn location_of(name: &str) -> Option<Location> {
    let location = name.split('/').nth(3)?;
    let zoned = location.rsplit_once('-').filter(|(_, zone)| zone.len() == 1);
    Some(zoned.map_or_else(|| Location { region: Some(location.to_owned()), zone: None }, |(region, _)| Location { region: Some(region.to_owned()), zone: Some(location.to_owned()) }))
}

fn identity(name: &str, created: Option<google_cloud_wkt::Timestamp>) -> String { created.map_or_else(|| name.to_owned(), |at| format!("{name}@{}.{:09}", at.seconds(), at.nanos())) }

fn timestamp(at: google_cloud_wkt::Timestamp) -> Option<Timestamp> { Timestamp::new(at.seconds(), at.nanos()).ok() }

// --- [MOUNT_TARGETS]

#[async_trait]
impl Supplier<MountTarget> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, MountTarget> { stream::empty().boxed() }
}

impl Files for Project {}

// --- [SNAPSHOTS]

#[async_trait]
impl Natives<FilestoreSnapshot> for Project {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<FilestoreSnapshot, ProviderError>> {
        let mountable = instances(self).try_filter(|native| ready(native.protocol == instance::FileProtocol::NfsV41));
        mountable.map_ok(|native| snapshots(self, native.name)).try_flatten().map_ok(FilestoreSnapshot).boxed()
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<FilestoreSnapshot>, ProviderError> {
        let client = self.client.open(CloudFilestoreManager::builder()).await?;
        Ok(optional(client.get_snapshot().set_name(id).send().await, "read the Filestore snapshot")?.map(FilestoreSnapshot))
    }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { DeleteSnapshotRequest::new().set_name(&found.identity.id).submit(self).await }
}

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = FilestoreSnapshot;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn observe(_: &Project, FilestoreSnapshot(native): FilestoreSnapshot, (): &()) -> Result<Observation<Self>, ProviderError> {
        let missing = || ProviderError::incomplete(PROVIDER, &native.name);
        let (filesystem, id) = native.name.split_once("/snapshots/").ok_or_else(missing)?;
        let observed =
            Self { filesystem: filesystem.to_owned(), path: format!(".snapshot/{id}"), bytes: native.filesystem_used_bytes.try_into().ok(), created_at: native.create_time.and_then(timestamp) };
        let condition = match native.state {
            snapshot::State::Ready => Condition::Ready,
            snapshot::State::Deleting => Condition::Leaving,
            _ => Condition::Pending,
        };
        let (location, immutable) = (location_of(&native.name).ok_or_else(missing)?, identity(&native.name, native.create_time));
        Ok(Observation { location, ..Observation::new(&native.name, immutable, Owner::among(&native.labels), condition, observed) })
    }

    fn id(_: &Project, filesystem: &&Observation<SharedFilesystem>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        Ok(Some(format!("{}/snapshots/{}", filesystem.identity.id, snapshot_id(owner))))
    }

    async fn create(project: &Project, filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (parent, id) = (&filesystem.identity.id, snapshot_id(owner));
        let native = model::Snapshot::new().set_labels([(Owner::KEY, owner.to_string())]);
        let operation = CreateSnapshotRequest::new().set_parent(parent).set_snapshot_id(&id).set_snapshot(native).submit(project).await?;
        Ok(Submission::new(format!("{parent}/snapshots/{id}"), operation))
    }

    async fn mark(project: &Project, snapshot: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        let FilestoreSnapshot(native) = Self::current(project, snapshot).await?;
        let labels = native.labels.into_iter().chain([(Owner::KEY.to_owned(), owner.to_string())]);
        let native = model::Snapshot::new().set_name(native.name).set_labels(labels);
        UpdateSnapshotRequest::new().set_update_mask(FieldMask::default().set_paths(["labels"])).set_snapshot(native).submit(project).await
    }
}

fn snapshot_id(owner: Uuid) -> String { Owner::name("snapshot", owner) }

fn snapshots(project: &Project, parent: String) -> BoxStream<'_, Result<model::Snapshot, ProviderError>> {
    let rows = async move {
        let client = project.client.open(CloudFilestoreManager::builder()).await?;
        Ok::<_, ProviderError>(items(client.list_snapshots().set_parent(parent).by_item()))
    };
    rows.try_flatten_stream().boxed()
}
