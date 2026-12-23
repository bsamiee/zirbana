use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use itertools::Itertools;
use reqwest::header::{HeaderValue, IF_MATCH};
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::{Client, OperationId};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Change, CreateRequest, DiskRetention, Machine, MachineIdentity, PowerState};
use crate::cloud_init::user_data;
use crate::hardware::{Hardware, architecture};
use crate::images::incus::{ImageSource, Source, launch_image};
use crate::resource::{Operation, Submitted};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod devices;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER_KEY: &str = "user.owner";

const PROVIDER: Provider = Provider::Incus;
const CPU_LIMIT: &str = "limits.cpu";
const MEMORY_LIMIT: &str = "limits.memory";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Machines {
    pub(crate) client: Client,
    pub(crate) limits: Limits,
}

impl Machines {
    #[must_use]
    pub const fn new(client: Client, limits: Limits) -> Self { Self { client, limits } }

    pub(crate) fn matches_size(&self, machine: &Machine) -> bool {
        self.limits.cpus.is_none_or(|limit| machine.hardware.vcpus == Some(limit.get())) && self.limits.memory_bytes.is_none_or(|limit| machine.hardware.memory_bytes == Some(limit.get()))
    }

    pub(crate) async fn read(&self, name: &str) -> Result<Option<Machine>, ProviderError> {
        let Some((instance, _)) = find(&self.client, name).await? else { return Ok(None) };
        let power = match instance.status_code {
            102 => PowerState::Stopped,
            103 | 113 => PowerState::Running,
            110 => PowerState::Suspended,
            100..=101 | 104..=109 | 111 => PowerState::Transitioning,
            _ => PowerState::Unknown,
        };
        let state = match power {
            PowerState::Running => self.client.find::<State>(&["instances", name, "state"]).await?.map(|(state, _)| state),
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
            .ok_or_else(|| ProviderError::sdk(PROVIDER, "read the instance UUID")(format!("{name} did not report a valid volatile.uuid")))?;
        Ok(Some(Machine {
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
        }))
    }

    pub(crate) async fn create(&self, launch: &Launch, request: &CreateRequest<'_>, public_key: &str) -> Result<Creation, ProviderError> {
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

        let name = machine_name(request.owner);
        let requested = launch.remote.as_ref().map_or_else(|| ImageSource::Local(&launch.image), |server| ImageSource::SimpleStreams { server, alias: &launch.image });
        let local = launch_image(&self.client, requested).await?;
        let source = local.as_ref().map_or(requested, |image| ImageSource::Fingerprint(&image.fingerprint));
        let default = [String::from("default")];
        let profiles = (!launch.profiles.is_empty()).then_some(launch.profiles.as_slice()).or_else(|| local.as_ref().and_then(|base| base.profiles.as_deref())).unwrap_or(&default);
        let config = [(OWNER_KEY.to_owned(), request.owner.to_string()), ("cloud-init.user-data".to_owned(), user_data(&launch.user, public_key))].into_iter().chain(self.limits.config()).collect();
        let devices = devices::launch_devices(&self.client, profiles, launch).await?;
        let body = Create { name: &name, kind: "virtual-machine", source: source.into(), config, devices, profiles, start: true };
        let operation = self.client.start(self.client.request(Method::POST, &["instances"])?.json(&body)).await?;
        Ok(Creation { name, owner: request.owner, immutable: None, operation: Some(operation) })
    }

    pub(crate) async fn recover(&self, _launch: &Launch, request: &CreateRequest<'_>, held: Option<&Creation>) -> Result<Option<Creation>, ProviderError> {
        let name = machine_name(request.owner);
        match held {
            Some(held) if held.name != name || held.owner != request.owner => Err(ProviderError::configuration(PROVIDER, request.name, "the recorded instance belongs to another request")),
            Some(held) if held.immutable.is_some() => Ok(Some(held.clone())),
            held => {
                let immutable = match find(&self.client, &name).await? {
                    Some((instance, _)) => {
                        owns(&instance, request.owner)?;
                        self.read(&name).await?.map(|machine| machine.id)
                    }
                    None => None,
                };
                let operation = held.and_then(|held| held.operation);
                Ok((held.is_some() || immutable.is_some()).then_some(Creation { name, owner: request.owner, immutable, operation }))
            }
        }
    }

    pub(crate) async fn is_created(&self, creation: &Creation) -> Result<bool, ProviderError> {
        let progress = match creation.operation {
            Some(operation) => self.client.operation(operation).await?,
            None => Progress::Expired,
        };
        match progress {
            Progress::Pending => Ok(false),
            Progress::Finished | Progress::Expired => find(&self.client, &creation.name).await?.map_or(Ok(false), |(instance, _)| owns(&instance, creation.owner).map(|()| true)),
        }
    }

    pub(crate) async fn adopt(&self, machine: MachineIdentity<'_>, _request: Uuid) -> Result<Submitted, ProviderError> { self.change(machine, InstanceChange::Adopt).await }

    pub(crate) async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        self.require_present(machine).await?;
        let owner = machine.owner(PROVIDER)?;
        match find(&self.client, machine.id).await? {
            Some((instance, _)) if instance.settings.config.contains_key(OWNER_KEY) => owns(&instance, owner).map(|()| true),
            _ => Ok(false),
        }
    }

    pub(crate) async fn update(&self, machine: MachineIdentity<'_>, change: Change, _request: Uuid) -> Result<Submitted, ProviderError> {
        match change {
            Change::Power(running) => self.power(machine, running).await.map(|operation| Submitted::new(machine.id, operation.map(Operation::Incus))),
            Change::Resize => self.change(machine, InstanceChange::Resize(self.limits)).await,
            Change::DiskRetention(disks) => {
                require_deleted_disk(machine, disks)?;
                self.is_deleted(machine).await.map(|_| Submitted::new(machine.id, None))
            }
        }
    }

    pub(crate) async fn delete(&self, machine: MachineIdentity<'_>, disks: DiskRetention, _request: Uuid) -> Result<Submitted, ProviderError> {
        require_deleted_disk(machine, disks)?;
        let operation = if self.is_deleted(machine).await? { None } else { self.client.submit(self.client.request(Method::DELETE, &["instances", machine.id])?).await? };
        Ok(Submitted::new(machine.id, operation.map(Operation::Incus)))
    }

    pub(crate) async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let owner = machine.owner(PROVIDER)?;
        if self.is_present(machine).await? { find(&self.client, machine.id).await?.map_or(Ok(true), |(instance, _)| owns(&instance, owner).map(|()| false)) } else { Ok(true) }
    }

