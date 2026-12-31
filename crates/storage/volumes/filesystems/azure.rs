use core::{future::ready, iter, num::NonZero};
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::GIB;
use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use url::Host;
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, NetworkInterface, Reference, Resource, ResourceId, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Submission};

use super::{Capabilities, Files, MountTarget, MountTargetRequest, MountTargets, Redundancy, Request, SettingName, SharedFilesystem, Snapshot, Throughput, Tls};
use crate::export::{Export, Transport, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

pub(crate) const FILE_SHARES: ResourceType = ResourceType { namespace: "Microsoft.FileShares", name: "fileShares", version: "2026-09-01" };
const PRIVATE_ENDPOINTS: ResourceType = ResourceType { name: "privateEndpoints", ..NETWORK_INTERFACES };
const SNAPSHOTS: ResourceType = ResourceType { name: "fileShares/fileShareSnapshots", ..FILE_SHARES };

pub(crate) const MEDIA: &str = "SSD";
const OWNER: &str = "owning_request";

const CAPABILITIES: Capabilities =
    Capabilities { mount_targets: MountTargets::PerNetwork, needed: &[SettingName::Capacity], changeable: &[SettingName::Capacity, SettingName::Iops, SettingName::Throughput, SettingName::Tls], .. };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FILE_SHARES]

#[skip_serializing_none]
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileShare {
    mount_name: Option<String>,
    host_name: Option<String>,
    media_tier: Option<String>,
    protocol: Option<String>,
    public_network_access: Option<String>,
    redundancy: Option<String>,
    #[serde(rename = "provisionedStorageGiB")]
    pub(crate) storage: Option<u32>,
    #[serde(rename = "provisionedIOPerSec")]
    pub(crate) iops: Option<NonZero<u32>>,
    #[serde(rename = "provisionedThroughputMiBPerSec")]
    pub(crate) throughput: Option<NonZero<u32>>,
    nfs_protocol_properties: Option<NfsSettings>,
    #[serde(default, skip_serializing)]
    private_endpoint_connections: Vec<Resource<EndpointConnection>>,
}

impl FileShare {
    pub(crate) fn provisioned(request: &Request<'_>) -> Result<Self, ProviderError> {
        let by_rate = |throughput: Throughput| throughput.provisioned().ok_or_else(|| PROVIDER.refuse("the throughput of a share", Refusal::Unsupported("Azure provisions it at a stated rate")));
        Ok(Self {
            storage: request.capacity.map(|capacity| PROVIDER.gibibytes(capacity)).transpose()?,
            iops: request.iops,
            throughput: request.throughput.map(by_rate).transpose()?,
            ..Self::default()
        })
    }

    pub(crate) fn of_nfs(self) -> Self { Self { media_tier: Some(MEDIA.to_owned()), protocol: Some("NFS".to_owned()), ..self } }

