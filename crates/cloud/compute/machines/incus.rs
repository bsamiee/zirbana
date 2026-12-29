use core::{future::ready, net::IpAddr};
use std::collections::BTreeMap;

use async_trait::async_trait;
use bytesize::ByteSize;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::incus::{Endpoint, Native, Project, Row, snapshots};
use zirbana_accounts::{Comparison, Difference, Kind, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Resource, Submission, Supplier, SyncStatus};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request, Size};
use crate::hardware::{Hardware, architecture};
use crate::{disks::check_exclusive, disks::incus::launch_source};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Incus;

pub(crate) const VIRTUAL_MACHINE: &str = "virtual-machine";
const CPU_LIMIT: &str = "limits.cpu";
const MEMORY_LIMIT: &str = "limits.memory";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Properties = BTreeMap<String, String>;

pub(crate) type Devices = BTreeMap<String, Properties>;

#[derive(Debug, Clone, PartialEq, Eq)]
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

    const fn power(&self) -> PowerState {
        match self.status_code {
            102 => PowerState::Stopped,
            103 | 113 => PowerState::Running,
            110 => PowerState::Suspended,
            112 => PowerState::Halted,
            _ => PowerState::Unknown,
        }
    }
}

impl Native<Machine> for Instance {
    fn identified(&self, id: &str) -> Result<Observation<()>, ProviderError> {
        let config = self.settings.config.as_ref();
        let immutable = config.and_then(|config| config.get("volatile.uuid")).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        Ok(Observation { location: member(&self.location), ..Observation::new(id, immutable, marked(config), self.power().is_settled(), ()) })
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
    hwaddr: String,
    addresses: Option<Vec<InterfaceAddress>>,
}

#[derive(Deserialize)]
struct InterfaceAddress {
    address: IpAddr,
    scope: String,
}

#[derive(Deserialize)]
struct Profile {
    name: String,
    devices: Option<Devices>,
}

#[derive(Deserialize)]
pub(crate) struct Task {
    id: String,
    class: String,
    pub(crate) created_at: Timestamp,
    pub(crate) resources: Option<BTreeMap<String, Vec<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceSnapshot {
    pub instance: String,
    pub instance_owner: Option<Owner>,
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
    pub stateful: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SnapshotRequest<'input> {
    pub machine: &'input Observation<Machine>,
    pub stateful: bool,
    pub expires_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restore {
    Disk,
    Instance,
    Running,
}

impl Resource for InstanceSnapshot {
    type Request<'input> = SnapshotRequest<'input>;
    type Change<'input> = Restore;

    fn compare(found: &Observation<Self>, change: &Restore, _: Provider, (): ()) -> Comparison {
        let status = match change {
            Restore::Running if !found.observed.stateful => SyncStatus::Refused(Refusal::Unsupported("the snapshot lacks the requested runtime state")),
            Restore::Disk | Restore::Instance | Restore::Running => SyncStatus::OutOfSync,
        };
        Comparison::of(status, Difference::new("restored", change, ()))
    }
}

#[derive(Deserialize)]
struct Taken {
    created_at: Timestamp,
    expires_at: Option<Timestamp>,
    #[serde(default)]
    stateful: bool,
    config: Option<Properties>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Machine {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["instances"], query: &[("recursion", "1")] };

    fn id(_: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Owner::name("vm", owner))) }

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> {
        project.client.rows(vec!["instances"], Some(format!("type eq {VIRTUAL_MACHINE}")))
    }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let instance = PROVIDER.decode::<Instance>(native)?;
        (instance.kind == VIRTUAL_MACHINE).ok_or_else(|| PROVIDER.refuse(&id, Refusal::Unsupported("it is a container. Name a virtual machine")))?;
        let identified = instance.identified(&id)?;
        let power = instance.power();
        let config = instance.expanded_config.unwrap_or_default();
        let devices = instance.expanded_devices.unwrap_or_default();
        let state = instance.state.unwrap_or_default();
        let of_kind = |kind| devices.iter().filter(move |(_, device)| field(device, "type") == Some(kind));
        let disks = of_kind("disk").filter_map(|(label, device)| {
            let boot = field(device, "path") == Some("/");
            let volume = field(device, "pool").zip(field(device, "source")).filter(|_| !boot).map(|(pool, source)| format!("{pool}/{}", volume_name(source)));
            let retention = if boot || is_on(device, "dependent") { DiskRetention::Delete } else { DiskRetention::Retain };
            (boot || volume.is_some()).then(|| MachineDisk { id: volume, interface: Some(label.clone()), retention, boot })
        });
        let cards = of_kind("nic").map(|(label, device)| field(device, "hwaddr").or_else(|| field(&config, &format!("volatile.{label}.hwaddr")))).collect::<Option<Vec<_>>>();
        let is_attached = |interface: &Interface| cards.as_ref().is_none_or(|cards| cards.iter().any(|card| card.eq_ignore_ascii_case(&interface.hwaddr)));
        let addresses = state.network.into_iter().flat_map(BTreeMap::into_values).filter(is_attached).filter_map(|interface| interface.addresses).flatten();
        let (public, private) = addresses.filter(|entry| entry.scope == "global").map(|entry| entry.address).unique().partition(IpAddr::is_global);
        let memory = field(&config, MEMORY_LIMIT).unwrap_or("1GiB").parse::<ByteSize>().ok().map(|size| size.as_u64());
        let observed = Self {
            state: instance.status,
            power,
            size: Some(instance.kind),
            hardware: Hardware {
                vcpus: vcpus(field(&config, CPU_LIMIT).unwrap_or("1")),
                memory_bytes: memory.or_else(|| state.memory?.total.filter(|&bytes| bytes > 0)),
                architectures: vec![architecture(&instance.settings.architecture)],
                ..Hardware::default()
            },
            disks: disks.collect(),
            ephemeral_data: instance.settings.ephemeral,
            interfaces: of_kind("nic").map(|(label, _)| NetworkInterface { id: label.clone(), primary: false }).collect(),
            public,
            private,
            ..
        };
        let name = Some(instance.settings.description).filter(|text| !text.is_empty()).unwrap_or(id);
        Ok(Observation { name: Some(name), ..identified.map(|()| observed) })
    }