    pub(crate) async fn status(&self, operation: &OperationId) -> Result<Progress, ProviderError> { self.client.operation(*operation).await }

    pub async fn rebuild(&self, machine: MachineIdentity<'_>, source: ImageSource<'_>) -> Result<Submitted, ProviderError> {
        #[derive(Serialize)]
        struct Rebuild<'image> {
            source: Source<'image>,
        }

        let (instance, _) = existing(&self.client, machine.id).await?;
        owns(&instance, machine.owner(PROVIDER)?)?;
        let local = launch_image(&self.client, source).await?;
        let source = local.as_ref().map_or(source, |image| ImageSource::Fingerprint(&image.fingerprint));
        let operation = self.client.start(self.client.request(Method::POST, &["instances", machine.id, "rebuild"])?.json(&Rebuild { source: source.into() })).await?;
        Ok(Submitted::new(machine.id, Some(Operation::Incus(operation))))
    }

    async fn change(&self, machine: MachineIdentity<'_>, change: InstanceChange<'_>) -> Result<Submitted, ProviderError> {
        self.require_present(machine).await?;
        change_instance(&self.client, machine.id, machine.owner(PROVIDER)?, change).await.map(|operation| Submitted::new(machine.id, operation.map(Operation::Incus)))
    }

    async fn power(&self, machine: MachineIdentity<'_>, running: bool) -> Result<Option<OperationId>, ProviderError> {
        #[derive(Serialize)]
        struct Transition {
            action: &'static str,
        }

        let name = machine.id;
        let (current, _) = existing(&self.client, name).await?;
        owns(&current, machine.owner(PROVIDER)?)?;
        current
            .settings
            .config
            .get("volatile.uuid")
            .is_some_and(|id| id == machine.immutable)
            .ok_or_else(|| ProviderError::sdk(PROVIDER, "identify the instance")(format!("{name} no longer matches its recorded UUID")))?;
        match (running, current.status_code) {
            (true, 103 | 113) | (false, 102) => Ok(None),
            _ => {
                let action = if running { "start" } else { "stop" };
                self.client.submit(self.client.request(Method::PUT, &["instances", name, "state"])?.json(&Transition { action })).await
            }
        }
    }

    async fn is_present(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        match self.read(machine.id).await? {
            Some(found) if found.id == machine.immutable => Ok(true),
            Some(_) => Err(ProviderError::configuration(PROVIDER, machine.id, "the instance's UUID changed")),
            None => Ok(false),
        }
    }

    async fn require_present(&self, machine: MachineIdentity<'_>) -> Result<(), ProviderError> {
        self.is_present(machine).await?.ok_or_else(|| ProviderError::configuration(PROVIDER, machine.id, "the instance does not exist"))
    }
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub remote: Option<Url>,
    pub pool: Option<String>,
    pub network: Option<String>,
    pub profiles: Vec<String>,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creation {
    pub name: String,
    pub owner: Uuid,
    pub immutable: Option<String>,
    pub operation: Option<OperationId>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub cpus: Option<NonZero<u32>>,
    pub memory_bytes: Option<NonZero<u64>>,
}

