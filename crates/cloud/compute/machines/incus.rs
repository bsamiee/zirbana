use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::{Client, VersionedResource};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{CreateRequest, DiskDisposition, DiskRetention, Instance, Machine, MachineDisk, MachineIdentity, MachineProvider, NetworkInterface, PowerState, Receipt};
use crate::cloud_init::user_data;
use crate::disks::Disk;
use crate::hardware::{Hardware, architecture};
use crate::images::incus::ImageSource;
use crate::offers::{self, Offer};
use crate::resource::{Lookup, Observation, Scope, recorded};

// --- [MODULES] -------------------------------------------------------------------------

mod snapshots;

pub use snapshots::InstanceSnapshot;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Incus;

pub(crate) const OWNER_KEY: &str = "user.owner";

const CPU_LIMIT: &str = "limits.cpu";
const MEMORY_LIMIT: &str = "limits.memory";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Devices = BTreeMap<String, BTreeMap<String, String>>;

// --- [PROJECTS]

#[derive(Debug, Clone)]
pub struct Project {
    pub client: Client,
    pub pool: Option<String>,
}

impl Project {
    pub(crate) async fn native(&self, lookup: Lookup<'_>) -> Result<Option<VersionedResource<ObservedInstance>>, ProviderError> {
        let name = name_of("vm", lookup);
        let found = self.client.find::<ObservedInstance>(&["instances", &name]).await?;
        match (&found, lookup) {
            (Some(found), _) if found.value.name != name => Err(refused(name, "Incus returned another instance")),
            (Some(found), Lookup::Owner(owner)) if found.value.owner()? != Some(owner) => Err(refused(name, "the instance with the derived name has another owner")),
            _ => Ok(found),
        }
    }

    pub(crate) async fn identified(&self, machine: MachineIdentity<'_>) -> Result<VersionedResource<ObservedInstance>, ProviderError> {
        let found = self.native(Lookup::Id(machine.id)).await?.ok_or_else(|| refused(machine.id, "it does not exist"))?;
        recorded(PROVIDER, Some(found.value.describe()?), (machine.id, machine.immutable), machine.owner)?;
        Ok(found)
    }

    pub(crate) async fn edit(&self, machine: MachineIdentity<'_>, change: impl FnOnce(&mut ObservedInstance) -> Result<bool, ProviderError>) -> Result<Option<Operation>, ProviderError> {
        let VersionedResource { mut value, etag } = self.identified(machine).await?;
        if change(&mut value)? {
            let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, machine.id))?;
            self.client.submit(Method::PUT, &["instances", machine.id], Some(etag), Some(&value.settings)).await
        } else {
            Ok(None)
        }
    }
}