    async fn find_order(project: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { finished(project, &Owner::name("vm", owner)).await }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        request.boot.kind.is_none().ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("the storage pool fixes the kind of a disk")))?;
        let network = request.resolve_network_reference(PROVIDER, launch.network.as_deref(), |network| &network.network)?;
        let limits = limits(request.size)?;
        let body = async {
            let held = project.client.read::<Vec<Profile>>(&["profiles"], &[("recursion", "1")]);
            let (launched, held) = join(launch_source(project, &launch.image, launch.remote.as_ref()), held).await;
            let ((source, stated), held) = (launched?, held?);
            let profiles = launch.profiles.clone().or(stated).unwrap_or_else(|| vec!["default".to_owned()]);
            let devices = profiles.iter().map(|name| held.iter().find(|profile| profile.name == *name).ok_or_else(|| PROVIDER.refuse(name, "the project has no such profile")));
            let inherited = devices.map_ok(|profile| profile.devices.clone().unwrap_or_default()).flatten_ok().collect::<Result<Devices, _>>()?;
            let identity = [(mark_key(), owner.to_string()), ("cloud-init.user-data".to_owned(), request.user_data(&launch.user))];
            Ok::<_, ProviderError>(json!({
                "name": Owner::name("vm", owner),
                "description": request.name,
                "type": VIRTUAL_MACHINE,
                "source": source,
                "config": identity.into_iter().chain(limits).collect::<Properties>(),
                "devices": launch_devices(&inherited, project.pool.as_deref(), network, &request, owner)?,
                "profiles": profiles,
                "start": true,
            }))
        };
        order::<Self>(project, Owner::name("vm", owner), body).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        edit(project, found, |instance| Ok(instance.settings.config.get_or_insert_default().insert(mark_key(), owner.to_string()))).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(Power::Off | Power::Cut) if found.observed.ephemeral_data =>
                Err(PROVIDER.refuse(id, Refusal::Unsupported("stopping an ephemeral instance deletes it. Make the instance persistent first"))),
            Change::Power(power) => {
                let (action, force) = match (power, found.observed.power) {
                    (Power::Cut, _) => Ok(("stop", true)),
                    (_, PowerState::Halted) => Err(PROVIDER.refuse(id, Refusal::State("its QEMU process does not answer. Cut its power first"))),
                    (Power::On, PowerState::Suspended) => Ok(("unfreeze", false)),
                    (Power::On, _) => Ok(("start", false)),
                    (Power::Off, _) => Ok(("stop", false)),
                }?;
                project.client.submit(Method::PUT, &["instances", id, "state"], None, Some(json!({ "action": action, "force": force }))).await
            }
            Change::Resize(size) => edit(project, found, |instance| limits(size).map(|limits| instance.settings.config.get_or_insert_default().extend(limits))).await,
            Change::Retain(disposition) => {
                check_exclusive(project, found, Some(*disposition)).await?;
                edit(project, found, |instance| {
                    found.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk)).try_for_each(|disk| {
                        (!disk.boot).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Incus deletes the instance's root volume with the instance")))?;
                        let (label, volume) = disk.interface.as_deref().zip(disk.id.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                        let mut device = instance.device(label).filter(|device| is_volume(device, volume)).cloned().ok_or_else(|| PROVIDER.refuse(label, "the device no longer holds this volume"))?;
                        device.insert("dependent".to_owned(), (disposition.data == DiskRetention::Delete).to_string());
                        instance.devices().insert(label.to_owned(), device);
                        Ok(())
                    })
                })
                .await
            }
        }
    }

    async fn check_removal(project: &Project, found: &Observation<Self>) -> Result<(), ProviderError> { check_exclusive(project, found, None).await }
}