impl Limits {
    fn config(self) -> impl Iterator<Item = (String, String)> {
        [self.cpus.map(|count| (CPU_LIMIT.to_owned(), count.to_string())), self.memory_bytes.map(|bytes| (MEMORY_LIMIT.to_owned(), format!("{bytes}B")))].into_iter().flatten()
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum InstanceChange<'change> {
    Adopt,
    Resize(Limits),
    Attach { name: &'change str, device: devices::Device<'change> },
    DetachVolume { label: &'change str, pool: &'change str, volume: &'change str },
}

#[derive(Debug, Deserialize)]
pub(crate) struct ObservedInstance {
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
    pub(crate) expanded_devices: BTreeMap<String, BTreeMap<String, String>>,
}

impl ObservedInstance {
    pub(crate) fn uuid(&self) -> Option<&str> { self.settings.config.get("volatile.uuid").map(String::as_str) }

    pub(crate) const fn is_stopped(&self) -> bool { self.status_code == 102 }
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
    addresses: Vec<InterfaceAddress>,
}

#[derive(Deserialize)]
struct InterfaceAddress {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn find(client: &Client, name: &str) -> Result<Option<(ObservedInstance, Option<HeaderValue>)>, ProviderError> {
    client.find_named(&["instances", name], name, |instance: &ObservedInstance| &instance.name).await
}

pub(crate) async fn existing(client: &Client, name: &str) -> Result<(ObservedInstance, Option<HeaderValue>), ProviderError> {
    find(client, name).await?.ok_or_else(|| ProviderError::configuration(PROVIDER, name, "the instance does not exist"))
}

pub(crate) async fn change_instance(client: &Client, name: &str, ownership: Uuid, action: InstanceChange<'_>) -> Result<Option<OperationId>, ProviderError> {
    let (instance, etag) = existing(client, name).await?;
    let mut settings = match (action, instance.settings.config.get(OWNER_KEY)) {
        (InstanceChange::Adopt, None) => instance.settings,
        (InstanceChange::Adopt, Some(_)) => return owns(&instance, ownership).map(|()| None),
        _ => {
            owns(&instance, ownership)?;
            instance.settings
        }
    };
    let changed = match action {
        InstanceChange::Adopt => settings.config.insert(OWNER_KEY.to_owned(), ownership.to_string()).is_none(),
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
                Some(_) => return Err(ProviderError::sdk(PROVIDER, "attach the instance device")(format!("device label {label} is already in use"))),
                None => {
                    settings.devices.insert(label.to_owned(), config);
                    true
                }
            }
        }
        InstanceChange::DetachVolume { label, pool, volume } => match (settings.devices.get(label), instance.expanded_devices.get(label)) {
            (Some(held), _) if devices::is_volume(held, pool, volume) => settings.devices.remove(label).is_some(),
            (None, None) => false,
            _ => return Err(ProviderError::sdk(PROVIDER, "detach the instance volume")(format!("{label} is inherited or no longer refers to {pool}/{volume}"))),
        },
    };
    if changed {
        let etag = etag.ok_or_else(|| ProviderError::sdk(PROVIDER, "compare the instance before update")("the provider omitted the instance ETag"))?;
        client.submit(client.request(Method::PUT, &["instances", name])?.header(IF_MATCH, etag).json(&settings)).await
    } else {
        Ok(None)
    }
}

pub(crate) fn owns(instance: &ObservedInstance, owner: Uuid) -> Result<(), ProviderError> {
    (instance.settings.config.get(OWNER_KEY).and_then(|value| value.parse::<Uuid>().ok()) == Some(owner))
        .ok_or_else(|| ProviderError::sdk(PROVIDER, "match the instance owner")(format!("{} does not belong to {owner}", instance.name)))
}

fn machine_name(owner: Uuid) -> String { format!("vm-{}", owner.simple()) }

fn require_deleted_disk(machine: MachineIdentity<'_>, disks: DiskRetention) -> Result<(), ProviderError> {
    (disks == DiskRetention::Delete).ok_or_else(|| ProviderError::configuration(PROVIDER, machine.id, "deleting an Incus instance deletes its root disk"))
}