#[async_trait(?Send)]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError> { self.native(lookup).await?.map(|found| found.value.describe()).transpose() }

    async fn disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { self.read_disk(lookup).await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

// --- [MACHINES]

#[derive(Debug, Clone)]
pub struct Machines {
    pub project: Project,
    pub limits: Limits,
    pub launch: Option<Launch>,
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

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub remote: Option<Url>,
    pub network: Option<String>,
    pub profiles: Option<Vec<String>>,
    pub user: String,
}

#[async_trait(?Send)]
impl MachineProvider for Machines {
    fn create_is_idempotent(&self) -> bool { true }

    fn scope(&self) -> &dyn Scope { &self.project }

    fn matches_size(&self, _: &str, hardware: &Hardware) -> bool {
        self.limits.cpus.is_none_or(|limit| hardware.vcpus == Some(limit.get())) && self.limits.memory_bytes.is_none_or(|limit| hardware.memory_bytes == Some(limit.get()))
    }

    async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let Some(VersionedResource { value: native, .. }) = self.project.native(Lookup::Id(id)).await? else { return Ok(None) };
        let Observation { identity, observed: Instance { size, hardware, power, .. }, .. } = native.describe()?;
        let state = match power {
            PowerState::Running => self.project.client.find::<State>(&["instances", id, "state"]).await?.map_or_default(|found| found.value),
            _ => State::default(),
        };
        let memory_bytes = hardware.memory_bytes.or_else(|| state.memory?.total.filter(|&bytes| bytes > 0));
        let addresses = state.network.into_values().flat_map(|interface| interface.addresses).filter(|entry| entry.scope == "global").map(|entry| entry.address);
        Ok(Some(Machine {
            id: identity.immutable,
            state: native.status,
            power,
            region: native.location,
            zone: None,
            size,
            hardware: Hardware { memory_bytes, architectures: vec![architecture(&native.settings.architecture)], ..hardware },
            public: Vec::new(),
            private: addresses.unique().collect(),
        }))
    }

    async fn offer(&self, at: Timestamp) -> Result<Offer, ProviderError> { offers::incus::read(self, at).await }

    async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError> {
        let launch = self.launch.as_ref().ok_or_else(|| refused(request.name, "creating an instance needs its launch settings"))?;
        let name = name_of("vm", Lookup::Owner(request.owner));
        let requested = launch.remote.as_ref().map_or_else(|| ImageSource::Local(&launch.image), |server| ImageSource::SimpleStreams { server, alias: &launch.image });
        let network = match (launch.network.as_deref(), request.network) {
            (_, Some(network)) if network.ip_forwarding => Err(refused(request.name, "Incus does not configure guest forwarding through its network device")),
            (Some(declared), Some(network)) if declared != network.network => Err(refused(request.name, "the declared network differs from the prepared one")),
            (declared, prepared) => Ok(prepared.map(|network| network.network.as_str()).or(declared)),
        }?;
        let (source, image_profiles) = self.project.launch_source(requested).await?;
        let default = ["default".to_owned()];
        let profiles = launch.profiles.as_deref().or(image_profiles.as_deref()).unwrap_or(&default);
        let identity = [(OWNER_KEY.to_owned(), request.owner.to_string()), ("cloud-init.user-data".to_owned(), user_data(&launch.user, request.public_key))];
        let config = identity.into_iter().chain(self.limits.config()).collect::<BTreeMap<_, _>>();
        let devices = self.project.launch_devices(profiles, network).await?;
        let body = json!({ "name": name, "type": "virtual-machine", "source": source, "config": config, "devices": devices, "profiles": profiles, "start": true });
        let operation = self.project.client.submit(Method::POST, &["instances"], None, Some(&body)).await?;
        Ok(Receipt::new(name, None, request.owner, operation))
    }

    async fn adopt(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.project.edit(machine.into(), |instance| Ok(instance.settings.config.insert(OWNER_KEY.to_owned(), owner.to_string()).is_none())).await
    }

    async fn set_power(&self, machine: &Observation<Instance>, running: bool, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let action = if running { "start" } else { "stop" };
        self.project.client.submit(Method::PUT, &["instances", &machine.identity.id, "state"], None, Some(&json!({ "action": action }))).await
    }

    async fn resize(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.project
            .edit(machine.into(), |instance| {
                (instance.power() == PowerState::Stopped).ok_or_else(|| refused(&machine.identity.id, "it changes size while stopped"))?;
                let changes = self.limits.config().filter(|(key, value)| instance.expanded_config.get(key) != Some(value)).collect::<Vec<_>>();
                let needs_update = !changes.is_empty();
                instance.settings.config.extend(changes);
                Ok(needs_update)
            })
            .await
    }

    async fn retain_disks(&self, machine: &Observation<Instance>, disposition: DiskDisposition, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.project
            .edit(machine.into(), |instance| {
                let live = instance.describe()?.observed;
                (live.power == PowerState::Stopped && live.disks == machine.observed.disks).ok_or_else(|| refused(&machine.identity.id, "the machine or its devices changed before retirement"))?;
                live.disks
                    .iter()
                    .filter(|disk| disk.retention != disposition.for_disk(disk))
                    .try_for_each(|disk| {
                        (!disk.boot).ok_or_else(|| refused(&machine.identity.id, "Incus deletes the instance's root volume with the instance"))?;
                        let (label, identity) = disk.interface.as_deref().zip(disk.id.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &machine.identity.id))?;
                        let (pool, name) = identity.split_once('/').ok_or_else(|| ProviderError::incomplete(PROVIDER, label))?;
                        let device =
                            instance.devices().get_mut(label).filter(|device| is_volume(device, pool, name)).ok_or_else(|| refused(label, "the instance inherits this device from a profile"))?;
                        device.insert("dependent".to_owned(), (disposition.data == DiskRetention::Delete).to_string());
                        Ok(())
                    })
                    .map(|()| true)
            })
            .await
    }

    async fn delete(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.project.client.submit(Method::DELETE, &["instances", &machine.identity.id], None, None::<&Value>).await
    }
}

