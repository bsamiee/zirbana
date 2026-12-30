use core::{future::ready, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bytesize::GIB;
use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Host;
use uuid::Uuid;
use zirbana_accounts::azure::{NETWORK_INTERFACES, NetworkInterface, Reference, Resource, ResourceId, ResourceIndex, ResourceType, Subscription};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Kind, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission, observed_with};

use super::{Capabilities, Files, MountTarget, MountTargetRequest, MountTargets, Redundancy, Request, Service, SharedFilesystem, Snapshot, State, Throughput, Tls, foreign_service};
use crate::export::{Export, Transport, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

pub(crate) const FILE_SHARES: ResourceType = ResourceType { namespace: "Microsoft.FileShares", name: "fileShares", version: "2026-09-01" };
const PRIVATE_ENDPOINTS: ResourceType = ResourceType { name: "privateEndpoints", ..NETWORK_INTERFACES };
const SNAPSHOTS: ResourceType = ResourceType { name: "fileShares/fileShareSnapshots", ..FILE_SHARES };

pub(crate) const MEDIA: &str = "SSD";
const OWNER: &str = "owning_request";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FILE_SHARES]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileShare {
    mount_name: Option<String>,
    host_name: Option<String>,
    redundancy: Option<String>,
    provisioning_state: Option<String>,
    #[serde(rename = "provisionedStorageGiB")]
    storage: Option<u64>,
    #[serde(rename = "provisionedIOPerSec")]
    iops: Option<NonZero<u32>>,
    #[serde(rename = "provisionedThroughputMiBPerSec")]
    throughput: Option<NonZero<u32>>,
    nfs_protocol_properties: Option<NfsSettings>,
    #[serde(default)]
    private_endpoint_connections: Vec<Resource<EndpointConnection>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NfsSettings {
    encryption_in_transit_required: Option<Requirement>,
}

#[derive(PartialEq, Eq, Deserialize)]
enum Requirement {
    Enabled,
    #[serde(other)]
    Disabled,
}

// --- [PRIVATE_ENDPOINTS]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrivateEndpoint {
    subnet: Option<Reference>,
    #[serde(default)]
    network_interfaces: Vec<Reference>,
    #[serde(default)]
    private_link_service_connections: Vec<Resource<EndpointConnection>>,
    #[serde(default)]
    manual_private_link_service_connections: Vec<Resource<EndpointConnection>>,
}

impl PrivateEndpoint {
    fn connection(&self) -> Option<(&str, ConnectionStatus)> {
        iter::chain(&self.private_link_service_connections, &self.manual_private_link_service_connections).find_map(|connection| {
            let connection = connection.properties.as_ref()?;
            let share = connection.service.as_deref()?;
            ResourceId::parse(share).filter(|id| id.kind.eq_ignore_ascii_case(FILE_SHARES.name)).map(|_| (share, connection.status()))
        })
    }

    fn interfaces(&self) -> impl Iterator<Item = &str> { self.network_interfaces.iter().filter_map(|interface| interface.id.as_deref()) }
}

#[derive(Deserialize)]
struct EndpointConnection {
    #[serde(rename = "privateLinkServiceId")]
    service: Option<String>,
    #[serde(rename = "privateLinkServiceConnectionState")]
    state: Option<ConnectionState>,
}

impl EndpointConnection {
    fn status(&self) -> ConnectionStatus { self.state.as_ref().map_or(ConnectionStatus::Pending, |state| state.status) }
}

#[derive(Deserialize)]
struct ConnectionState {
    status: ConnectionStatus,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
enum ConnectionStatus {
    Approved,
    Disconnected,
    Rejected,
    #[serde(other)]
    Pending,
}

impl ConnectionStatus {
    const fn failure(self) -> Option<&'static str> {
        match self {
            Self::Disconnected => Some("the share removed its connection"),
            Self::Rejected => Some("the owner of the share rejected its connection"),
            Self::Approved | Self::Pending => None,
        }
    }
}

// --- [SNAPSHOTS]

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShareSnapshot {
    snapshot_time: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILESYSTEMS]

