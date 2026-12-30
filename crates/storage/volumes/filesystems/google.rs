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
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Location, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, Supplier};

use super::{Capabilities, Connection, Files, MountTarget, MountTargets, Redundancy, Request, Service, SharedFilesystem, Snapshot, State, Tls, allocated, foreign_service};
use crate::export::{Export, Locality, Network, Transport, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Google;

const SHARE: &str = "share";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILESYSTEMS]

#[async_trait]
impl Supplier<SharedFilesystem> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn capabilities(&self) -> Capabilities { Capabilities { mount_targets: MountTargets::Included, requires_tls: false, .. } }

    fn list(&self) -> Discovery<'_, SharedFilesystem> { instances(self).map(|native| observe_instance(native?)).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<SharedFilesystem>>, ProviderError> {
        match lookup {
            Lookup::Id(name) if name.contains('/') => read_instance(self, name).await?.map(observe_instance).transpose(),
            Lookup::Id(id) => {
                let named = instances(self).try_filter(|native| ready(native.name.rsplit('/').next() == Some(id))).try_collect::<Vec<_>>().await?;
                PROVIDER.unique(id, named)?.map(observe_instance).transpose()
            }
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn find_order(&self, request: &Request<'_>, owner: Uuid) -> Result<Option<Observation<SharedFilesystem>>, ProviderError> {
        self.find(Lookup::Id(&format!("{}/instances/{}", parent(self, request.redundancy)?, instance_id(owner)))).await
    }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Service::Filestore { capacity, iops, tier, network, connection, range } = request.service else { return Err(foreign_service(PROVIDER)) };
        let (parent, id) = (parent(self, request.redundancy)?, instance_id(owner));
        let mode = match connection {
            Connection::DirectPeering => network_config::ConnectMode::DirectPeering,
            Connection::PrivateServiceAccess => network_config::ConnectMode::PrivateServiceAccess,
        };
        let network = NetworkConfig::new().set_network(network).set_modes([network_config::AddressMode::ModeIpv4]).set_connect_mode(mode).set_reserved_ip_range(range.unwrap_or_default());
        let native = Instance::new()
            .set_tier(tier_of(request.redundancy, tier))
            .set_protocol(instance::FileProtocol::NfsV41)
            .set_labels([(Owner::KEY, owner.to_string())])
            .set_file_shares([FileShareConfig::new().set_name(SHARE).set_capacity_gb(PROVIDER.gibibytes::<i64>(capacity)?)])
            .set_networks([network])
            .set_or_clear_performance_config(iops.map(performance));
        let operation = CreateInstanceRequest::new().set_parent(&parent).set_instance_id(&id).set_instance(native).submit(self).await?;
        Ok(Submission::new(format!("{parent}/instances/{id}"), operation))
    }

    async fn mark(&self, filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let native = current_instance(self, filesystem).await?;
        let labels = native.labels.into_iter().chain([(Owner::KEY.to_owned(), owner.to_string())]);
        update(self, Instance::new().set_name(native.name).set_etag(native.etag).set_labels(labels), ["labels"]).await
    }

    async fn apply(&self, filesystem: &Observation<SharedFilesystem>, desired: &Request<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Service::Filestore { capacity, iops, .. } = desired.service else { return Err(foreign_service(PROVIDER)) };
        let capacity = Some(allocated(capacity)).filter(|capacity| filesystem.observed.capacity != Some(*capacity)).map(|capacity| PROVIDER.gibibytes::<i64>(capacity)).transpose()?;
        let iops = iops.filter(|iops| filesystem.observed.iops != Some(*iops));
        let native = current_instance(self, filesystem).await?;
        let fields = [capacity.map(|_| "file_shares"), iops.map(|_| "performance_config")];
        let shares = native.file_shares.into_iter().map(|share| capacity.into_iter().fold(share, FileShareConfig::set_capacity_gb));
        let changed = Instance::new().set_name(native.name).set_etag(native.etag).set_file_shares(shares).set_or_clear_performance_config(iops.map(performance));
        update(self, changed, fields.into_iter().flatten()).await
    }

    async fn delete(&self, filesystem: &Observation<SharedFilesystem>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        DeleteInstanceRequest::new().set_name(&filesystem.identity.id).submit(self).await.map(Some)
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

async fn read_instance(project: &Project, name: &str) -> Result<Option<Instance>, ProviderError> {
    let client = project.client.open(CloudFilestoreManager::builder()).await?;
    optional(client.get_instance().set_name(name).send().await, "read the Filestore instance")
}

async fn current_instance(project: &Project, filesystem: &Observation<SharedFilesystem>) -> Result<Instance, ProviderError> {
    let native = read_instance(project, &filesystem.identity.id).await?.ok_or_else(|| PROVIDER.refuse(&filesystem.identity.id, Refusal::Absent))?;
    filesystem.confirm(PROVIDER, Some(observe_instance(native.clone())?)).map(|_| native)
}

async fn update(project: &Project, native: Instance, fields: impl IntoIterator<Item = &'static str> + Send) -> Result<Option<Operation>, ProviderError> {
    UpdateInstanceRequest::new().set_update_mask(FieldMask::default().set_paths(fields)).set_instance(native).submit(project).await.map(Some)
}

fn observe_instance(native: Instance) -> Result<Observation<SharedFilesystem>, ProviderError> {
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
    let observed = SharedFilesystem {
        redundancy: Some(if location.zone.is_some() { Redundancy::Zonal } else { Redundancy::Regional }),
        tier: native.tier.name().map(str::to_owned),
        network,
        capacity,
        iops,
        tls: Tls::Unsupported,
        export,
        state: native.state.name().map(State::from),
        created_at: native.create_time.and_then(timestamp),
        ..
    };
    let failure = match native.state {
        instance::State::Error | instance::State::Suspended if native.status_message.is_empty() => native.state.name().map(|state| format!("the Filestore instance is {state}")),
        instance::State::Error | instance::State::Suspended => Some(native.status_message),
        _ => None,
    };
    let immutable = identity(&native.name, native.create_time);
    Ok(Observation {
        location,
        revision: Some(native.etag).filter(|etag| !etag.is_empty()),
        failure,
        ..Observation::new(native.name, immutable, Owner::among(&native.labels), native.state == instance::State::Ready, observed)
    })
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
impl Supplier<Snapshot> for Project {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Snapshot> {
        let mountable = instances(self).try_filter(|native| ready(native.protocol == instance::FileProtocol::NfsV41));
        mountable.map_ok(|native| snapshots(self, native.name)).try_flatten().map(|native| observe_snapshot(&native?)).boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Snapshot>>, ProviderError> {
        match lookup {
            Lookup::Id(name) => read_snapshot(self, name).await?.map(|native| observe_snapshot(&native)).transpose(),
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
        }
    }

    async fn find_order(&self, filesystem: &&Observation<SharedFilesystem>, owner: Uuid) -> Result<Option<Observation<Snapshot>>, ProviderError> {
        self.find(Lookup::Id(&format!("{}/snapshots/{}", filesystem.identity.id, snapshot_id(owner)))).await
    }

    async fn create(&self, filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (parent, id) = (&filesystem.identity.id, snapshot_id(owner));
        let native = model::Snapshot::new().set_labels([(Owner::KEY, owner.to_string())]);
        let operation = CreateSnapshotRequest::new().set_parent(parent).set_snapshot_id(&id).set_snapshot(native).submit(self).await?;
        Ok(Submission::new(format!("{parent}/snapshots/{id}"), operation))
    }

    async fn mark(&self, snapshot: &Observation<Snapshot>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let native = read_snapshot(self, &snapshot.identity.id).await?.ok_or_else(|| PROVIDER.refuse(&snapshot.identity.id, Refusal::Absent))?;
        snapshot.confirm(PROVIDER, Some(observe_snapshot(&native)?))?;
        let labels = native.labels.into_iter().chain([(Owner::KEY.to_owned(), owner.to_string())]);
        let native = model::Snapshot::new().set_name(native.name).set_labels(labels);
        UpdateSnapshotRequest::new().set_update_mask(FieldMask::default().set_paths(["labels"])).set_snapshot(native).submit(self).await.map(Some)
    }

    async fn delete(&self, snapshot: &Observation<Snapshot>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        DeleteSnapshotRequest::new().set_name(&snapshot.identity.id).submit(self).await.map(Some)
    }
}

fn snapshot_id(owner: Uuid) -> String { Owner::name("snapshot", owner) }

async fn read_snapshot(project: &Project, name: &str) -> Result<Option<model::Snapshot>, ProviderError> {
    let client = project.client.open(CloudFilestoreManager::builder()).await?;
    optional(client.get_snapshot().set_name(name).send().await, "read the Filestore snapshot")
}

fn snapshots(project: &Project, parent: String) -> BoxStream<'_, Result<model::Snapshot, ProviderError>> {
    let rows = async move {
        let client = project.client.open(CloudFilestoreManager::builder()).await?;
        Ok::<_, ProviderError>(items(client.list_snapshots().set_parent(parent).by_item()).map_err(ProviderError::sdk(PROVIDER, "list the Filestore snapshots")))
    };
    rows.try_flatten_stream().boxed()
}

fn observe_snapshot(native: &model::Snapshot) -> Result<Observation<Snapshot>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, &native.name);
    let (filesystem, id) = native.name.split_once("/snapshots/").ok_or_else(missing)?;
    let observed = Snapshot {
        filesystem: filesystem.to_owned(),
        path: format!(".snapshot/{id}"),
        state: native.state.name().map(State::from),
        bytes: native.filesystem_used_bytes.try_into().ok(),
        created_at: native.create_time.and_then(timestamp),
    };
    let (location, immutable) = (location_of(&native.name).ok_or_else(missing)?, identity(&native.name, native.create_time));
    Ok(Observation { location, ..Observation::new(&native.name, immutable, Owner::among(&native.labels), native.state == snapshot::State::Ready, observed) })
}