impl Machines {
    pub async fn rebuild(&self, machine: MachineIdentity<'_>, source: ImageSource<'_>) -> Result<Option<Operation>, ProviderError> {
        machine.owner.ok_or_else(|| refused(machine.id, "rebuilding it requires its recorded owner"))?;
        let (source, _) = self.project.launch_source(source).await?;
        let instance = self.project.identified(machine).await?;
        (instance.value.power() == PowerState::Stopped).ok_or_else(|| refused(machine.id, "rebuilding it requires a stopped instance"))?;
        self.project.client.submit(Method::POST, &["instances", machine.id, "rebuild"], None, Some(&json!({ "source": source }))).await
    }
}

// --- [ANSWERS]

#[serde_as]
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
    #[serde_as(as = "DefaultOnNull")]
    expanded_config: BTreeMap<String, String>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    pub(crate) expanded_devices: Devices,
}

impl ObservedInstance {
    fn owner(&self) -> Result<Option<Uuid>, ProviderError> { owner(&self.settings.config) }

    pub(crate) const fn devices(&mut self) -> &mut Devices { &mut self.settings.devices }

    const fn power(&self) -> PowerState {
        match self.status_code {
            102 => PowerState::Stopped,
            103 | 111 | 113 => PowerState::Running,
            101 | 105 | 106 => PowerState::Starting,
            104 | 107..=109 => PowerState::Stopping,
            110 => PowerState::Suspended,
            _ => PowerState::Unknown,
        }
    }

    fn describe(&self) -> Result<Observation<Instance>, ProviderError> {
        let immutable = self.settings.config.get("volatile.uuid").and_then(|id| id.parse::<Uuid>().ok()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &self.name))?;
        let power = self.power();
        let vcpus = self.expanded_config.get(CPU_LIMIT).and_then(|count| count.parse().ok()).filter(|&count| count > 0);
        let memory_bytes = self.expanded_config.get(MEMORY_LIMIT).and_then(|amount| amount.parse::<ByteSize>().ok()).map(|size| size.as_u64());
        let disks = self.expanded_devices.iter().filter(|(_, device)| field(device, "type") == Some("disk")).filter_map(|(label, device)| {
            let boot = field(device, "path") == Some("/");
            let id = field(device, "pool").zip(field(device, "source")).filter(|_| !boot).map(|(pool, source)| format!("{pool}/{}", volume_name(source)));
            let dependent = matches!(field(device, "dependent"), Some("true" | "1" | "yes" | "on"));
            let retention = if boot || dependent { DiskRetention::Delete } else { DiskRetention::Retain };
            (boot || id.is_some()).then(|| MachineDisk { id, interface: Some(label.clone()), retention, boot })
        });
        let interfaces = self.expanded_devices.iter().filter(|(_, device)| field(device, "type") == Some("nic")).map(|(id, _)| NetworkInterface { id: id.clone(), primary: false });
        let hardware = Hardware { vcpus, memory_bytes, ..Hardware::default() };
        let observed = Instance { size: self.kind.clone(), hardware, power, disks: disks.collect(), interfaces: interfaces.collect() };
        Ok(Observation::new(&self.name, immutable.to_string(), self.owner()?, matches!(power, PowerState::Running | PowerState::Stopped), observed))
    }
}

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Settings {
    architecture: String,
    #[serde_as(as = "DefaultOnNull")]
    config: BTreeMap<String, String>,
    #[serde_as(as = "DefaultOnNull")]
    devices: Devices,
    description: String,
    ephemeral: bool,
    #[serde_as(as = "DefaultOnNull")]
    profiles: Vec<String>,
    stateful: bool,
}