#[async_trait]
impl Kind<Subscription> for SharedFilesystem {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = FILE_SHARES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn capabilities() -> Capabilities { Capabilities { mount_targets: MountTargets::PerNetwork, .. } }

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let share = native.decode::<FileShare>()?;
        let is_encrypted = share.nfs_protocol_properties.and_then(|settings| settings.encryption_in_transit_required) == Some(Requirement::Enabled);
        let mounted = share.host_name.zip(share.mount_name.or_else(|| native.name.clone()));
        let observed = Self {
            redundancy: match share.redundancy.as_deref() {
                Some("Local") => Some(Redundancy::Zonal),
                Some("Zone") => Some(Redundancy::Regional),
                _ => None,
            },
            capacity: share.storage.and_then(|gibibytes| NonZero::new(gibibytes.checked_mul(GIB)?)),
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
            mount_targets: share.private_endpoint_connections.iter().filter(|connection| connection.properties.as_ref().is_none_or(|connection| connection.status().failure().is_none())).count(),
            state: share.provisioning_state.as_deref().map(State::from),
            created_at: created_at(&native).and_then(|at| at.parse().ok()),
            ..
        };
        let immutable = immutable(&native, created_at(&native));
        native.observe(immutable, observed)
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let redundancy = match request.redundancy {
            Redundancy::Regional => "Zone",
            Redundancy::Zonal => "Local",
        };
        let placement = [("mediaTier", MEDIA), ("protocol", "NFS"), ("publicNetworkAccess", "Disabled"), ("redundancy", redundancy)].map(|(name, value)| (name.to_owned(), value.into()));
        subscription.put::<Self>(&request, owner, json!({ "properties": Map::from_iter(iter::chain(settings(&request)?, placement)) })).await
    }

    async fn apply(subscription: &Subscription, filesystem: &Observation<Self>, desired: &Request<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        subscription.patch(filesystem, request, json!({ "properties": Map::from_iter(settings(desired)?) })).await
    }
}

fn settings(request: &Request<'_>) -> Result<[(String, Value); 4], ProviderError> {
    let Service::AzureFiles { capacity, iops, throughput_mibps } = request.service else { return Err(foreign_service(PROVIDER)) };
    let settings = [
        ("nfsProtocolProperties", json!({ "encryptionInTransitRequired": "Enabled" })),
        ("provisionedIOPerSec", json!(iops)),
        ("provisionedStorageGiB", json!(PROVIDER.gibibytes::<u32>(capacity)?)),
        ("provisionedThroughputMiBPerSec", json!(throughput_mibps)),
    ];
    Ok(settings.map(|(name, value)| (name.to_owned(), value)))
}

fn created_at(native: &Resource<Value>) -> Option<&str> { native.rest.get("systemData")?.get("createdAt")?.as_str() }

fn immutable(native: &Resource<Value>, created: Option<&str>) -> Option<String> { native.id.as_ref().map(|id| created.map_or_else(|| id.clone(), |at| format!("{id}@{at}"))) }

// --- [MOUNT_TARGETS]

