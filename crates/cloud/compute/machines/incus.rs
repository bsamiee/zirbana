use core::{future::ready, net::IpAddr};
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::{OptionFuture, join};
use futures::{TryStreamExt, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Member, MemberStatus, Native, Project, Row, Status};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Submission};

use self::devices::{Devices, Properties, Volume};
use super::{AttachedDisks, Change, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Recovery, Request, Size};
use crate::hardware::{Hardware, architecture};
use crate::health::{Event, EventKind, Health, Monitor, Report};
use crate::logins::Logins;
use crate::orders::Orders;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod devices;
mod snapshots;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Incus;

const CPU_LIMIT: &str = "limits.cpu";
const MEMORY_LIMIT: &str = "limits.memory";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: String,
    pub remote: Option<Url>,
    pub network: Option<String>,
    pub profiles: Option<Vec<String>>,
    pub user: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
enum InstanceType {
    Container,
    VirtualMachine,
}

#[derive(Deserialize)]
pub(crate) struct Instance {
    location: String,
    #[serde(rename = "status_code")]
    status: Status,
    #[serde(rename = "type")]
    kind: InstanceType,
    #[serde(flatten)]
    pub(crate) settings: Settings,
    expanded_config: Option<Properties>,
    expanded_devices: Option<Devices>,
    last_used_at: Option<Timestamp>,
    state: Option<State>,
}

impl Instance {
    pub(crate) fn device(&self, label: &str) -> Option<&Properties> { self.expanded_devices.as_ref()?.get(label) }

    fn member(&self) -> Option<&str> { Some(self.location.as_str()).filter(|name| !matches!(*name, "" | "none")) }

    fn guest(&self) -> Health {
        let has_agent = self.state.as_ref().and_then(|state| state.processes).is_some_and(|processes| processes >= 0);
        match self.status {
            Status::Ready => Health::Healthy,
            Status::Running if has_agent => Health::Healthy,
            Status::Error if self.settings.config.is_some() => Health::Impaired { since: None, reason: Some("its QEMU process does not answer".to_owned()) },
            _ => Health::Undetermined,
        }
    }

    const fn power(&self) -> PowerState {
        match self.status {
            Status::Stopped if self.settings.stateful => PowerState::Suspended,
            Status::Stopped => PowerState::Stopped,
            Status::Running | Status::Ready => PowerState::Running,
            Status::Frozen => PowerState::Paused,
            _ => PowerState::Unknown,
        }
    }

    fn evacuated_from(&self) -> Option<(&str, Timestamp)> {
        let origin = self.settings.config.as_ref()?.text("volatile.evacuate.origin")?;
        (self.status == Status::Stopped).then_some(origin).zip(self.last_used_at.filter(|at| *at > Timestamp::UNIX_EPOCH))
    }

    fn observed(self, id: &str) -> Result<Observation<Machine>, ProviderError> {
        (self.kind == InstanceType::VirtualMachine).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("it is a container. Name a virtual machine")))?;
        let (identified, power) = (self.identified(id)?, self.power());
        let (config, devices, state) = (self.expanded_config.unwrap_or_default(), self.expanded_devices.unwrap_or_default(), self.state.unwrap_or_default());
        let disks = devices.iter().filter_map(|(label, device)| {
            let (boot, volume) = (device.is_root(), device.volume().map(|volume| volume.to_string()));
            let retention = if boot || device.is_on("dependent") { DiskRetention::Delete } else { DiskRetention::Retain };
            (boot || volume.is_some()).then(|| MachineDisk { id: volume, interface: Some(label.clone()), retention, boot })
        });
        let cards = || devices.iter().filter(|(_, device)| device.is_card());
        let hardware_addresses = cards().map(|(label, card)| card.text("hwaddr").or_else(|| config.text(&format!("volatile.{label}.hwaddr")))).collect::<Option<Vec<_>>>();
        let is_attached = |interface: &Interface| hardware_addresses.as_ref().is_none_or(|addresses| addresses.iter().any(|address| address.eq_ignore_ascii_case(&interface.hwaddr)));
        let assigned = state.network.into_iter().flat_map(BTreeMap::into_values).filter(is_attached).filter_map(|interface| interface.addresses).flatten();
        let (public, private) = assigned.filter(|entry| entry.scope == AddressScope::Global).map(|entry| entry.address).unique().partition(IpAddr::is_global);
        let limit = config.text(MEMORY_LIMIT).unwrap_or("1GiB").parse::<ByteSize>().ok().map(|size| size.as_u64());
        let machine = Machine {
            state: self.status.to_string(),
            power,
            lifecycle: if self.settings.ephemeral { Lifecycle::Ephemeral } else { Lifecycle::Persistent { local: LocalStorage::None } },
            size: Some(self.kind.to_string()),
            hardware: Hardware {
                vcpus: vcpus(config.text(CPU_LIMIT).unwrap_or("1")),
                memory_bytes: limit.or_else(|| state.memory?.total.filter(|&bytes| bytes > 0)),
                architectures: vec![architecture(&self.settings.architecture)],
                ..Hardware::default()
            },
            disks: disks.collect(),
            interfaces: cards().map(|(label, _)| NetworkInterface { id: label.clone(), primary: false }).collect(),
            public,
            private,
            ..
        };
        let name = Some(self.settings.description).filter(|text| !text.is_empty()).unwrap_or_else(|| id.to_owned());
        Ok(Observation { name: Some(name), ..identified.map(|()| machine) })
    }
}

