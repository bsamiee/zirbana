use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Project};
use zirbana_accounts::rest::{Kind, Rest};
use zirbana_accounts::{Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Submission};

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

pub(crate) type Properties = BTreeMap<String, String>;

pub(crate) type Devices = BTreeMap<String, Properties>;

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub remote: Option<Url>,
    pub network: Option<String>,
    pub profiles: Option<Vec<String>>,
    pub user: String,
}

#[derive(Deserialize)]
pub(crate) struct Instance {
    location: String,
    status_code: u16,
    status: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    settings: Settings,
    expanded_config: Option<Properties>,
    pub(crate) expanded_devices: Option<Devices>,
    state: Option<State>,
}

impl Instance {
    pub(crate) fn device(&self, label: &str) -> Option<&Properties> { self.expanded_devices.as_ref()?.get(label) }

    pub(crate) fn devices(&mut self) -> &mut Devices { self.settings.devices.get_or_insert_default() }

    fn immutable(&self) -> Option<String> { self.settings.config.as_ref()?.get("volatile.uuid").cloned() }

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
}

#[derive(PartialEq, Clone, Serialize, Deserialize)]
struct Settings {
    architecture: String,
    config: Option<Properties>,
    devices: Option<Devices>,
    description: String,
    ephemeral: bool,
    profiles: Option<Vec<String>>,
    stateful: bool,
}

#[derive(Default, Deserialize)]
struct State {
    memory: Option<Memory>,
    network: Option<BTreeMap<String, Interface>>,
}

#[derive(Deserialize)]
struct Memory {
    total: Option<u64>,
}

#[derive(Deserialize)]
struct Interface {
    addresses: Option<Vec<InterfaceAddress>>,
}

#[derive(Deserialize)]
struct InterfaceAddress {
    address: IpAddr,
    scope: String,
}