#[async_trait]
impl Kind<Subscription> for MountTarget {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = PRIVATE_ENDPOINTS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        Natives::<Resource<Value>>::rows(subscription, PRIVATE_ENDPOINTS, lookup).try_filter(|native| ready(leads_to_share(native))).boxed()
    }

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        Ok(Natives::<Resource<Value>>::fetch(subscription, PRIVATE_ENDPOINTS, id).await?.filter(leads_to_share))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let interfaces = subscription.related(NETWORK_INTERFACES, interfaces(&native)).await?;
        observe_endpoint(native, &interfaces)
    }

    fn discover<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        observed_with(
            subscription.limits(),
            Self::rows(subscription, lookup),
            |endpoints| subscription.related::<NetworkInterface>(NETWORK_INTERFACES, endpoints.iter().flatten().flat_map(interfaces).collect()),
            |native, interfaces| ready(observe_endpoint(native, &interfaces.unwrap_or_default())),
        )
    }

    async fn create(subscription: &Subscription, request: MountTargetRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let share = &request.filesystem.identity.id;
        request.security_groups.is_none().ok_or_else(|| PROVIDER.refuse(share, Refusal::Unsupported("the network rules of its subnet decide who reaches it")))?;
        let body = json!({
            "properties": {
                "subnet": { "id": request.subnet },
                "privateLinkServiceConnections": [{ "name": Owner::name("share", owner), "properties": { "privateLinkServiceId": share, "groupIds": ["FileShare"] } }],
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }
}

fn leads_to_share(native: &Resource<Value>) -> bool { native.decode::<PrivateEndpoint>().is_ok_and(|endpoint| endpoint.connection().is_some()) }

fn interfaces(native: &Resource<Value>) -> BTreeSet<String> { native.decode::<PrivateEndpoint>().map_or_default(|endpoint| endpoint.interfaces().map(str::to_owned).collect()) }

fn observe_endpoint(native: Resource<Value>, interfaces: &ResourceIndex<NetworkInterface>) -> Result<Observation<MountTarget>, ProviderError> {
    let endpoint = native.decode::<PrivateEndpoint>()?;
    let (share, status) = endpoint.connection().ok_or_else(|| native.incomplete())?;
    let mut configurations = endpoint.interfaces().filter_map(|interface| interfaces.properties(interface)).flat_map(|interface| &interface.ip_configurations);
    let address = configurations.find_map(|configuration| configuration.properties.as_ref()?.private_ip_address.as_deref()?.parse().ok());
    let subnet = endpoint.subnet.as_ref().and_then(|subnet| subnet.id.as_deref());
    let observed = MountTarget {
        filesystem: share.to_owned(),
        subnet: subnet.map(str::to_owned),
        network: subnet.and_then(|subnet| ResourceId::parse(subnet)?.parent("virtualNetworks", "subnets")).map(str::to_owned),
        address,
        security_groups: None,
        state: native.properties.as_ref().and_then(|properties| properties.get("provisioningState")?.as_str()).map(State::from),
        ..
    };
    let immutable = native.properties.as_ref().and_then(|properties| properties.get("resourceGuid")?.as_str()).or(native.id.as_deref()).map(str::to_owned);
    let target = native.observe(immutable, observed)?;
    Ok(Observation { ready: target.ready && status == ConnectionStatus::Approved, failure: target.failure.or_else(|| status.failure().map(str::to_owned)), ..target })
}

impl Files for Subscription {}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Subscription> for Snapshot {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = SNAPSHOTS;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn rows<'scope>(subscription: &'scope Subscription, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        let listings = subscription.resources::<Value>(FILE_SHARES).map(|share| {
            let mut url = subscription.url(FILE_SHARES, share?.path()?)?;
            url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, &subscription.id))?.push("fileShareSnapshots");
            Ok::<_, ProviderError>(subscription.client.rows(url))
        });
        listings.try_flatten().boxed()
    }

    async fn observe(_: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let ShareSnapshot { snapshot_time, metadata } = native.decode()?;
        let (path, name) = native.path()?.split_once("/fileShareSnapshots/").ok_or_else(|| native.incomplete())?;
        let created = created_at(&native).or(snapshot_time.as_deref());
        let observed = Self { filesystem: path.to_owned(), path: format!(".snapshots/{name}"), state: None, bytes: None, created_at: created.and_then(|at| at.parse().ok()) };
        let immutable = immutable(&native, created);
        let owner = metadata.get(OWNER).and_then(|mark| Owner::parse(mark));
        Ok(Observation { owner, ready: snapshot_time.is_some(), ..native.observe(immutable, observed)? })
    }

    fn id(_: &Subscription, filesystem: &&Observation<SharedFilesystem>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(snapshot_id(filesystem, owner))) }

    async fn create(subscription: &Subscription, filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> Result<Submission, ProviderError> {
        subscription.place(SNAPSHOTS, &snapshot_id(filesystem, owner), owner, json!({ "properties": { "metadata": { (OWNER): owner } } })).await
    }

    async fn mark(subscription: &Subscription, snapshot: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let native = Self::fetch(subscription, &snapshot.identity.id).await?.ok_or_else(|| PROVIDER.refuse(&snapshot.identity.id, Refusal::Absent))?;
        let ShareSnapshot { metadata, .. } = native.decode()?;
        let metadata = iter::chain(metadata, [(OWNER.to_owned(), owner.to_string())]).collect::<BTreeMap<_, _>>();
        subscription.patch(snapshot, owner, json!({ "properties": { "metadata": metadata } })).await
    }
}

fn snapshot_id(filesystem: &Observation<SharedFilesystem>, owner: Uuid) -> String { format!("{}/fileShareSnapshots/{}", filesystem.identity.id, Owner::name("snapshot", owner)) }