    fn encrypted(self) -> Self { Self { nfs_protocol_properties: Some(NfsSettings { encryption_in_transit_required: Some(Requirement::Enabled) }), ..self } }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct NfsSettings {
    encryption_in_transit_required: Option<Requirement>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum Requirement {
    Enabled,
    #[serde(other)]
    Disabled,
}

// --- [PRIVATE_ENDPOINTS]

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivateEndpoint {
    subnet: Option<Reference>,
    #[serde(default)]
    network_interfaces: Vec<Reference>,
    #[serde(default)]
    private_link_service_connections: Vec<Resource<EndpointConnection>>,
    #[serde(default)]
    manual_private_link_service_connections: Vec<Resource<EndpointConnection>>,
}

impl PrivateEndpoint {
    fn connection(&self) -> Option<(&str, Condition)> {
        iter::chain(&self.private_link_service_connections, &self.manual_private_link_service_connections).find_map(|connection| {
            let connection = connection.properties.as_ref()?;
            let share = connection.service.as_deref()?;
            ResourceId::parse(share).filter(|id| id.kind.eq_ignore_ascii_case(FILE_SHARES.name)).map(|_| (share, connection.condition()))
        })
    }

    fn interfaces(&self) -> impl Iterator<Item = &str> { self.network_interfaces.iter().filter_map(|interface| interface.id.as_deref()) }
}

#[derive(Debug, Clone, Deserialize)]
struct EndpointConnection {
    #[serde(rename = "privateLinkServiceId")]
    service: Option<String>,
    #[serde(rename = "privateLinkServiceConnectionState")]
    state: Option<ConnectionState>,
}

impl EndpointConnection {
    fn condition(&self) -> Condition {
        match self.state.as_ref().map(|state| state.status) {
            Some(ConnectionStatus::Approved) => Condition::Ready,
            Some(ConnectionStatus::Disconnected) => Condition::Failed("the share removed its connection".to_owned()),
            Some(ConnectionStatus::Rejected) => Condition::Failed("the owner of the share rejected its connection".to_owned()),
            Some(ConnectionStatus::Pending) | None => Condition::Pending,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct ConnectionState {
    status: ConnectionStatus,
}

#[derive(Debug, Clone, Copy, Deserialize)]
enum ConnectionStatus {
    Approved,
    Disconnected,
    Rejected,
    #[serde(other)]
    Pending,
}

// --- [SNAPSHOTS]

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareSnapshot {
    snapshot_time: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILESYSTEMS]

#[async_trait]
impl Kind<Subscription> for SharedFilesystem {
    type Native = Resource<FileShare>;

    const ENDPOINT: ResourceType = FILE_SHARES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { CAPABILITIES }

    fn observe(_: &Subscription, native: Resource<FileShare>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, share) = native.into_parts()?;
        let created = native.created_at();
        let is_encrypted = share.nfs_protocol_properties.and_then(|settings| settings.encryption_in_transit_required) == Some(Requirement::Enabled);
        let mounted = share.host_name.zip(share.mount_name.or_else(|| native.name.clone()));
        let observed = Self {
            redundancy: match share.redundancy.as_deref() {
                Some("Local") => Some(Redundancy::Zonal),
                Some("Zone") => Some(Redundancy::Regional),
                _ => None,
            },
            capacity: share.storage.and_then(|gibibytes| NonZero::new(u64::from(gibibytes).checked_mul(GIB)?)),
            iops: share.iops,
            throughput: share.throughput.map(Throughput::Provisioned),
            tls: if is_encrypted { Tls::Required } else { Tls::Accepted },
            export: mounted.map(|(host, name)| Export {
                host: Host::Domain(host.clone()),
                path: format!("/{}/{name}", host.split('.').next().unwrap_or_default()),
                version: Version::V4_1,
                transport: Transport::Tunnel { name: host, authority: None },
                ..
            }),
            mount_targets: share
                .private_endpoint_connections
                .iter()
                .filter(|connection| connection.properties.as_ref().is_none_or(|connection| !matches!(connection.condition(), Condition::Failed(_))))
                .count(),
            created_at: created.and_then(|at| at.parse().ok()),
            ..
        };
        let immutable = immutable(&native, created);
        native.observe(immutable, observed)
    }

    fn check(_: &Subscription, request: &Request<'_>) -> Result<(), ProviderError> {
        request.check(PROVIDER, CAPABILITIES)?;
        FileShare::provisioned(request).map(drop)
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let redundancy = match request.redundancy {
            Redundancy::Regional => "Zone",
            Redundancy::Zonal => "Local",
        };
        let share = FileShare { public_network_access: Some("Disabled".to_owned()), redundancy: Some(redundancy.to_owned()), ..FileShare::provisioned(&request)?.of_nfs().encrypted() };
        subscription.put::<Self>(&request, owner, json!({ "properties": share })).await
    }

    async fn apply(subscription: &Subscription, filesystem: &Observation<Self>, desired: &Request<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        subscription.patch(filesystem, request, json!({ "properties": FileShare::provisioned(desired)?.encrypted() })).await
    }
}

fn immutable(native: &Resource<()>, created: Option<&str>) -> Option<String> { native.id.as_ref().map(|id| created.map_or_else(|| id.clone(), |at| format!("{id}@{at}"))) }

// --- [MOUNT_TARGETS]

#[async_trait]
impl Kind<Subscription> for MountTarget {
    type Native = Resource<PrivateEndpoint>;
    type Related = ResourceIndex<NetworkInterface>;

    const ENDPOINT: ResourceType = PRIVATE_ENDPOINTS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> {
        Natives::<Self::Native>::rows(subscription, PRIVATE_ENDPOINTS, lookup).try_filter(|native| ready(leads_to_share(native))).boxed()
    }

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Self::Native>, ProviderError> {
        Ok(Natives::<Self::Native>::fetch(subscription, PRIVATE_ENDPOINTS, id).await?.filter(leads_to_share))
    }

    async fn related(subscription: &Subscription, natives: &[Self::Native]) -> Result<Self::Related, ProviderError> {
        let interfaces = natives.iter().filter_map(|native| native.properties.as_ref()).flat_map(PrivateEndpoint::interfaces);
        subscription.related(NETWORK_INTERFACES, interfaces.map(str::to_owned).collect()).await
    }

    fn observe(_: &Subscription, native: Self::Native, interfaces: &Self::Related) -> Result<Observation<Self>, ProviderError> {
        let (native, endpoint) = native.into_parts()?;
        let (share, connection) = endpoint.connection().ok_or_else(|| native.incomplete())?;
        let mut configurations = endpoint.interfaces().filter_map(|interface| interfaces.properties(interface)).flat_map(|interface| &interface.ip_configurations);
        let address = configurations.find_map(|configuration| configuration.properties.as_ref()?.private_ip_address.as_deref()?.parse().ok());
        let subnet = endpoint.subnet.as_ref().and_then(|subnet| subnet.id.as_deref());
        let observed = Self {
            filesystem: share.to_owned(),
            subnet: subnet.map(str::to_owned),
            network: subnet.and_then(|subnet| ResourceId::parse(subnet)?.parent("virtualNetworks", "subnets")).map(str::to_owned),
            address,
            security_groups: None,
            ..
        };
        let immutable = native.id.clone();
        let target = native.observe(immutable, observed)?;
        Ok(Observation { condition: if target.is_ready() { connection } else { target.condition }, ..target })
    }

    fn check(_: &Subscription, MountTargetRequest { filesystem, security_groups, .. }: &MountTargetRequest<'_>) -> Result<(), ProviderError> {
        security_groups.is_none().ok_or_else(|| PROVIDER.refuse(&filesystem.identity.id, Refusal::Unsupported("the network rules of its subnet decide who reaches it")))
    }

    async fn create(subscription: &Subscription, request: MountTargetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let share = json!({ "privateLinkServiceId": request.filesystem.identity.id, "groupIds": ["FileShare"] });
        let connection = json!({ "name": Owner::name("share", owner), "properties": share });
        subscription.put::<Self>(&request, owner, json!({ "properties": { "subnet": { "id": request.subnet }, "privateLinkServiceConnections": [connection] } })).await
    }
}

fn leads_to_share(native: &Resource<PrivateEndpoint>) -> bool { native.properties.as_ref().is_some_and(|endpoint| endpoint.connection().is_some()) }

impl Files for Subscription {}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Subscription> for Snapshot {
    type Native = Resource<ShareSnapshot>;

    const ENDPOINT: ResourceType = SNAPSHOTS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn rows<'scope>(subscription: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> {
        let listings = subscription.resources::<Value>(FILE_SHARES).map(|share| {
            let url = subscription.below(FILE_SHARES, share?.path()?, &["fileShareSnapshots"], FILE_SHARES.version)?;
            Ok::<_, ProviderError>(subscription.client.rows(url))
        });
        listings.try_flatten().boxed()
    }

    fn observe(_: &Subscription, native: Self::Native, (): &()) -> Result<Observation<Self>, ProviderError> {
        let (native, ShareSnapshot { snapshot_time, metadata }) = native.into_parts()?;
        let (path, name) = native.path()?.split_once("/fileShareSnapshots/").ok_or_else(|| native.incomplete())?;
        let created = native.created_at().or(snapshot_time.as_deref());
        let observed = Self { filesystem: path.to_owned(), path: format!(".snapshots/{name}"), bytes: None, created_at: created.and_then(|at| at.parse().ok()) };
        let immutable = immutable(&native, created);
        let owner = metadata.get(OWNER).and_then(|mark| Owner::parse(mark));
        Ok(Observation { owner, condition: snapshot_time.is_some().into(), ..native.observe(immutable, observed)? })
    }

    fn id(_: &Subscription, filesystem: &&Observation<SharedFilesystem>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(snapshot_id(filesystem, owner))) }

    async fn create(subscription: &Subscription, filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> Result<Submission, ProviderError> {
        subscription.place(SNAPSHOTS, &snapshot_id(filesystem, owner), None, owner, json!({ "properties": { "metadata": { (OWNER): owner } } })).await
    }

    async fn mark(subscription: &Subscription, snapshot: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        let (_, ShareSnapshot { metadata, .. }) = Self::current(subscription, snapshot).await?.into_parts()?;
        let metadata = iter::chain(metadata, [(OWNER.to_owned(), owner.to_string())]).collect::<BTreeMap<_, _>>();
        subscription.patch(snapshot, owner, json!({ "properties": { "metadata": metadata } })).await
    }
}

fn snapshot_id(filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> String { format!("{}/fileShareSnapshots/{}", filesystem.identity.id, Owner::name("snapshot", owner)) }