async fn order<T: Kind<Project, Native = Row>>(project: &Project, id: String, body: impl Future<Output = Result<Value, ProviderError>>) -> Result<Submission, ProviderError> {
    let (running, body) = join(underway::<T>(project, &id), body).await;
    match running? {
        Some(operation) => Ok(Submission::new(id, operation)),
        None => project.post::<T>(id, body?).await,
    }
}

async fn finished<T: Kind<Project, Native = Row>>(project: &Project, id: &str) -> Result<Option<Observation<T>>, ProviderError> {
    let found = Supplier::<T>::find(project, Lookup::Id(id)).await?;
    let running = OptionFuture::from(found.is_some().then(|| underway::<T>(project, id))).await.transpose()?.flatten();
    Ok(found.map(|found| Observation { ready: found.ready && running.is_none(), ..found }))
}

async fn underway<T: Kind<Project, Native = Row>>(project: &Project, id: &str) -> Result<Option<Operation>, ProviderError> {
    let path = format!("/1.0/{}", T::ENDPOINT.at(id)?.join("/"));
    let concerning = tasks(project).await?.filter(|task| {
        task.resources.iter().flat_map(BTreeMap::values).flatten().any(|address| match address.split_once('?') {
            None => address == &path,
            Some((resource, query)) => resource == path && query.split('&').filter_map(|pair| pair.strip_prefix("project=")).all(|name| name == project.client.project()),
        })
    });
    Ok(PROVIDER.unique(id, concerning)?.map(|task| Operation::new(PROVIDER, task.id.into())))
}

pub(crate) async fn tasks(project: &Project) -> Result<impl Iterator<Item = Task> + use<>, ProviderError> {
    let mut by_status = project.client.read::<BTreeMap<String, Vec<Task>>>(&["operations"], &[("recursion", "1")]).await?;
    Ok(by_status.remove("running").into_iter().flatten().filter(|task| task.class == "task"))
}

