use core::future::ready;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::incus::{Project, VersionedResource};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Submission, Supplier};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request, Size, user_data};
use crate::disks::check_exclusive;
use crate::hardware::{Hardware, architecture};
use crate::images::incus::{ImageSource, launch_source};

// --- [MODULES] -------------------------------------------------------------------------

mod snapshots;

pub use snapshots::{InstanceSnapshot, SnapshotRequest, StatefulRestore};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Incus;

const CPU_LIMIT: &str = "limits.cpu";
const MEMORY_LIMIT: &str = "limits.memory";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Devices = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub remote: Option<Url>,
    pub network: Option<String>,
    pub profiles: Option<Vec<String>>,
    pub user: String,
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
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    state: State,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    snapshots: Vec<snapshots::Native>,
}

impl ObservedInstance {
    pub(crate) const fn devices(&mut self) -> &mut Devices { &mut self.settings.devices }

    fn immutable(&self) -> Result<String, ProviderError> { self.settings.config.get("volatile.uuid").cloned().ok_or_else(|| ProviderError::incomplete(PROVIDER, &self.name)) }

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

    fn observe(self) -> Result<Observation<Machine>, ProviderError> {
        let (immutable, owner, power) = (self.immutable()?, marked(&self.settings.config), self.power());
        let limited = self.expanded_config.get(MEMORY_LIMIT).and_then(|amount| amount.parse::<ByteSize>().ok()).map(|size| size.as_u64());
        let disks = self.expanded_devices.iter().filter(|(_, device)| field(device, "type") == Some("disk")).filter_map(|(label, device)| {
            let boot = field(device, "path") == Some("/");
            let id = field(device, "pool").zip(field(device, "source")).filter(|_| !boot).map(|(pool, source)| format!("{pool}/{}", volume_name(source)));
            let dependent = matches!(field(device, "dependent"), Some("true" | "1" | "yes" | "on"));
            let retention = if boot || dependent { DiskRetention::Delete } else { DiskRetention::Retain };
            (boot || id.is_some()).then(|| MachineDisk { id, interface: Some(label.clone()), retention, boot })
        });
        let interfaces = self.expanded_devices.iter().filter(|(_, device)| field(device, "type") == Some("nic")).map(|(id, _)| NetworkInterface { id: id.clone(), primary: false });
        let addresses = self.state.network.into_values().flat_map(|interface| interface.addresses).filter(|entry| entry.scope == "global").map(|entry| entry.address);
        let observed = Machine {
            state: self.status,
            power,
            size: self.kind,
            hardware: Hardware {
                vcpus: self.expanded_config.get(CPU_LIMIT).and_then(|count| count.parse().ok()).filter(|&count| count > 0),
                memory_bytes: limited.or_else(|| self.state.memory?.total.filter(|&bytes| bytes > 0)),
                architectures: vec![architecture(&self.settings.architecture)],
                ..Hardware::default()
            },
            disks: disks.collect(),
            interfaces: interfaces.collect(),
            public: Vec::new(),
            private: addresses.unique().collect(),
        };
        let name = Some(self.settings.description).filter(|text| !text.is_empty()).unwrap_or_else(|| self.name.clone());
        Ok(Observation { name: Some(name), location: member(&self.location), ..Observation::new(self.name, immutable, owner, power.is_settled(), observed) })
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
#[derive(Debug, Default, Deserialize)]
struct State {
    memory: Option<StateMemory>,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    network: BTreeMap<String, Interface>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
struct StateMemory {
    total: Option<u64>,
}

#[serde_as]
#[derive(Debug, Deserialize)]
struct Interface {
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default)]
    addresses: Vec<InterfaceAddress>,
}

#[derive(Debug, Deserialize)]
struct InterfaceAddress {
    address: IpAddr,
    scope: String,
}

// --- [MACHINES] ------------------------------------------------------------------------

#[async_trait]
impl Supplier<Machine> for Project {
    fn list(&self) -> Discovery<'_, Machine> { instances(self).and_then(|native| ready(native.observe())).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Machine>>, ProviderError> {
        let found = self.client.find::<ObservedInstance>(&["instances", &lookup.name("vm")], &[("recursion", "1")]).await?;
        found.map(|found| found.value.observe()).transpose()
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        request.boot.kind.is_none().ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the storage pool fixes the kind of a disk")))?;
        request
            .network
            .is_none_or(|network| !network.ip_forwarding)
            .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Incus does not configure guest forwarding through its network device")))?;
        let name = Lookup::Owner(owner).name("vm");
        let requested = launch.remote.as_ref().map_or_else(|| ImageSource::Local(&launch.image), |server| ImageSource::SimpleStreams { server, alias: &launch.image });
        let network = request.joins(PROVIDER, launch.network.as_deref(), |network| &network.network)?;
        let (source, image_profiles) = launch_source(self, requested).await?;
        let default = ["default".to_owned()];
        let profiles = launch.profiles.as_deref().or(image_profiles.as_deref()).unwrap_or(&default);
        let identity = [(format!("user.{}", Owner::KEY), owner.to_string()), ("cloud-init.user-data".to_owned(), user_data(&launch.user, request.public_key))];
        let config = identity.into_iter().chain(limits(request.size)?).collect::<BTreeMap<_, _>>();
        let devices = launch_devices(self, profiles, network, request.boot.bytes).await?;
        let body = json!({
            "name": name, "description": request.name, "type": "virtual-machine", "source": source, "config": config, "devices": devices, "profiles": profiles, "start": true
        });
        let operation = self.client.submit(Method::POST, &["instances"], None, Some(&body)).await?;
        Ok(Submission::new(name, operation))
    }