impl Native<Machine> for Instance {
    fn identified(&self, id: &str) -> Result<Observation<()>, ProviderError> {
        let config = self
            .settings
            .config
            .as_ref()
            .ok_or_else(|| PROVIDER.refuse(format_args!("{id} on cluster member {}", self.location), Refusal::State("the member does not answer, and its instances can still run")))?;
        let immutable = config.text("volatile.uuid").ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        Ok(Observation { location: member(&self.location), ..Observation::new(id, immutable, config.owner(), self.power().is_settled(), ()) })
    }
}

#[derive(PartialEq, Clone, Serialize, Deserialize)]
pub(crate) struct Settings {
    architecture: String,
    config: Option<Properties>,
    devices: Option<Devices>,
    description: String,
    ephemeral: bool,
    profiles: Option<Vec<String>>,
    stateful: bool,
}

impl Settings {
    fn configured(self, entries: impl IntoIterator<Item = (String, String)>) -> Self { Self { config: Some(self.config.unwrap_or_default().with(entries)), ..self } }

    pub(crate) fn attached(self, label: &str, device: Properties) -> Self { Self { devices: Some(self.devices.unwrap_or_default().with(label, device)), ..self } }

    pub(crate) fn detached(self, label: &str) -> Option<Self> { Some(Self { devices: Some(self.devices?.without(label)?), ..self }) }
}

#[derive(Default, Deserialize)]
struct State {
    memory: Option<Memory>,
    network: Option<BTreeMap<String, Interface>>,
    processes: Option<i64>,
}

#[derive(Deserialize)]
struct Memory {
    total: Option<u64>,
}

#[derive(Deserialize)]
struct Interface {
    hwaddr: String,
    addresses: Option<Vec<InterfaceAddress>>,
}

#[derive(Deserialize)]
struct InterfaceAddress {
    address: IpAddr,
    scope: AddressScope,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AddressScope {
    Global,
    #[serde(other)]
    Host,
}

#[derive(Deserialize)]
struct Profile {
    name: String,
    devices: Option<Devices>,
}

#[derive(Deserialize)]
struct LaunchImage {
    fingerprint: String,
    #[serde(rename = "type")]
    kind: InstanceType,
    profiles: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Alias {
    target: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Machine {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["instances"], query: &[("recursion", "1")] };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn id(_: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Owner::name("vm", owner))) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> {
        project.client.rows(vec!["instances"], Some(format!("type eq {}", InstanceType::VirtualMachine)))
    }

    async fn fetch(project: &Project, id: &str) -> Result<Option<Row>, ProviderError> {
        match project.fetch(<Self as Kind<Project>>::ENDPOINT, id).await {
            Err(error) if error.status().is_some_and(|status| status.is_server_error()) => row(project, id).await.ok().flatten().map(Some).ok_or(error),
            row => row,
        }
    }

    async fn observe(project: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let instance = PROVIDER.decode::<Instance>(native)?;
        let former = OptionFuture::from(instance.evacuated_from().map(|(origin, started)| former_host(project, &instance.location, origin, started))).await.flatten();
        let is_settled = instance.status != Status::Stopped || stays_off(project, &id).await?;
        let machine = instance.observed(&id)?;
        Ok(Observation { ready: machine.ready && is_settled, ..machine.map(|observed| Self { recovery: former.map(Recovery::FormerHost), ..observed }) })
    }