pub async fn rebuild(project: &Project, machine: &Observation<Machine>, image: &str, remote: Option<&Url>) -> Result<Option<Operation>, ProviderError> {
    let (source, current) = join(launch_source(project, image, remote), project.current::<_, Instance>(machine)).await;
    let ((source, _), _) = (source?, current?);
    project.client.submit(Method::POST, &["instances", &machine.identity.id, "rebuild"], None, Some(json!({ "source": source }))).await
}

pub(crate) async fn edit<Changed>(project: &Project, machine: &Observation<Machine>, change: impl FnOnce(&mut Instance) -> Result<Changed, ProviderError>) -> Result<Option<Operation>, ProviderError> {
    let (mut instance, etag) = project.current::<_, Instance>(machine).await?;
    let held = instance.settings.clone();
    change(&mut instance)?;
    if instance.settings == held { Ok(None) } else { project.client.submit(Method::PUT, &["instances", &machine.identity.id], Some(etag), Some(json!(instance.settings))).await }
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Project> for InstanceSnapshot {
    type Native = Row;

    const ENDPOINT: Endpoint = Endpoint { names: &["instances", "snapshots"], query: &[] };
    const MARKS: bool = false;

    fn rows<'scope>(project: &'scope Project, _: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Row, ProviderError>> {
        let answered = |holder: Row| ready(holder.native.pointer("/config/volatile.uuid").is_some().ok_or_else(|| ProviderError::incomplete(PROVIDER, &holder.id)).map(|()| holder));
        snapshots(<Machine as Kind<Project>>::rows(project, None).and_then(answered).boxed())
    }

    fn id(_: &Project, request: &SnapshotRequest<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(place(request, owner))) }

    async fn observe(_: &Project, Row { id, native }: Row) -> Result<Observation<Self>, ProviderError> {
        let taken = PROVIDER.decode::<Taken>(native)?;
        let (instance, name) = id.split_once('/').unwrap_or_default();
        let immutable = format!("{id}@{}", taken.created_at);
        let expires_at = taken.expires_at.filter(|at| *at > Timestamp::UNIX_EPOCH);
        let observed = Self { instance: instance.to_owned(), instance_owner: marked(taken.config.as_ref()), created_at: taken.created_at, expires_at, stateful: taken.stateful };
        Ok(Observation { name: Some(name.to_owned()), ..Observation::new(&id, immutable, Owner::named("snapshot", name), true, observed) })
    }

    async fn find_order(project: &Project, request: &SnapshotRequest<'_>, owner: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { finished(project, &place(request, owner)).await }

    async fn create(project: &Project, request: SnapshotRequest<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &request.machine.identity.id;
        request.expires_at.is_none_or(|at| at > Timestamp::now()).ok_or_else(|| PROVIDER.refuse(id, "its snapshot would expire before it is taken"))?;
        let body = async {
            let (held, _) = project.current::<_, Instance>(request.machine).await?;
            let holds_state = held.power() == PowerState::Running && held.expanded_config.as_ref().is_some_and(|config| is_on(config, "migration.stateful"));
            (!request.stateful || holds_state)
                .ok_or_else(|| PROVIDER.refuse(id, Refusal::State("a stateful snapshot needs a running instance with `migration.stateful`, which is set while it is stopped")))?;
            Ok::<_, ProviderError>(json!({ "name": Owner::name("snapshot", owner), "stateful": request.stateful, "expires_at": request.expires_at }))
        };
        order::<Self>(project, place(&request, owner), body).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &<Self as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, instance) = (&found.identity.id, &found.observed.instance);
        let path = ["instances", instance];
        let (held, etag) = project.client.versioned::<Instance>(&path, &[]).await?.ok_or_else(|| PROVIDER.refuse(instance, Refusal::Absent))?;
        (held.power() == PowerState::Stopped).ok_or_else(|| PROVIDER.refuse(instance, Refusal::State("restoring a snapshot requires a stopped instance")))?;
        (*change == Restore::Disk || marked(held.settings.config.as_ref()) == found.observed.instance_owner)
            .ok_or_else(|| PROVIDER.refuse(id, Refusal::State("its configuration names an earlier owner of the instance. Restore the disk alone")))?;
        let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, instance))?;
        project.client.submit(Method::PUT, &path, Some(etag), Some(json!({ "restore": id, "disk_only": *change == Restore::Disk, "stateful": *change == Restore::Running }))).await
    }
}