    async fn mark(&self, found: &Observation<Machine>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        edit(self, found, |instance| Ok(instance.settings.config.insert(format!("user.{}", Owner::KEY), owner.to_string()).is_none())).await
    }

    async fn apply(&self, found: &Observation<Machine>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(power) => {
                let action = match power {
                    Power::On => json!({ "action": "start" }),
                    Power::Off => json!({ "action": "stop" }),
                    Power::Cut => json!({ "action": "stop", "force": true }),
                };
                self.client.submit(Method::PUT, &["instances", id, "state"], None, Some(&action)).await
            }
            Change::Resize(size) =>
                edit(self, found, |instance| {
                    (instance.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("it changes size while stopped")))?;
                    let changes = limits(size)?.filter(|(key, value)| instance.expanded_config.get(key) != Some(value)).collect::<Vec<_>>();
                    let needs_update = !changes.is_empty();
                    instance.settings.config.extend(changes);
                    Ok(needs_update)
                })
                .await,
            Change::Retain(disposition) => {
                check_exclusive(self, found, Some(*disposition)).await?;
                edit(self, found, |instance| {
                    (instance.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("its disks' retention changes while it is stopped")))?;
                    let changed = found.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk));
                    changed
                        .into_iter()
                        .try_for_each(|disk| {
                            (!disk.boot).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Incus deletes the instance's root volume with the instance")))?;
                            let (label, (pool, name)) =
                                disk.interface.as_deref().zip(disk.id.as_deref().and_then(|volume| volume.split_once('/'))).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                            let device = instance.devices().get_mut(label).filter(|device| is_volume(device, pool, name));
                            let device = device.ok_or_else(|| PROVIDER.refuse(label, Refusal::Unsupported("the instance inherits this device from a profile")))?;
                            device.insert("dependent".to_owned(), (disposition.data == DiskRetention::Delete).to_string());
                            Ok(())
                        })
                        .map(|()| true)
                })
                .await
            }
        }
    }

    async fn delete(&self, found: &Observation<Machine>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_exclusive(self, found, None).await?;
        self.client.submit(Method::DELETE, &["instances", &found.identity.id], None, None::<&Value>).await
    }
}

pub async fn rebuild(project: &Project, machine: &Observation<Machine>, source: ImageSource<'_>) -> Result<Option<Operation>, ProviderError> {
    let id = &machine.identity.id;
    let (source, _) = launch_source(project, source).await?;
    let current = unchanged(project, machine).await?;
    (current.value.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("rebuilding it requires a stopped instance")))?;
    project.client.submit(Method::POST, &["instances", id, "rebuild"], None, Some(&json!({ "source": source }))).await
}

// --- [INSTANCES]

fn instances(project: &Project) -> BoxStream<'_, Result<ObservedInstance, ProviderError>> {
    let listed = async move { project.client.read::<Vec<ObservedInstance>>(&["instances"], &[("recursion", "2")]).await };
    listed.into_stream().map_ok(|rows| stream::iter(rows.into_iter().map(Ok))).try_flatten().boxed()
}

pub(crate) async fn native(project: &Project, id: &str) -> Result<Option<VersionedResource<ObservedInstance>>, ProviderError> { project.client.find(&["instances", id], &[]).await }