// --- [MACHINES] ------------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Machine {
    const ENDPOINT: Endpoint = Endpoint { names: &["instances"], query: &[("recursion", "1")] };

    fn id(_: &Project, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Lookup::Owner(owner).name("vm").into_owned())) }

    async fn observe(_: &Project, id: String, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let instance = PROVIDER.decode::<Instance>(native)?;
        let (immutable, power) = (instance.immutable().ok_or_else(|| ProviderError::incomplete(PROVIDER, &id))?, instance.power());
        let (config, devices, state) = (instance.expanded_config.unwrap_or_default(), instance.expanded_devices.unwrap_or_default(), instance.state.unwrap_or_default());
        let of_kind = |kind| devices.iter().filter(move |(_, device)| field(device, "type") == Some(kind));
        let disks = of_kind("disk").filter_map(|(label, device)| {
            let boot = field(device, "path") == Some("/");
            let volume = field(device, "pool").zip(field(device, "source")).filter(|_| !boot).map(|(pool, source)| format!("{pool}/{}", volume_name(source)));
            let dependent = matches!(field(device, "dependent"), Some("true" | "1" | "yes" | "on"));
            let retention = if boot || dependent { DiskRetention::Delete } else { DiskRetention::Retain };
            (boot || volume.is_some()).then(|| MachineDisk { id: volume, interface: Some(label.clone()), retention, boot })
        });
        let addresses = state.network.into_iter().flat_map(BTreeMap::into_values).filter_map(|interface| interface.addresses).flatten();
        let limited = config.get(MEMORY_LIMIT).and_then(|amount| amount.parse::<ByteSize>().ok()).map(|size| size.as_u64());
        let observed = Self {
            state: instance.status,
            power,
            size: instance.kind,
            hardware: Hardware {
                vcpus: config.get(CPU_LIMIT).and_then(|count| count.parse().ok()).filter(|&count| count > 0),
                memory_bytes: limited.or_else(|| state.memory?.total.filter(|&bytes| bytes > 0)),
                architectures: vec![architecture(&instance.settings.architecture)],
                ..Hardware::default()
            },
            disks: disks.collect(),
            interfaces: of_kind("nic").map(|(label, _)| NetworkInterface { id: label.clone(), primary: false }).collect(),
            public: Vec::new(),
            private: addresses.filter(|entry| entry.scope == "global").map(|entry| entry.address).unique().collect(),
        };
        let name = Some(instance.settings.description).filter(|text| !text.is_empty()).unwrap_or_else(|| id.clone());
        let owner = marked(instance.settings.config.as_ref());
        Ok(Some(Observation { name: Some(name), location: member(&instance.location), ..Observation::new(id, immutable, owner, power.is_settled(), observed) }))
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        request.boot.kind.is_none().ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the storage pool fixes the kind of a disk")))?;
        let forwards = request.network.is_some_and(|network| network.ip_forwarding);
        (!forwards).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Incus does not configure guest forwarding through its network device")))?;
        let requested = launch.remote.as_ref().map_or_else(|| ImageSource::Local(&launch.image), |server| ImageSource::SimpleStreams { server, alias: &launch.image });
        let network = request.joins(PROVIDER, launch.network.as_deref(), |network| &network.network)?;
        let (source, image_profiles) = launch_source(project, requested).await?;
        let profiles = launch.profiles.clone().or(image_profiles).unwrap_or_else(|| vec!["default".to_owned()]);
        let identity = [(mark_key(), owner.to_string()), ("cloud-init.user-data".to_owned(), user_data(&launch.user, request.public_key))];
        let name = Lookup::Owner(owner).name("vm").into_owned();
        let body = json!({
            "name": name,
            "description": request.name,
            "type": "virtual-machine",
            "source": source,
            "config": identity.into_iter().chain(limits(request.size)?).collect::<Properties>(),
            "devices": launch_devices(project, &profiles, network, request.boot.bytes).await?,
            "profiles": profiles,
            "start": true,
        });
        project.post::<Self>(name, body).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        edit(project, found, |instance| {
            instance.settings.config.get_or_insert_default().insert(mark_key(), owner.to_string());
            Ok(())
        })
        .await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(power) => {
                let action = match power {
                    Power::On => json!({ "action": "start" }),
                    Power::Off => json!({ "action": "stop" }),
                    Power::Cut => json!({ "action": "stop", "force": true }),
                };
                project.client.submit(Method::PUT, &["instances", id, "state"], None, Some(action)).await
            }
            Change::Resize(size) =>
                edit(project, found, |instance| {
                    instance.settings.config.get_or_insert_default().extend(limits(size)?);
                    Ok(())
                })
                .await,
            Change::Retain(disposition) => {
                check_exclusive(project, found, Some(*disposition)).await?;
                (found.observed.power == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("its disks' retention changes while it is stopped")))?;
                edit(project, found, |instance| {
                    found.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk)).try_for_each(|disk| {
                        (!disk.boot).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Incus deletes the instance's root volume with the instance")))?;
                        let (label, volume) = disk.interface.as_deref().zip(disk.id.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                        let device = instance.devices().get_mut(label).filter(|device| is_volume(device, volume));
                        let device = device.ok_or_else(|| PROVIDER.refuse(label, Refusal::Unsupported("the instance inherits this device from a profile")))?;
                        device.insert("dependent".to_owned(), (disposition.data == DiskRetention::Delete).to_string());
                        Ok(())
                    })
                })
                .await
            }
        }
    }

    async fn delete(project: &Project, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_exclusive(project, found, None).await?;
        project.erase(<Self as Kind<Project>>::ENDPOINT, &found.identity.id, None, request).await
    }
}

pub async fn rebuild(project: &Project, machine: &Observation<Machine>, source: ImageSource<'_>) -> Result<Option<Operation>, ProviderError> {
    let id = &machine.identity.id;
    let (source, _) = launch_source(project, source).await?;
    let (current, _) = project.unchanged(machine, Instance::immutable).await?;
    (current.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(id, Refusal::State("rebuilding it requires a stopped instance")))?;
    project.client.submit(Method::POST, &["instances", id, "rebuild"], None, Some(json!({ "source": source }))).await
}