    async fn find_order(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { project.ordered(&Owner::name("vm", owner)).await }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        request.boot.kind.is_none().ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the storage pool fixes the kind of a disk")))?;
        let network = request.resolve_network_reference(PROVIDER, launch.network.as_deref(), |network| &network.network)?;
        let limits = limits(request.size)?;
        let body = async {
            let profiles = project.client.read::<Vec<Profile>>(&["profiles"], &[("recursion", "1")]);
            let (launched, profiles) = join(launch_source(project, &launch.image, launch.remote.as_ref()), profiles).await;
            let ((source, imaged), profiles) = (launched?, profiles?);
            let names = launch.profiles.clone().or(imaged).unwrap_or_else(|| vec!["default".to_owned()]);
            let selected = names.iter().map(|name| profiles.iter().find(|profile| profile.name == *name).ok_or_else(|| PROVIDER.refuse(name, "the project has no such profile")));
            let inherited = selected.map_ok(|profile| profile.devices.clone().unwrap_or_default()).collect::<Result<Vec<_>, _>>()?;
            let identity = [Properties::mark(owner), ("cloud-init.user-data".to_owned(), request.user_data(&launch.user))];
            Ok::<_, ProviderError>(json!({
                "name": Owner::name("vm", owner),
                "description": request.name,
                "type": InstanceType::VirtualMachine,
                "source": source,
                "config": Properties::default().with(identity.into_iter().chain(limits)),
                "devices": Devices::merged(inherited).launch(project.pool.as_deref(), network, &request, owner)?,
                "profiles": names,
                "start": true,
            }))
        };
        project.order::<Self>(Owner::name("vm", owner), body).await
    }

    async fn mark(project: &Project, machine: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        edit(project, machine, |instance| Ok(instance.settings.clone().configured([Properties::mark(owner)]))).await
    }

    async fn apply(project: &Project, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        match change {
            Change::Power(Power::On) if machine.observed.power == PowerState::Paused => act(project, id, "unfreeze", false).await,
            Change::Power(Power::On) => act(project, id, "start", false).await,
            Change::Power(Power::Off) if machine.observed.power == PowerState::Suspended => act(project, id, "start", false).await,
            Change::Power(Power::Off) => act(project, id, "stop", false).await,
            Change::Power(Power::Cut) => act(project, id, "stop", true).await,
            Change::Resize(size) => {
                let limits = limits(size)?;
                edit(project, machine, |instance| Ok(instance.settings.clone().configured(limits))).await
            }
            Change::Retain(disposition) => {
                project.check_exclusive(machine, Some(*disposition)).await?;
                edit(project, machine, |instance| {
                    let mut changed = machine.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk));
                    changed.try_fold(instance.settings.clone(), |settings, disk| {
                        (!disk.boot).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Incus deletes the instance's root volume with the instance")))?;
                        let (label, volume) = disk.interface.as_deref().zip(disk.id.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                        let volume = Volume::of(volume)?;
                        let device = instance.device(label).filter(|device| device.volume() == Some(volume)).cloned();
                        let device = device.ok_or_else(|| PROVIDER.refuse(label, "the device no longer holds this volume"))?;
                        Ok(settings.attached(label, device.with([("dependent".to_owned(), (disposition.data == DiskRetention::Delete).to_string())])))
                    })
                })
                .await
            }
        }
    }

    async fn check_removal(project: &Project, machine: &Observation<Self>) -> Result<(), ProviderError> { project.check_exclusive(machine, None).await }

    async fn delete(project: &Project, machine: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        match (machine.observed.lifecycle, machine.observed.power) {
            (Lifecycle::Ephemeral, power) if power != PowerState::Stopped => act(project, &machine.identity.id, "stop", true).await,
            _ => project.erase(<Self as Kind<Project>>::ENDPOINT, machine, request).await,
        }
    }
}

impl Logins<Machine> for Project {}

#[async_trait]
impl Monitor<Machine> for Project {
    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let id = &machine.identity.id;
        let Row { native, .. } = row(self, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let instance = PROVIDER.decode::<Instance>(native)?;
        let guest = instance.guest();
        let Some(name) = instance.member() else { return Ok(Report { host: Health::Healthy, guest, .. }) };
        let Member { status, message, .. } = self.client.member(name).await?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Absent))?;
        Ok(match status {
            MemberStatus::Online => Report { host: Health::Healthy, guest, events: Some(Vec::new()), .. },
            MemberStatus::Offline => Report { host: Health::Impaired { since: None, reason: Some(message) }, guest, .. },
            MemberStatus::Evacuated | MemberStatus::Evacuating | MemberStatus::Restoring => {
                let maintenance = Event { kind: EventKind::Maintenance, description: Some(message), .. };
                Report { host: Health::Undetermined, guest, events: Some(vec![maintenance]), .. }
            }
            MemberStatus::Other => Report { host: Health::Undetermined, guest, .. },
        })
    }
}