#[serde_as]
#[derive(Default, Deserialize)]
struct State {
    memory: Option<StateMemory>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    network: BTreeMap<String, Interface>,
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
    address: IpAddr,
    scope: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn name_of(kind: &str, lookup: Lookup<'_>) -> String {
    match lookup {
        Lookup::Id(name) => name.to_owned(),
        Lookup::Owner(owner) => format!("{kind}-{}", owner.simple()),
    }
}

pub(crate) fn refused(resource: impl core::fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }

pub(crate) fn owner(config: &BTreeMap<String, String>) -> Result<Option<Uuid>, ProviderError> {
    config.get(OWNER_KEY).map(|mark| mark.parse().map_err(ProviderError::sdk(PROVIDER, "decode the Incus owner"))).transpose()
}

impl Project {
    pub(super) async fn launch_devices(&self, profiles: &[String], network: Option<&str>) -> Result<Devices, ProviderError> {
        #[serde_as]
        #[derive(Deserialize)]
        struct Profile {
            #[serde_as(as = "DefaultOnNull")]
            #[serde(default)]
            devices: Devices,
        }

        let loaded = join_all(profiles.iter().map(async |name| {
            let found = self.client.find::<Profile>(&["profiles", name]).await?;
            found.map(|profile| profile.value.devices).ok_or_else(|| refused(name, "the project has no such profile"))
        }));
        let held = loaded.await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<Devices>();
        let root = match &self.pool {
            Some(pool) => assigned(&held, "root", ("type", "disk"), ("path", "/"), ("pool", pool))?,
            None => None,
        };
        let interface = match network {
            Some(network) => assigned(&held, "network", ("type", "nic"), ("type", "nic"), ("network", network))?,
            None => None,
        };
        let has_seed = held.values().any(|device| device.get("source").is_some_and(|source| source == "cloud-init:config"));
        let seed = (!has_seed).then(|| (free_label(&held, "cloud-init"), device([("type", "disk"), ("source", "cloud-init:config")])));
        Ok([root, interface, seed].into_iter().flatten().collect())
    }
}

fn assigned(held: &Devices, role: &str, kind: (&str, &str), mark: (&str, &str), wanted: (&str, &str)) -> Result<Option<(String, BTreeMap<String, String>)>, ProviderError> {
    let has = |device: &BTreeMap<String, String>, (key, value): (&str, &str)| device.get(key).is_some_and(|actual| actual == value);
    let matching = held.iter().filter(|(_, device)| has(device, kind) && has(device, mark)).collect::<Vec<_>>();
    match matching.as_slice() {
        devices if devices.iter().any(|(_, device)| has(device, wanted)) => Ok(None),
        [] => Ok(Some((free_label(held, role), device([kind, mark, wanted])))),
        [(label, found)] => {
            let kept = found.iter().filter(|(key, _)| !matches!(key.as_str(), "nictype" | "parent")).map(|(key, value)| (key.as_str(), value.as_str()));
            Ok(Some(((*label).clone(), device(kept.chain([wanted])))))
        }
        _ => Err(refused(role, "the profiles hold more than one such device and none uses the requested one")),
    }
}

fn free_label(devices: &Devices, role: &str) -> String {
    let numbered = (1..=devices.len()).map(|index| format!("{role}-{index}"));
    core::iter::once(role.to_owned()).chain(numbered).find_or_last(|label| !devices.contains_key(label)).unwrap_or_default()
}

fn device<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> BTreeMap<String, String> { entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

fn field<'device>(device: &'device BTreeMap<String, String>, name: &str) -> Option<&'device str> { device.get(name).map(String::as_str).filter(|value| !value.is_empty()) }

fn volume_name(source: &str) -> &str { source.split_once('/').map_or(source, |(volume, _)| volume) }

pub(crate) fn volume(pool: &str, name: &str) -> BTreeMap<String, String> { device([("type", "disk"), ("pool", pool), ("source", name)]) }

pub(crate) fn is_volume(held: &BTreeMap<String, String>, pool: &str, name: &str) -> bool {
    field(held, "type") == Some("disk") && field(held, "pool") == Some(pool) && field(held, "source").map(volume_name) == Some(name) && field(held, "path") != Some("/")
}