fn place(request: &SnapshotRequest<'_>, owner: Uuid) -> String { format!("{}/{}", request.machine.identity.id, Owner::name("snapshot", owner)) }

// --- [PROPERTIES]

pub(crate) fn mark_key() -> String { format!("user.{}", Owner::KEY) }

pub(crate) fn marked(config: Option<&Properties>) -> Option<Owner> { Owner::among(config?.iter().filter_map(|(key, value)| Some((key.strip_prefix("user.")?, value.as_str())))) }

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

// --- [DEVICES]

fn launch_devices(inherited: &Devices, pool: Option<&str>, network: Option<&str>, request: &Request<'_>, owner: Uuid) -> Result<Devices, ProviderError> {
    let held = inherited.iter().find(|(_, device)| field(device, "type") == Some("disk") && field(device, "path") == Some("/"));
    let (label, root) = held.map_or_else(|| (Owner::name("root", owner), device([("type", "disk"), ("path", "/")])), |(label, root)| (label.clone(), root.clone()));
    let stated = [("pool", pool.map(str::to_owned)), ("size", request.boot.bytes.map(|bytes| format!("{bytes}B")))];
    let root = root.into_iter().chain(stated.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?)))).collect::<Properties>();
    field(&root, "pool").ok_or_else(|| PROVIDER.refuse("the root disk", "no profile names its storage pool. Select one"))?;
    let forwards = request.network.is_some_and(|attachment| attachment.ip_forwarding);
    let cards = inherited.iter().filter(|(_, device)| field(device, "type") == Some("nic")).collect::<Vec<_>>();
    let present = network.and_then(|wanted| cards.iter().find(|(_, card)| field(card, "network") == Some(wanted)));
    let is_filtered = present.is_some_and(|(_, card)| is_on(card, "security.ipv4_filtering") || is_on(card, "security.ipv6_filtering"));
    (!(forwards && is_filtered))
        .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::State("its profile filters the addresses of the network device, which stops forwarding. Launch it with another profile")))?;
    let joined = network.filter(|_| present.is_none());
    let card = joined.map(|wanted| {
        let replaced = cards.iter().at_most_one().map_err(|_| PROVIDER.refuse(wanted, "the profiles hold more than one network device and none joins it"))?;
        Ok::<_, ProviderError>((replaced.map_or_else(|| Owner::name("network", owner), |(replaced, _)| (*replaced).clone()), device([("type", "nic"), ("network", wanted)])))
    });
    let is_seeded = inherited.values().any(|device| field(device, "source") == Some("cloud-init:config"));
    let seed = (!is_seeded).then(|| (Owner::name("cloud-init", owner), device([("type", "disk"), ("source", "cloud-init:config")])));
    Ok([Some((label, root)), card.transpose()?, seed].into_iter().flatten().filter(|(label, device)| inherited.get(label) != Some(device)).collect())
}

fn device<'value>(entries: impl IntoIterator<Item = (&'value str, &'value str)>) -> Properties { entries.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

fn field<'device>(device: &'device Properties, name: &str) -> Option<&'device str> { device.get(name).map(String::as_str).filter(|value| !value.is_empty()) }

fn is_on(properties: &Properties, name: &str) -> bool { field(properties, name).is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on")) }

fn volume_name(source: &str) -> &str { source.split_once('/').map_or(source, |(volume, _)| volume) }

pub(crate) fn volume(id: &str) -> Properties {
    let (pool, name) = id.split_once('/').unwrap_or_default();
    device([("type", "disk"), ("pool", pool), ("source", name)])
}

pub(crate) fn is_volume(held: &Properties, id: &str) -> bool {
    let named = field(held, "pool").zip(field(held, "source").map(volume_name));
    field(held, "type") == Some("disk") && named.is_some() && named == id.split_once('/') && field(held, "path") != Some("/")
}