impl Orders<Machine> for Project {}

async fn act(project: &Project, id: &str, action: &str, force: bool) -> Result<Option<Operation>, ProviderError> {
    project.client.submit(Method::PUT, &["instances", id, "state"], None, Some(json!({ "action": action, "force": force }))).await
}

async fn row(project: &Project, id: &str) -> Result<Option<Row>, ProviderError> {
    project.client.rows(vec!["instances"], Some(format!("name eq {id}"))).try_filter(|row| ready(row.id == id)).try_next().await
}

async fn stays_off(project: &Project, id: &str) -> Result<bool, ProviderError> {
    let is_idle = project.unfinished::<Machine>(id).await?.is_none();
    Ok(is_idle && project.client.find::<Instance>(&["instances", id], &[]).await?.is_some_and(|current| current.status == Status::Stopped))
}

async fn former_host(project: &Project, location: &str, origin: &str, started: Timestamp) -> Option<String> {
    match join(project.client.booted_at(origin), project.client.members()).await {
        (Ok(booted), Ok(members)) if booted.is_some_and(|booted| booted > started) =>
            members.into_iter().find(|member| member.status == MemberStatus::Offline && member.server_name != location).map(|member| member.server_name),
        (Ok(_) | Err(_), _) => Some(origin.to_owned()),
    }
}

pub async fn rebuild(project: &Project, machine: &Observation<Machine>, image: &str, remote: Option<&Url>) -> Result<Option<Operation>, ProviderError> {
    let (launched, current) = join(launch_source(project, image, remote), project.current::<_, Instance>(machine)).await;
    let ((source, _), _) = (launched?, current?);
    project.client.submit(Method::POST, &["instances", &machine.identity.id, "rebuild"], None, Some(json!({ "source": source }))).await
}

async fn launch_source(project: &Project, image: &str, remote: Option<&Url>) -> Result<(Value, Option<Vec<String>>), ProviderError> {
    let Some(server) = remote else {
        let alias = project.client.find::<Alias>(&["images", "aliases", image], &[]).await?;
        let fingerprint = alias.as_ref().map_or(image, |alias| &alias.target);
        let local = project.client.find::<LaunchImage>(&["images", fingerprint], &[]).await?.ok_or_else(|| PROVIDER.refuse(image, "the project holds no such image. Name the server that does"))?;
        (local.kind == InstanceType::VirtualMachine).ok_or_else(|| PROVIDER.refuse(image, Refusal::Unsupported("it starts a container. Name an image of a virtual machine")))?;
        return Ok((json!({ "type": "image", "fingerprint": local.fingerprint }), local.profiles));
    };
    Ok((json!({ "type": "image", "alias": image, "server": server.as_str(), "protocol": "simplestreams" }), None))
}

pub(crate) async fn edit(project: &Project, machine: &Observation<Machine>, change: impl FnOnce(&Instance) -> Result<Settings, ProviderError>) -> Result<Option<Operation>, ProviderError> {
    let (instance, etag) = project.current::<_, Instance>(machine).await?;
    let settings = change(&instance)?;
    if settings == instance.settings { Ok(None) } else { project.client.submit(Method::PUT, &["instances", &machine.identity.id], Some(etag), Some(json!(settings))).await }
}

pub(crate) fn member(location: &str) -> Location { Location { region: Some(location).filter(|name| !matches!(*name, "" | "none")).map(str::to_owned), zone: None } }

fn limits(size: &Size) -> Result<impl Iterator<Item = (String, String)> + use<>, ProviderError> {
    let (cpus, memory_bytes) = size.limits(PROVIDER)?;
    Ok([cpus.map(|count| (CPU_LIMIT.to_owned(), count.to_string())), memory_bytes.map(|bytes| (MEMORY_LIMIT.to_owned(), format!("{bytes}B")))].into_iter().flatten())
}

fn vcpus(limit: &str) -> Option<u32> {
    let topology = || limit.split(',').map(|part| part.split_once('=')?.1.trim().parse::<u32>().ok()).product();
    let pinned = || {
        let ranges = limit.split(',').map(|part| part.split_once('-').unwrap_or((part, part)));
        ranges.map(|(first, last)| last.parse::<u32>().ok()?.checked_sub(first.parse().ok()?)?.checked_add(1)).sum()
    };
    limit.parse().ok().or_else(topology).or_else(pinned)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::snapshots::{InstanceSnapshot, Restore, SnapshotRequest};