pub(crate) async fn unchanged(project: &Project, machine: &Observation<Machine>) -> Result<VersionedResource<ObservedInstance>, ProviderError> {
    let id = &machine.identity.id;
    let found = native(project, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    (found.value.immutable()? == machine.identity.immutable).then_some(found).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
}

pub(crate) async fn edit(project: &Project, machine: &Observation<Machine>, change: impl FnOnce(&mut ObservedInstance) -> Result<bool, ProviderError>) -> Result<Option<Operation>, ProviderError> {
    let VersionedResource { mut value, etag } = unchanged(project, machine).await?;
    if change(&mut value)? {
        let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, &machine.identity.id))?;
        project.client.submit(Method::PUT, &["instances", &machine.identity.id], Some(etag), Some(&value.settings)).await
    } else {
        Ok(None)
    }
}

pub(crate) fn marked(config: &BTreeMap<String, String>) -> Option<Owner> { Owner::among(config.iter().filter_map(|(key, value)| Some((key.strip_prefix("user.")?, value.as_str())))) }

pub(crate) fn member(location: &str) -> Location { Location { region: Some(location).filter(|name| !matches!(*name, "" | "none")).map(str::to_owned), zone: None } }

fn limits(size: &Size) -> Result<impl Iterator<Item = (String, String)> + use<>, ProviderError> {
    match size {
        Size::Limits { cpus, memory_bytes } =>
            Ok([cpus.map(|count| (CPU_LIMIT.to_owned(), count.to_string())), memory_bytes.map(|bytes| (MEMORY_LIMIT.to_owned(), format!("{bytes}B")))].into_iter().flatten()),
        Size::Named(name) => Err(PROVIDER.refuse(name, Refusal::Unsupported("Incus sizes an instance by its limits"))),
    }
}

// --- [DEVICES]

async fn launch_devices(project: &Project, profiles: &[String], network: Option<&str>, bytes: Option<NonZero<u64>>) -> Result<Devices, ProviderError> {
    #[serde_as]
    #[derive(Deserialize)]
    struct Profile {
        #[serde_as(as = "DefaultOnNull")]
        #[serde(default)]
        devices: Devices,
    }

    let loaded = join_all(profiles.iter().map(async |name| {
        let found = project.client.find::<Profile>(&["profiles", name], &[]).await?;
        found.map(|profile| profile.value.devices).ok_or_else(|| PROVIDER.refuse(name, "the project has no such profile"))
    }));
    let held = loaded.await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<Devices>();
    let root = match &project.pool {
        Some(pool) => assigned(&held, "root", ("type", "disk"), ("path", "/"), ("pool", pool))?,
        None => None,
    };
    let root = match (root, bytes) {
        (Some((label, device)), Some(bytes)) => Some((label, sized(device, bytes))),
        (None, Some(bytes)) => {
            let inherited = held.iter().find(|(_, device)| field(device, "path") == Some("/")).ok_or_else(|| PROVIDER.refuse("the root disk", "its size needs a storage pool"))?;
            Some((inherited.0.clone(), sized(inherited.1.clone(), bytes)))
        }
        (root, None) => root,
    };
    let interface = match network {
        Some(network) => assigned(&held, "network", ("type", "nic"), ("type", "nic"), ("network", network))?,
        None => None,
    };
    let has_seed = held.values().any(|device| device.get("source").is_some_and(|source| source == "cloud-init:config"));
    let seed = (!has_seed).then(|| (free_label(&held, "cloud-init"), device([("type", "disk"), ("source", "cloud-init:config")])));
    Ok([root, interface, seed].into_iter().flatten().collect())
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
        _ => Err(PROVIDER.refuse(role, "the profiles hold more than one such device and none uses the requested one")),
    }
}

fn free_label(devices: &Devices, role: &str) -> String {
    let numbered = (1..=devices.len()).map(|index| format!("{role}-{index}"));
    core::iter::once(role.to_owned()).chain(numbered).find_or_last(|label| !devices.contains_key(label)).unwrap_or_default()
}

fn device<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> BTreeMap<String, String> { entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

fn sized(mut device: BTreeMap<String, String>, bytes: NonZero<u64>) -> BTreeMap<String, String> {
    device.insert("size".to_owned(), format!("{bytes}B"));
    device
}

fn field<'device>(device: &'device BTreeMap<String, String>, name: &str) -> Option<&'device str> { device.get(name).map(String::as_str).filter(|value| !value.is_empty()) }

fn volume_name(source: &str) -> &str { source.split_once('/').map_or(source, |(volume, _)| volume) }

pub(crate) fn volume(pool: &str, name: &str) -> BTreeMap<String, String> { device([("type", "disk"), ("pool", pool), ("source", name)]) }

pub(crate) fn is_volume(held: &BTreeMap<String, String>, pool: &str, name: &str) -> bool {
    field(held, "type") == Some("disk") && field(held, "pool") == Some(pool) && field(held, "source").map(volume_name) == Some(name) && field(held, "path") != Some("/")
}