pub(crate) async fn edit(project: &Project, machine: &Observation<Machine>, change: impl FnOnce(&mut Instance) -> Result<(), ProviderError>) -> Result<Option<Operation>, ProviderError> {
    let (mut instance, etag) = project.unchanged(machine, Instance::immutable).await?;
    let held = instance.settings.clone();
    change(&mut instance)?;
    if instance.settings == held { Ok(None) } else { project.client.submit(Method::PUT, &["instances", &machine.identity.id], Some(etag), Some(json!(instance.settings))).await }
}

// --- [PROPERTIES]

pub(crate) fn mark_key() -> String { format!("user.{}", Owner::KEY) }

pub(crate) fn marked(config: Option<&Properties>) -> Option<Owner> { Owner::among(config?.iter().filter_map(|(key, value)| Some((key.strip_prefix("user.")?, value.as_str())))) }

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
    #[derive(Deserialize)]
    struct Profile {
        devices: Option<Devices>,
    }

    let loaded = join_all(profiles.iter().map(async |name| {
        let found = project.client.find::<Profile>(&["profiles", name], &[]).await?;
        found.map(|profile| profile.devices.unwrap_or_default()).ok_or_else(|| PROVIDER.refuse(name, "the project has no such profile"))
    }));
    let held = loaded.await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<Devices>();
    let has_pool = project.pool.is_some() || bytes.is_none() || held.values().any(|device| field(device, "path") == Some("/"));
    has_pool.ok_or_else(|| PROVIDER.refuse("the root disk", "its size needs a storage pool"))?;
    let root = [("pool", project.pool.clone()), ("size", bytes.map(|bytes| format!("{bytes}B")))];
    let root = overridden(&held, "root", &[("type", "disk"), ("path", "/")], root)?;
    let interface = overridden(&held, "network", &[("type", "nic")], [("network", network.map(str::to_owned))])?;
    let has_seed = held.values().any(|device| field(device, "source") == Some("cloud-init:config"));
    let seed = (!has_seed).then(|| (free_label(&held, "cloud-init"), device([("type", "disk"), ("source", "cloud-init:config")])));
    Ok([root, interface, seed].into_iter().flatten().collect())
}

fn overridden(held: &Devices, role: &str, kind: &[(&str, &str)], wanted: impl IntoIterator<Item = (&'static str, Option<String>)>) -> Result<Option<(String, Properties)>, ProviderError> {
    let wanted = wanted.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect::<Properties>();
    let matching = held.iter().filter(|(_, device)| kind.iter().all(|&(key, value)| field(device, key) == Some(value))).collect::<Vec<_>>();
    match matching.as_slice() {
        devices if wanted.is_empty() || devices.iter().any(|(_, device)| wanted.iter().all(|(key, value)| device.get(key) == Some(value))) => Ok(None),
        [] => Ok(Some((free_label(held, role), device(kind.iter().copied()).into_iter().chain(wanted).collect()))),
        [(label, found)] => {
            let kept = found.iter().filter(|(key, _)| !matches!(key.as_str(), "nictype" | "parent")).map(|(key, value)| (key.clone(), value.clone()));
            Ok(Some(((*label).clone(), kept.chain(wanted).collect())))
        }
        _ => Err(PROVIDER.refuse(role, "the profiles hold more than one such device and none uses the requested one")),
    }
}

fn free_label(devices: &Devices, role: &str) -> String {
    let numbered = (1..=devices.len()).map(|index| format!("{role}-{index}"));
    core::iter::once(role.to_owned()).chain(numbered).find_or_last(|label| !devices.contains_key(label)).unwrap_or_default()
}

fn device<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> Properties { entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

fn field<'device>(device: &'device Properties, name: &str) -> Option<&'device str> { device.get(name).map(String::as_str).filter(|value| !value.is_empty()) }

fn volume_name(source: &str) -> &str { source.split_once('/').map_or(source, |(volume, _)| volume) }

pub(crate) fn volume(id: &str) -> Properties {
    let (pool, name) = id.split_once('/').unwrap_or_default();
    device([("type", "disk"), ("pool", pool), ("source", name)])
}

pub(crate) fn is_volume(held: &Properties, id: &str) -> bool {
    let named = field(held, "pool").zip(field(held, "source").map(volume_name));
    field(held, "type") == Some("disk") && named.is_some() && named == id.split_once('/') && field(held, "path") != Some("/")
}
