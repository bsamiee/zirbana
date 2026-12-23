use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::Path;

use bytesize::ByteSize;
use image::Source;
use itertools::Itertools;
use reqwest::header::{ETAG, HeaderValue, IF_MATCH};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;

use super::{Instance, PowerState};
use crate::account::Provider;
use crate::capacity::{Hardware, architecture};
use crate::errors::{VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    endpoint: Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationId {
    pub id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationState {
    Pending,
    Complete,
    Failed { status: u16, reason: String },
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub cpus: Option<NonZero<u32>>,
    pub memory_bytes: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Resources {
    pub cpu: CpuResources,
    pub memory: MemoryResources,
    pub gpu: Option<GpuResources>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ProjectResource {
    pub(crate) limit: i64,
    pub(crate) usage: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CpuResources {
    pub architecture: String,
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GpuResources {
    pub total: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemoryResources {
    pub total: u64,
    pub used: u64,
}

#[derive(Debug)]
pub struct InstanceCreate<'input> {
    pub name: &'input str,
    pub ownership: Uuid,
    pub image: ImageSource<'input>,
    pub profiles: Option<&'input [String]>,
    pub devices: BTreeMap<String, Device<'input>>,
    pub pool: Option<&'input str>,
    pub network: Option<&'input str>,
    pub resources: Limits,
    pub cloud_init: Option<&'input str>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Power {
    Start,
    Stop,
    Restart,
    Freeze,
    Unfreeze,
}

#[derive(Debug, Clone, Copy)]
pub enum InstanceChange<'change> {
    Adopt,
    Resize(Limits),
    Attach { name: &'change str, device: Device<'change> },
    DetachVolume { label: &'change str, pool: &'change str, volume: &'change str },
    Restore { snapshot: &'change str },
}

#[derive(Debug, Deserialize)]
struct ObservedInstance {
    name: String,
    location: String,
    status_code: u16,
    status: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    settings: Settings,
    #[serde(default)]
    expanded_config: BTreeMap<String, String>,
    #[serde(default)]
    expanded_devices: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Settings {
    architecture: String,
    config: BTreeMap<String, String>,
    devices: BTreeMap<String, BTreeMap<String, String>>,
    description: String,
    ephemeral: bool,
    profiles: Vec<String>,
    stateful: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restore: Option<String>,
}

#[derive(Deserialize)]
struct State {
    memory: Option<StateMemory>,
    network: Option<BTreeMap<String, Interface>>,
}

#[derive(Clone, Copy, Deserialize)]
struct StateMemory {
    total: Option<u64>,
}

#[serde_as]
#[derive(Deserialize)]
struct Interface {
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    addresses: Vec<Address>,
}

#[derive(Deserialize)]
struct Address {
    #[serde(rename = "address")]
    ip: IpAddr,
    scope: Scope,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Global,
    #[serde(other)]
    Unroutable,
}

#[derive(Deserialize)]
struct Envelope<T> {
    metadata: T,
}

#[derive(Deserialize)]
struct Operation {
    id: Uuid,
    status_code: u16,
    err: String,
}

const OWNERSHIP: &str = "user.allocation";
const CPU_LIMIT: &str = "limits.cpu";
const MEMORY_LIMIT: &str = "limits.memory";

// --- [TRANSPORT] -----------------------------------------------------------------------

impl Client {
    pub fn new(http: reqwest::Client, mut endpoint: Url, project: &str) -> Result<Self, VendorsError> {
        (!endpoint.cannot_be_a_base() && endpoint.host().is_some())
            .then_some(())
            .ok_or_else(|| sdk(Provider::Incus, "bind API endpoint")("the endpoint must have a host and support path segments"))?;
        endpoint.set_path("/1.0");
        endpoint.set_fragment(None);
        endpoint.set_query(None);
        endpoint.query_pairs_mut().append_pair("project", project);
        Ok(Self { http, endpoint })
    }

    pub fn unix(socket: &Path, project: &str) -> Result<Self, VendorsError> {
        Self::new(crate::http::builder().unix_socket(socket).build().map_err(VendorsError::Client)?, Url::parse("http://localhost").map_err(sdk(Provider::Incus, "bind the Unix socket URL"))?, project)
    }

    fn request(&self, method: Method, segments: &[&str]) -> Result<RequestBuilder, VendorsError> {
        let mut endpoint = self.endpoint.clone();
        match segments.iter().find(|&&segment| matches!(segment, "" | "." | "..")) {
            Some(segment) => Err(sdk(Provider::Incus, "encode a path segment")(format!("{segment:?} cannot identify an API resource"))),
            None => {
                endpoint.path_segments_mut().map_err(|()| sdk(Provider::Incus, "encode the API path")("the endpoint does not allow path segments"))?.extend(segments);
                Ok(self.http.request(method, endpoint))
            }
        }
    }

    async fn read<T: DeserializeOwned>(&self, segments: &[&str]) -> Result<Option<(T, Option<HeaderValue>)>, VendorsError> {
        let (call, status, headers, body) = crate::http::request(Provider::Incus, self.request(Method::GET, segments)?).await?;
        match status {
            StatusCode::NOT_FOUND => Ok(None),
            _ => crate::http::decode::<Envelope<T>>(call, status, &body).map(|answer| Some((answer.metadata, headers.get(ETAG).cloned()))),
        }
    }

    async fn named<T: DeserializeOwned>(&self, segments: &[&str], name: &str, identity: impl FnOnce(&T) -> &str) -> Result<Option<(T, Option<HeaderValue>)>, VendorsError> {
        match self.read::<T>(segments).await? {
            Some((resource, etag)) => match identity(&resource) {
                actual if actual == name => Ok(Some((resource, etag))),
                actual => Err(sdk(Provider::Incus, "match the native resource")(format!("requested {name}, received {actual}"))),
            },
            None => Ok(None),
        }
    }

    async fn modify(&self, builder: RequestBuilder) -> Result<OperationId, VendorsError> {
        self.submit(builder).await?.ok_or_else(|| VendorsError::unconfirmed(sdk(Provider::Incus, "read the operation receipt")("the response omitted an operation UUID")))
    }

    async fn submit(&self, builder: RequestBuilder) -> Result<Option<OperationId>, VendorsError> {
        let (call, status, _, body) = crate::http::request(Provider::Incus, builder).await.map_err(VendorsError::mutation)?;
        match status {
            StatusCode::OK => Ok(None),
            _ => crate::http::decode::<Envelope<Operation>>(call, status, &body).map(|answer| Some(OperationId { id: answer.metadata.id })),
        }
        .map_err(VendorsError::mutation)
    }
}

// --- [INSTANCES] -----------------------------------------------------------------------

impl Client {
    async fn instance(&self, name: &str) -> Result<Option<(ObservedInstance, Option<HeaderValue>)>, VendorsError> {
        self.named(&["instances", name], name, |instance: &ObservedInstance| &instance.name).await
    }

    pub(crate) async fn project_resources(&self) -> Result<Option<BTreeMap<String, ProjectResource>>, VendorsError> {
        #[derive(Deserialize)]
        struct State {
            resources: BTreeMap<String, ProjectResource>,
        }
        let project = self
            .endpoint
            .query_pairs()
            .find_map(|(name, value)| (name == "project").then_some(value))
            .ok_or_else(|| sdk(Provider::Incus, "identify the selected project")("the client has no project selector"))?;
        self.read::<State>(&["projects", &project, "state"]).await.map(|found| found.map(|(state, _)| state.resources))
    }

    pub async fn resources(&self, member: Option<&str>) -> Result<Resources, VendorsError> {
        let request = self.request(Method::GET, &["resources"])?;
        let request = match member {
            Some(member) => request.query(&[("target", member)]),
            None => request,
        };
        crate::http::requested::<Envelope<Resources>>(Provider::Incus, request).await.map(|answer| answer.metadata)
    }

    pub async fn contains_instance(&self, name: &str) -> Result<bool, VendorsError> { self.instance(name).await.map(|held| held.is_some()) }

    pub async fn observe(&self, name: &str) -> Result<Instance, VendorsError> {
        let (instance, _) = self.instance(name).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Incus, id: name.to_owned() })?;
        let power = match instance.status_code {
            102 => PowerState::Stopped,
            103 | 113 => PowerState::Running,
            110 => PowerState::Suspended,
            100..=101 | 104..=109 | 111 => PowerState::Transitioning,
            _ => PowerState::Unknown,
        };
        let state = match power {
            PowerState::Running => self.read::<State>(&["instances", name, "state"]).await?.map(|(state, _)| state),
            _ => None,
        };
        let memory = instance
            .expanded_config
            .get(MEMORY_LIMIT)
            .and_then(|amount| amount.parse::<ByteSize>().ok())
            .map(|size| size.as_u64())
            .or_else(|| state.as_ref().and_then(|state| state.memory?.total).filter(|&bytes| bytes > 0));
        let private = state
            .and_then(|state| state.network)
            .into_iter()
            .flat_map(BTreeMap::into_values)
            .flat_map(|interface| interface.addresses)
            .filter_map(|entry| matches!(entry.scope, Scope::Global).then_some(entry.ip))
            .unique()
            .collect();
        let arch = architecture(&instance.settings.architecture);
        let id = instance
            .settings
            .config
            .get("volatile.uuid")
            .and_then(|identity| identity.parse::<Uuid>().ok())
            .ok_or_else(|| sdk(Provider::Incus, "read the instance UUID")(format!("{name} did not report a valid volatile.uuid")))?;
        Ok(Instance {
            id: id.to_string(),
            state: instance.status,
            power,
            region: instance.location,
            zone: None,
            size: instance.kind,
            hardware: Hardware {
                vcpus: instance.expanded_config.get(CPU_LIMIT).and_then(|count| count.parse::<NonZero<u32>>().ok()).map(NonZero::get),
                memory_bytes: memory,
                architectures: vec![arch],
                ..Hardware::default()
            },
            public: Vec::new(),
            private,
        })
    }

    pub async fn adopted(&self, name: &str, ownership: Uuid) -> Result<bool, VendorsError> {
        match self.instance(name).await? {
            Some((instance, _)) if instance.settings.config.contains_key(OWNERSHIP) => owns(&instance, ownership).map(|()| true),
            _ => Ok(false),
        }
    }

    pub async fn recover(&self, name: &str, ownership: Uuid) -> Result<Option<String>, VendorsError> {
        let held = self.instance(name).await?;
        match held {
            None => Ok(None),
            Some((observed, _)) => owns(&observed, ownership).map(|()| Some(observed.name)),
        }
    }

    pub async fn create(&self, input: &InstanceCreate<'_>) -> Result<OperationId, VendorsError> {
        #[derive(Serialize)]
        struct Create<'input> {
            name: &'input str,
            #[serde(rename = "type")]
            kind: &'static str,
            source: Source<'input>,
            config: BTreeMap<String, String>,
            devices: BTreeMap<String, BTreeMap<String, String>>,
            profiles: &'input [String],
            start: bool,
        }

        let InstanceCreate { name, ownership, image, profiles, resources, cloud_init, .. } = input;
        let local = self.launch_image(*image).await?;
        let source = local.as_ref().map_or(*image, |image| ImageSource::Fingerprint(&image.fingerprint));
        let default = [String::from("default")];
        let profiles = profiles.or_else(|| local.as_ref().and_then(|base| base.profiles.as_deref())).unwrap_or(&default);
        let config = [Some((OWNERSHIP.to_owned(), ownership.to_string())), cloud_init.map(|data| ("cloud-init.user-data".to_owned(), data.to_owned()))]
            .into_iter()
            .flatten()
            .chain(resources.config())
            .collect();
        let devices = self.launch_devices(profiles, input).await?;
        let body = Create { name, kind: "virtual-machine", source: source.into(), config, devices, profiles, start: true };
        self.modify(self.request(Method::POST, &["instances"])?.json(&body)).await
    }

    pub async fn operation(&self, receipt: OperationId) -> Result<OperationState, VendorsError> {
        let id = receipt.id;
        match self.read::<Operation>(&["operations", &id.to_string()]).await? {
            None => Ok(OperationState::Expired),
            Some((operation, _)) if operation.id != id => Err(sdk(Provider::Incus, "match the operation ID")(format!("requested {id}, received {}", operation.id))),
            Some((operation, _)) => Ok(match operation.status_code {
                100..=111 | 113..=199 => OperationState::Pending,
                200 => OperationState::Complete,
                401 => OperationState::Cancelled,
                status => OperationState::Failed { status, reason: operation.err },
            }),
        }
    }

    pub async fn power(&self, target: super::lifecycle::OwnedInstance<'_>, action: Power) -> Result<Option<OperationId>, VendorsError> {
        #[derive(Serialize)]
        struct Transition {
            action: Power,
        }

        let name = target.id;
        let (current, _) = self.instance(name).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Incus, id: name.to_owned() })?;
        let owner = target.allocation.ok_or_else(|| sdk(Provider::Incus, "identify the instance allocation")("the instance has no recorded allocation"))?;
        owns(&current, owner)?;
        let () = current
            .settings
            .config
            .get("volatile.uuid")
            .is_some_and(|id| id == target.immutable_id)
            .then_some(())
            .ok_or_else(|| sdk(Provider::Incus, "identify the instance")(format!("{name} no longer matches its recorded UUID")))?;
        match (action, current.status_code) {
            (Power::Start | Power::Unfreeze, 103 | 113) | (Power::Stop, 102) | (Power::Freeze, 110) => Ok(None),
            _ => self.submit(self.request(Method::PUT, &["instances", name, "state"])?.json(&Transition { action })).await,
        }
    }

    pub async fn change(&self, name: &str, ownership: Uuid, action: InstanceChange<'_>) -> Result<Option<OperationId>, VendorsError> {
        let (instance, etag) = self.instance(name).await?.ok_or_else(|| sdk(Provider::Incus, "find the instance")(format!("{name} does not exist")))?;
        let mut settings = match (action, instance.settings.config.get(OWNERSHIP)) {
            (InstanceChange::Adopt, None) => instance.settings,
            (InstanceChange::Adopt, Some(_)) => return owns(&instance, ownership).map(|()| None),
            _ => {
                owns(&instance, ownership)?;
                instance.settings
            }
        };
        let changed = match action {
            InstanceChange::Adopt => settings.config.insert(OWNERSHIP.to_owned(), ownership.to_string()).is_none(),
            InstanceChange::Resize(resources) => {
                let changes = resources.config().filter(|(key, value)| settings.config.get(key) != Some(value)).collect::<BTreeMap<_, _>>();
                let resized = !changes.is_empty();
                settings.config.extend(changes);
                resized
            }
            InstanceChange::Attach { name: label, device } => {
                let config = device.config();
                match settings.devices.get(label).or_else(|| instance.expanded_devices.get(label)) {
                    Some(existing) if existing == &config => false,
                    Some(_) => return Err(sdk(Provider::Incus, "attach the instance device")(format!("device label {label} is already in use"))),
                    None => {
                        settings.devices.insert(label.to_owned(), config);
                        true
                    }
                }
            }
            InstanceChange::DetachVolume { label, pool, volume } => match (settings.devices.get(label), instance.expanded_devices.get(label)) {
                (Some(held), _) if device::volume_device(held, pool, volume) => settings.devices.remove(label).is_some(),
                (None, None) => false,
                _ => return Err(sdk(Provider::Incus, "detach the instance volume")(format!("{label} is inherited or no longer refers to {pool}/{volume}"))),
            },
            InstanceChange::Restore { snapshot } => {
                settings.restore = Some(snapshot.to_owned());
                true
            }
        };
        if changed {
            let etag = etag.ok_or_else(|| sdk(Provider::Incus, "compare the instance before update")("the provider omitted the instance ETag"))?;
            self.submit(self.request(Method::PUT, &["instances", name])?.header(IF_MATCH, etag).json(&settings)).await
        } else {
            Ok(None)
        }
    }

    pub async fn remove(&self, name: &str, ownership: Uuid) -> Result<Option<OperationId>, VendorsError> {
        match self.recover(name, ownership).await? {
            Some(_) => self.submit(self.request(Method::DELETE, &["instances", name])?).await,
            None => Ok(None),
        }
    }

    pub async fn rebuild(&self, name: &str, ownership: Uuid, source: ImageSource<'_>) -> Result<OperationId, VendorsError> {
        #[derive(Serialize)]
        struct Rebuild<'image> {
            source: Source<'image>,
        }

        self.recover(name, ownership).await?.ok_or_else(|| sdk(Provider::Incus, "find the instance to rebuild")(format!("{name} does not exist")))?;
        let local = self.launch_image(source).await?;
        let source = local.as_ref().map_or(source, |image| ImageSource::Fingerprint(&image.fingerprint));
        self.modify(self.request(Method::POST, &["instances", name, "rebuild"])?.json(&Rebuild { source: source.into() })).await
    }
}

fn owns(instance: &ObservedInstance, owner: Uuid) -> Result<(), VendorsError> {
    (instance.settings.config.get(OWNERSHIP).and_then(|value| value.parse::<Uuid>().ok()) == Some(owner))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Incus, "match the instance owner")(format!("{} does not belong to allocation {owner}", instance.name)))
}

// --- [WIRE] ----------------------------------------------------------------------------

impl Limits {
    fn config(self) -> impl Iterator<Item = (String, String)> {
        [self.cpus.map(|count| (CPU_LIMIT.to_owned(), count.to_string())), self.memory_bytes.map(|bytes| (MEMORY_LIMIT.to_owned(), format!("{bytes}B")))].into_iter().flatten()
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(super) mod assets;
mod device;
mod image;
mod storage;

pub use device::Device;
pub use image::{Image, ImageAlias, ImageCapture, ImageKind, ImageSource};
pub use storage::{Snapshot, StorageVolume, VolumeContent, VolumeDevice, VolumeSnapshot, VolumeSnapshotSource};
