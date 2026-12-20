use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::Path;

use bytesize::ByteSize;
use image::Source;
use itertools::Itertools;
use oci_spec::image::Arch;
use reqwest::header::{ETAG, HeaderValue, IF_MATCH};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{AllocationError, Instance, PowerState};
use crate::account::Provider;
use crate::capacity::Hardware;
use crate::error::{Call, Exchange, VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct IncusClient {
    http: Client,
    endpoint: Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncusOperation {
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
}

#[derive(Debug, Clone, Deserialize)]
pub struct CpuResources {
    pub architecture: String,
    pub total: u64,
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

#[derive(Deserialize)]
struct Interface {
    addresses: Vec<Address>,
}

#[derive(Deserialize)]
struct Address {
    address: IpAddr,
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

impl IncusClient {
    pub fn new(http: Client, mut endpoint: Url, project: String) -> Result<Self, VendorsError> {
        (!endpoint.cannot_be_a_base() && endpoint.host().is_some())
            .then_some(())
            .ok_or_else(|| sdk(Provider::Incus, "bind API endpoint")("the endpoint must have a host and support path segments"))?;
        endpoint.set_path("/1.0");
        endpoint.set_fragment(None);
        endpoint.set_query(None);
        endpoint.query_pairs_mut().append_pair("project", &project);
        Ok(Self { http, endpoint })
    }

    pub fn unix(socket: &Path, project: String) -> Result<Self, VendorsError> {
        Self::new(
            Client::builder().unix_socket(socket).redirect(Policy::none()).build().map_err(VendorsError::Client)?,
            Url::parse("http://localhost").map_err(sdk(Provider::Incus, "bind the Unix socket URL"))?,
            project,
        )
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
        let (call, response) = send(self.request(Method::GET, segments)?).await?;
        let etag = response.headers().get(ETAG).cloned();
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            _ => metadata(call, response).await.map(|model| Some((model, etag))),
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

    async fn modify(&self, builder: RequestBuilder) -> Result<IncusOperation, AllocationError> {
        self.submit(builder).await?.ok_or_else(|| AllocationError::Unconfirmed(sdk(Provider::Incus, "read the operation receipt")("the response omitted an operation UUID")))
    }

    async fn submit(&self, builder: RequestBuilder) -> Result<Option<IncusOperation>, AllocationError> {
        let (call, response) = send(builder).await.map_err(outcome)?;
        match response.status() {
            StatusCode::OK => Ok(None),
            _ => metadata::<Operation>(call, response).await.map(|operation| Some(IncusOperation { id: operation.id })),
        }
        .map_err(outcome)
    }
}

async fn send(builder: RequestBuilder) -> Result<(Call, Response), VendorsError> {
    let (http, built) = builder.build_split();
    let request = built.map_err(sdk(Provider::Incus, "build an Incus request"))?;
    let call = Call::request(Provider::Incus, request.url());
    let response = http.execute(request).await.map_err(|source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Answer, source })?;
    Ok((call, response))
}

async fn metadata<T: DeserializeOwned>(call: Call, response: Response) -> Result<T, VendorsError> {
    let status = response.status();
    let body = response.bytes().await.map_err(|source| VendorsError::Exchange { call: call.clone(), failed: Exchange::Answer, source })?;
    match status {
        status if status.is_success() => zirbana_document::wire::read::<Envelope<T>>(&body).map(|answer| answer.metadata).map_err(|source| VendorsError::Undecoded { call, source }),
        status => Err(VendorsError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() }),
    }
}

fn outcome(error: VendorsError) -> AllocationError {
    match error {
        VendorsError::Answered {
            status:
                StatusCode::BAD_REQUEST
                | StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::CONFLICT
                | StatusCode::PRECONDITION_FAILED
                | StatusCode::UNPROCESSABLE_ENTITY
                | StatusCode::TOO_MANY_REQUESTS,
            ..
        }
        | VendorsError::Sdk { operation: "build an Incus request", .. } => AllocationError::Rejected(error),
        _ => AllocationError::Unconfirmed(error),
    }
}

// --- [INSTANCES] -----------------------------------------------------------------------

impl IncusClient {
    async fn instance(&self, name: &str) -> Result<Option<(ObservedInstance, Option<HeaderValue>)>, VendorsError> {
        self.named(&["instances", name], name, |instance: &ObservedInstance| &instance.name).await
    }

    pub async fn resources(&self, member: Option<&str>) -> Result<Resources, VendorsError> {
        let request = self.request(Method::GET, &["resources"])?;
        let request = match member {
            Some(member) => request.query(&[("target", member)]),
            None => request,
        };
        let (call, response) = send(request).await?;
        metadata(call, response).await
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
        let memory = state.as_ref().and_then(|state| state.memory?.total).filter(|&bytes| bytes > 0);
        let private = state
            .and_then(|state| state.network)
            .into_iter()
            .flat_map(BTreeMap::into_values)
            .flat_map(|interface| interface.addresses)
            .filter_map(|entry| matches!(entry.scope, Scope::Global).then_some(entry.address))
            .unique()
            .collect();
        let arch = match instance.settings.architecture.as_str() {
            "x86_64" => Some(Arch::Amd64),
            "aarch64" => Some(Arch::ARM64),
            _ => None,
        };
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
                memory_bytes: memory.or_else(|| instance.expanded_config.get(MEMORY_LIMIT).and_then(|amount| amount.parse::<ByteSize>().ok()).map(|size| size.as_u64())),
                architectures: arch.into_iter().collect(),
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

    pub async fn create(&self, input: &InstanceCreate<'_>) -> Result<IncusOperation, AllocationError> {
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
        let local = self.launch_image(*image).await.map_err(AllocationError::Rejected)?;
        let source = local.as_ref().map_or(*image, |image| ImageSource::Fingerprint(&image.fingerprint));
        let default = [String::from("default")];
        let profiles = profiles.or_else(|| local.as_ref().and_then(|image| image.profiles.as_deref())).unwrap_or(&default);
        let config = [Some((OWNERSHIP.to_owned(), ownership.to_string())), cloud_init.map(|data| ("cloud-init.user-data".to_owned(), data.to_owned()))]
            .into_iter()
            .flatten()
            .chain(resources.config())
            .collect();
        let devices = self.launch_devices(profiles, input).await.map_err(AllocationError::Rejected)?;
        let body = Create { name, kind: "virtual-machine", source: source.into(), config, devices, profiles, start: true };
        self.modify(self.request(Method::POST, &["instances"]).map_err(AllocationError::Rejected)?.json(&body)).await
    }

    pub async fn operation(&self, receipt: IncusOperation) -> Result<OperationState, VendorsError> {
        let id = receipt.id;
        match self.read::<Operation>(&["operations", &id.to_string()]).await? {
            None => Ok(OperationState::Expired),
            Some((operation, _)) if operation.id != id => Err(sdk(Provider::Incus, "match the operation ID")(format!("requested {id}, received {}", operation.id))),
            Some((operation, _)) => Ok(match operation.status_code {
                100..=199 => OperationState::Pending,
                200 => OperationState::Complete,
                401 => OperationState::Cancelled,
                status => OperationState::Failed { status, reason: operation.err },
            }),
        }
    }

    pub async fn power(&self, name: &str, action: Power) -> Result<IncusOperation, AllocationError> {
        #[derive(Serialize)]
        struct Transition {
            action: Power,
        }

        self.modify(self.request(Method::PUT, &["instances", name, "state"]).map_err(AllocationError::Rejected)?.json(&Transition { action })).await
    }

    pub async fn change(&self, name: &str, ownership: Uuid, action: InstanceChange<'_>) -> Result<Option<IncusOperation>, AllocationError> {
        let (instance, etag) =
            self.instance(name).await.map_err(AllocationError::Rejected)?.ok_or_else(|| AllocationError::Rejected(sdk(Provider::Incus, "find the instance")(format!("{name} does not exist"))))?;
        let mut settings = match (action, instance.settings.config.get(OWNERSHIP)) {
            (InstanceChange::Adopt, None) => instance.settings,
            (InstanceChange::Adopt, Some(_)) => return owns(&instance, ownership).map(|()| None).map_err(AllocationError::Rejected),
            _ => {
                owns(&instance, ownership).map_err(AllocationError::Rejected)?;
                instance.settings
            }
        };
        let changed = match action {
            InstanceChange::Adopt => settings.config.insert(OWNERSHIP.to_owned(), ownership.to_string()).is_none(),
            InstanceChange::Resize(resources) => {
                let changes = resources.config().filter(|(key, value)| settings.config.get(key) != Some(value)).collect::<BTreeMap<_, _>>();
                let changed = !changes.is_empty();
                settings.config.extend(changes);
                changed
            }
            InstanceChange::Attach { name, device } => {
                let config = device.config();
                match instance.expanded_devices.get(name).or_else(|| settings.devices.get(name)) {
                    Some(existing) if existing == &config => false,
                    Some(_) => return Err(AllocationError::Rejected(sdk(Provider::Incus, "attach the instance device")(format!("device label {name} is already in use")))),
                    None => {
                        settings.devices.insert(name.to_owned(), config);
                        true
                    }
                }
            }
            InstanceChange::DetachVolume { label, pool, volume } => match (settings.devices.get(label), instance.expanded_devices.get(label)) {
                (Some(held), _) if device::volume_device(held, pool, volume) => settings.devices.remove(label).is_some(),
                (None, None) => false,
                _ => return Err(AllocationError::Rejected(sdk(Provider::Incus, "detach the instance volume")(format!("{label} is inherited or no longer refers to {pool}/{volume}")))),
            },
            InstanceChange::Restore { snapshot } => {
                settings.restore = Some(snapshot.to_owned());
                true
            }
        };
        match changed {
            true => {
                let etag = etag.ok_or_else(|| AllocationError::Rejected(sdk(Provider::Incus, "compare the instance before update")("the provider omitted the instance ETag")))?;
                self.modify(self.request(Method::PUT, &["instances", name]).map_err(AllocationError::Rejected)?.header(IF_MATCH, etag).json(&settings)).await.map(Some)
            }
            false => Ok(None),
        }
    }

    pub async fn remove(&self, name: &str, ownership: Uuid) -> Result<Option<IncusOperation>, AllocationError> {
        match self.recover(name, ownership).await.map_err(AllocationError::Rejected)? {
            Some(_) => self.modify(self.request(Method::DELETE, &["instances", name]).map_err(AllocationError::Rejected)?).await.map(Some),
            None => Ok(None),
        }
    }

    pub async fn rebuild(&self, name: &str, ownership: Uuid, source: ImageSource<'_>) -> Result<IncusOperation, AllocationError> {
        #[derive(Serialize)]
        struct Rebuild<'image> {
            source: Source<'image>,
        }

        self.recover(name, ownership)
            .await
            .map_err(AllocationError::Rejected)?
            .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Incus, "find the instance to rebuild")(format!("{name} does not exist"))))?;
        self.modify(self.request(Method::POST, &["instances", name, "rebuild"]).map_err(AllocationError::Rejected)?.json(&Rebuild { source: source.into() })).await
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

mod device;
mod image;
mod storage;

pub use device::Device;
pub use image::{Image, ImageAlias, ImageCapture, ImageKind, ImageSource};
pub use storage::{Snapshot, StorageVolume, VolumeContent, VolumeDevice, VolumeSnapshot, VolumeSnapshotSource};
