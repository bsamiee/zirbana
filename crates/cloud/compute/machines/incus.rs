use core::{future::ready, net::IpAddr};
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::join;
use futures::{TryStreamExt, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Member, MemberStatus, Project, Row, Status};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Location, Lookup, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Submission};

use self::devices::{Properties, launched};
use super::{Change, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Recovery, Request, Size};
use crate::accounts::{Compute, Suppliers};
use crate::disks::{self, Image};
use crate::hardware::{Hardware, architecture};
use crate::health::{Event, EventKind, Health, Report};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod devices;
pub mod snapshots;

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub(crate) enum InstanceType {
    Container,
    VirtualMachine,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Instance {
    location: String,
    #[serde(rename = "status_code")]
    status: Status,
    #[serde(rename = "type")]
    kind: InstanceType,
    architecture: String,
    config: Option<Properties>,
    devices: Option<BTreeMap<String, Properties>>,
    description: String,
    ephemeral: bool,
    profiles: Option<Vec<String>>,
    stateful: bool,
    expanded_config: Option<Properties>,
    expanded_devices: Option<BTreeMap<String, Properties>>,
    last_used_at: Option<Timestamp>,
    state: Option<State>,
    snapshots: Option<Vec<Row<snapshots::Snapshot>>>,
    #[serde(skip)]
    former_host: Option<String>,
    #[serde(skip)]
    is_restarting: bool,
}

impl Instance {
    pub(crate) fn device(&self, label: &str) -> Option<&Properties> { self.expanded_devices.as_ref()?.get(label) }

    pub(crate) fn detached(&self, label: &str) -> Option<Value> {
        let Self { architecture, config, devices, description, ephemeral, profiles, stateful, .. } = self;
        let mut devices = devices.clone()?;
        devices.remove(label)?;
        Some(json!({
            "architecture": architecture,
            "config": config,
            "devices": devices,
            "description": description,
            "ephemeral": ephemeral,
            "profiles": profiles,
            "stateful": stateful,
        }))
    }

    fn config(&self, id: &str) -> Result<&Properties, ProviderError> {
        let silent = Refusal::State("the member does not answer, and its instances can still run");
        self.config.as_ref().ok_or_else(|| PROVIDER.refuse(format_args!("{id} on cluster member {}", self.location), silent))
    }

    fn guest(&self) -> Health {
        let has_agent = self.state.as_ref().and_then(|state| state.processes).is_some_and(|processes| processes >= 0);
        match self.status {
            Status::Ready => Health::Healthy,
            Status::Running if has_agent => Health::Healthy,
            Status::Error if self.config.is_some() => Health::Impaired { since: None, reason: Some("its QEMU process does not answer".to_owned()) },
            _ => Health::Undetermined,
        }
    }

    const fn power(&self) -> PowerState {
        match self.status {
            Status::Stopped if self.stateful => PowerState::Suspended,
            Status::Stopped => PowerState::Stopped,
            Status::Running | Status::Ready => PowerState::Running,
            Status::Frozen => PowerState::Paused,
            _ => PowerState::Unknown,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct State {
    memory: Option<Memory>,
    network: Option<BTreeMap<String, Interface>>,
    processes: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct Memory {
    total: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct Interface {
    hwaddr: String,
    addresses: Option<Vec<InterfaceAddress>>,
}

#[derive(Debug, Clone, Deserialize)]
struct InterfaceAddress {
    address: IpAddr,
    scope: String,
}

#[derive(Deserialize)]
struct Profile {
    name: String,
    devices: Option<BTreeMap<String, Properties>>,
}

#[derive(Deserialize)]
struct Alias {
    target: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Machine {
    type Native = Row<Instance>;

    const ENDPOINT: Endpoint = Endpoint { names: &["instances"], query: &[("recursion", "1")] };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    fn id(_: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Owner::name("vm", owner))) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Self::Native, ProviderError>> {
        project.client.rows(["instances"], [("recursion", "2"), ("filter", &format!("type eq {}", InstanceType::VirtualMachine))])
    }

    async fn fetch(project: &Project, id: &str) -> Result<Option<Self::Native>, ProviderError> {
        match project.fetch(<Self as Kind<Project>>::ENDPOINT, id).await {
            Err(error) if error.status().is_some_and(|status| status.is_server_error()) => {
                let listed = project.client.rows(["instances"], [("recursion", "2"), ("filter", &format!("name eq {id}"))]).try_filter(|row: &Self::Native| ready(row.id == id)).try_next().await;
                listed.ok().flatten().map(Some).ok_or(error)
            }
            row => row,
        }
    }

    async fn complete(project: &Project, Row { id, etag, native }: Self::Native) -> Result<Self::Native, ProviderError> {
        if native.status != Status::Stopped {
            return Ok(Row { id, etag, native });
        }
        let former_host = former_host(project, &native).await;
        let is_idle = project.unfinished::<Self>(&id).await?.is_none();
        let stays_off = is_idle && project.client.find::<Instance>(["instances", &id]).await?.is_some_and(|current| current.status == Status::Stopped);
        Ok(Row { id, etag, native: Instance { former_host, is_restarting: !stays_off, ..native } })
    }

    fn observe(_: &Project, Row { id, native, .. }: Self::Native, (): &()) -> Result<Observation<Self>, ProviderError> {
        (native.kind == InstanceType::VirtualMachine).ok_or_else(|| PROVIDER.refuse(&id, Refusal::Unsupported("it is a container. Name a virtual machine")))?;
        let own = native.config(&id)?;
        let (immutable, owner) = (own.text("volatile.uuid").ok_or_else(|| ProviderError::incomplete(PROVIDER, &id))?.to_owned(), own.owner());
        let (location, power) = (member(&native.location), native.power());
        let condition = if native.is_restarting { Condition::Pending } else { power.into() };
        let (config, devices, state) = (native.expanded_config.unwrap_or_default(), native.expanded_devices.unwrap_or_default(), native.state.unwrap_or_default());
        let disks = devices.iter().filter_map(|(label, device)| {
            let (boot, volume) = (device.is_root(), device.volume().map(|volume| volume.to_string()));
            let retention = DiskRetention::deleted(boot || device.is_on("dependent"));
            (boot || volume.is_some()).then(|| MachineDisk { id: volume, interface: Some(label.clone()), retention, boot })
        });
        let cards = || devices.iter().filter(|(_, device)| device.is_card());
        let hardware_addresses = cards().map(|(label, card)| card.text("hwaddr").or_else(|| config.text(&format!("volatile.{label}.hwaddr")))).collect::<Option<Vec<_>>>();
        let is_attached = |interface: &Interface| hardware_addresses.as_ref().is_none_or(|addresses| addresses.iter().any(|address| address.eq_ignore_ascii_case(&interface.hwaddr)));
        let assigned = state.network.into_iter().flat_map(BTreeMap::into_values).filter(is_attached).filter_map(|interface| interface.addresses).flatten();
        let (public, private) = assigned.filter(|entry| entry.scope == "global").map(|entry| entry.address).unique().partition(IpAddr::is_global);
        let limit = config.text(MEMORY_LIMIT).unwrap_or("1GiB").parse::<ByteSize>().ok().map(|size| size.as_u64());
        let machine = Self {
            state: native.status.to_string(),
            power,
            lifecycle: if native.ephemeral { Lifecycle::Ephemeral } else { Lifecycle::Persistent { local: LocalStorage::None } },
            recovery: native.former_host.map(Recovery::FormerHost),
            size: Some(native.kind.to_string()),
            hardware: Hardware {
                vcpus: vcpus(config.text(CPU_LIMIT).unwrap_or("1")),
                memory_bytes: limit.or_else(|| state.memory?.total.filter(|&bytes| bytes > 0)),
                architectures: vec![architecture(&native.architecture)],
                ..Hardware::default()
            },
            disks: disks.collect(),
            interfaces: cards().map(|(label, _)| NetworkInterface { id: label.clone(), primary: false }).collect(),
            public,
            private,
            ..
        };
        let name = Some(native.description).filter(|text| !text.is_empty()).unwrap_or_else(|| id.clone());
        Ok(Observation { name: Some(name), location, ..Observation::new(id, immutable, owner, condition, machine) })
    }

    async fn find_order(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { project.ordered(&Owner::name("vm", owner)).await }

    fn check(_: &Project, request: &Request<'_>) -> Result<(), ProviderError> {
        request.boot.kind.is_none().ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the storage pool fixes the kind of a disk")))?;
        network(request).and(limits(request.size)).map(drop)
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (launch, network, limits) = (request.launch::<Launch>(PROVIDER)?, network(&request)?, limits(request.size)?);
        let body = async {
            let profiles = project.client.list::<Profile>(["profiles"], [("recursion", "1")]);
            let (found, profiles) = join(launch_source(project, &launch.image, launch.remote.as_ref()), profiles).await;
            let ((source, imaged), profiles) = (found?, profiles?);
            let names = launch.profiles.clone().or(imaged).unwrap_or_else(|| vec!["default".to_owned()]);
            let selected = names.iter().map(|name| profiles.iter().find(|profile| profile.name == *name).ok_or_else(|| PROVIDER.refuse(name, "the project has no such profile")));
            let inherited = selected.map_ok(|profile| profile.devices.clone().unwrap_or_default()).collect::<Result<Vec<_>, _>>()?;
            Ok::<_, ProviderError>(json!({
                "name": Owner::name("vm", owner),
                "description": request.name,
                "type": InstanceType::VirtualMachine,
                "source": source,
                "config": limits.owned(owner).with([("cloud-init.user-data", request.user_data())]),
                "devices": launched(&inherited.into_iter().flatten().collect(), project.pool.as_deref(), network, &request, owner)?,
                "profiles": names,
                "start": true,
            }))
        };
        project.order::<Self>(Owner::name("vm", owner), body).await
    }

    async fn mark(project: &Project, machine: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        edit(project, machine, |_| Ok(Some((Method::PATCH, json!({ "config": Properties::default().owned(owner) }))))).await
    }

    async fn apply(project: &Project, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = &machine.identity.id;
        match change {
            Change::Power(power) => {
                let action = match (power, machine.observed.power) {
                    (Power::On, PowerState::Paused) => "unfreeze",
                    (Power::On, _) | (Power::Off, PowerState::Suspended) => "start",
                    (Power::Off | Power::Cut, _) => "stop",
                };
                act(project, id, action, *power == Power::Cut).await
            }
            Change::Resize(size) => {
                let limits = limits(size)?;
                edit(project, machine, |_| Ok(Some((Method::PATCH, json!({ "config": limits }))))).await
            }
            Change::Retain(disposition) => {
                disks::check_exclusive(project, machine, Some(*disposition)).await?;
                let is_dependent = disposition.data == DiskRetention::Delete;
                edit(project, machine, |instance| {
                    let changed = machine.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk)).map(|disk| {
                        (!disk.boot).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Incus deletes the instance's root volume with the instance")))?;
                        let label = disk.interface.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                        let device = instance.device(label).filter(|device| device.volume().map(|volume| volume.to_string()) == disk.id);
                        let device = device.ok_or_else(|| PROVIDER.refuse(label, "the device no longer holds this volume"))?;
                        Ok((label, device.clone().with([("dependent", is_dependent)])))
                    });
                    let devices = changed.collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
                    Ok(Some((Method::PATCH, json!({ "devices": devices }))))
                })
                .await
            }
        }
    }

    async fn check_removal(project: &Project, machine: &Observation<Self>) -> Result<(), ProviderError> { disks::check_exclusive(project, machine, None).await }

    async fn delete(project: &Project, machine: &Observation<Self>, request: Uuid) -> Result<Operation, ProviderError> {
        match (machine.observed.lifecycle, machine.observed.power) {
            (Lifecycle::Ephemeral, power) if power != PowerState::Stopped => act(project, &machine.identity.id, "stop", true).await,
            _ => Natives::<Self::Native>::erase(project, <Self as Kind<Project>>::ENDPOINT, machine, request).await,
        }
    }
}

#[async_trait]
impl Compute for Project {
    fn suppliers(&self) -> Suppliers<'_> { Suppliers { disks: Some(self), snapshots: Some(self), images: Some(self), .. } }

    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let id = &machine.identity.id;
        let Row { native, .. } = Machine::fetch(self, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let guest = native.guest();
        let Some(name) = member(&native.location).region else { return Ok(Report { host: Health::Healthy, guest, .. }) };
        let Member { status, message, .. } = self.client.member(&name).await?.ok_or_else(|| PROVIDER.refuse(name, Refusal::Absent))?;
        let (host, events) = match status {
            MemberStatus::Online => (Health::Healthy, Some(Vec::new())),
            MemberStatus::Offline => (Health::Impaired { since: None, reason: Some(message) }, None),
            MemberStatus::Evacuated | MemberStatus::Evacuating | MemberStatus::Restoring => (Health::Undetermined, Some(vec![Event { kind: EventKind::Maintenance, description: Some(message), .. }])),
            MemberStatus::Other => (Health::Undetermined, None),
        };
        Ok(Report { host, guest, events, .. })
    }
}

async fn act(project: &Project, id: &str, action: &str, force: bool) -> Result<Operation, ProviderError> {
    project.client.submit(Method::PUT, ["instances", id, "state"], Some(&json!({ "action": action, "force": force }))).await
}

fn network<'input>(request: &Request<'input>) -> Result<Option<&'input str>, ProviderError> {
    request.networks(PROVIDER, request.launch::<Launch>(PROVIDER)?.network.as_deref(), None).map(|(network, _)| network)
}

async fn former_host(project: &Project, instance: &Instance) -> Option<String> {
    let origin = instance.config.as_ref()?.text("volatile.evacuate.origin")?;
    let started = instance.last_used_at.filter(|at| *at > Timestamp::UNIX_EPOCH)?;
    match join(project.client.booted_at(origin), project.client.members()).await {
        (Ok(booted), Ok(members)) if booted.is_some_and(|booted| booted > started) =>
            members.into_iter().find(|member| member.status == MemberStatus::Offline && member.server_name != instance.location).map(|member| member.server_name),
        (Ok(_) | Err(_), _) => Some(origin.to_owned()),
    }
}

pub async fn rebuild(project: &Project, machine: &Observation<Machine>, image: &str, remote: Option<&Url>) -> Result<Operation, ProviderError> {
    let (launched, current) = join(launch_source(project, image, remote), Machine::current(project, machine)).await;
    let ((source, _), _) = (launched?, current?);
    project.client.submit(Method::POST, ["instances", &machine.identity.id, "rebuild"], Some(&json!({ "source": source }))).await
}

async fn launch_source(project: &Project, image: &str, remote: Option<&Url>) -> Result<(Value, Option<Vec<String>>), ProviderError> {
    let Some(server) = remote else {
        let alias = project.client.find::<Alias>(["images", "aliases", image]).await?;
        let fingerprint = alias.as_ref().map_or(image, |alias| &alias.target);
        let local = Image::fetch(project, fingerprint).await?.ok_or_else(|| PROVIDER.refuse(image, "the project holds no such image. Name the server that does"))?.native;
        (local.kind == InstanceType::VirtualMachine).ok_or_else(|| PROVIDER.refuse(image, Refusal::Unsupported("it starts a container. Name an image of a virtual machine")))?;
        return Ok((json!({ "type": "image", "fingerprint": local.fingerprint }), local.profiles));
    };
    Ok((json!({ "type": "image", "alias": image, "server": server.as_str(), "protocol": "simplestreams" }), None))
}

pub(crate) async fn edit(project: &Project, machine: &Observation<Machine>, change: impl FnOnce(&Instance) -> Result<Option<(Method, Value)>, ProviderError>) -> Result<Operation, ProviderError> {
    let Row { id, etag, native } = Machine::current(project, machine).await?;
    let Some((method, body)) = change(&native)? else { return Ok(Operation::default()) };
    project.update::<Machine>(method, &id, etag, &body).await
}

pub(crate) fn member(location: &str) -> Location { Location { region: Some(location).filter(|name| !matches!(*name, "" | "none")).map(str::to_owned), zone: None } }

fn limits(size: &Size) -> Result<Properties, ProviderError> {
    let (cpus, memory_bytes) = size.limits(PROVIDER)?;
    let limits = [(CPU_LIMIT, cpus.map(|count| count.to_string())), (MEMORY_LIMIT, memory_bytes.map(|bytes| format!("{bytes}B")))];
    Ok(Properties::default().with(limits.into_iter().filter_map(|(key, value)| Some((key, value?)))))
}

fn vcpus(limit: &str) -> Option<u32> {
    let topology = || limit.split(',').map(|part| part.split_once('=')?.1.trim().parse::<u32>().ok()).product();
    let pinned = || {
        let ranges = limit.split(',').map(|part| part.split_once('-').unwrap_or((part, part)));
        ranges.map(|(first, last)| last.parse::<u32>().ok()?.checked_sub(first.parse().ok()?)?.checked_add(1)).sum()
    };
    limit.parse().ok().or_else(topology).or_else(pinned)
}
