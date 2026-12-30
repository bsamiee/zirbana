use core::{mem::discriminant, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

use bollard::models::{DeviceInfo, DeviceRequest, HostConfig};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::{Machine, MachineError};

use crate::client::Docker;
use crate::containers::{Container, summary_id};
use crate::errors::DockerError;

// --- [VALUES] --------------------------------------------------------------------------

const NVIDIA: &str = "nvidia.com/gpu";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Accelerators {
    pub devices: BTreeMap<String, BTreeSet<Holder>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Holder {
    Workload(String),
    Container(String),
    Process(u32),
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("`{host}` has no usable Docker inventory of individual GPUs")]
    Inventory { host: String },
    #[error("the GPU assignments for container `{container}` are unknown")]
    Assignments { container: String },
    #[error("workload `{workload}` requests {requested} GPUs, with {available} available")]
    Capacity { workload: String, requested: NonZero<u16>, available: usize },
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Docker(#[from] DockerError),
}

impl DeviceError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Machine(source) => source.kind(),
            Self::Docker(source) => source.kind(),
            Self::Capacity { .. } => ErrorKind::InvalidInput,
            Self::Assignments { .. } | Self::Inventory { .. } => ErrorKind::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Identity {
    Gpu(Uuid),
    Instance(Uuid),
    Index(u32),
}

impl Identity {
    fn of(name: &str) -> Option<Self> {
        let name = name.split_once('=').map_or(name, |(_, name)| name);
        match name.split_once('-') {
            Some(("GPU", id)) => Uuid::try_parse(id).ok().map(Self::Gpu),
            Some(("MIG", id)) => Uuid::try_parse(id).ok().map(Self::Instance),
            _ => name.parse().ok().map(Self::Index),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn requested(host: &HostConfig, environment: Option<&[String]>) -> Vec<String> {
    let requests = host.device_requests.iter().flatten().flat_map(|request| match (request.device_ids.as_deref(), request.count) {
        (Some(ids @ [_, ..]), _) => ids.to_vec(),
        (_, Some(count @ 1..)) => (0..count).map(|index| index.to_string()).collect(),
        (_, Some(..=-1)) => vec!["all".to_owned()],
        _ => Vec::new(),
    });
    let requests = requests.collect::<Vec<_>>();
    let is_injected = requests.is_empty() && host.runtime.as_deref().is_some_and(|runtime| runtime.starts_with("nvidia"));
    let visible = environment.filter(|_| is_injected).and_then(|pairs| pairs.iter().rev().find_map(|pair| pair.strip_prefix("NVIDIA_VISIBLE_DEVICES=")));
    let names = requests.iter().map(String::as_str).chain(visible.into_iter().flat_map(|names| names.split(',')).map(str::trim_ascii));
    names.filter(|name| !matches!(*name, "" | "none" | "void")).map(qualified).collect()
}

pub(crate) fn mapped(host: &HostConfig) -> impl Iterator<Item = &Path> { host.devices.iter().flatten().filter_map(|device| device.path_on_host.as_deref()).map(Path::new) }

pub(crate) fn are_apart(one: &str, other: &str) -> bool {
    let identities = Identity::of(one).zip(Identity::of(other));
    identities.is_some_and(|(left, right)| discriminant(&left) == discriminant(&right) && left != right)
}

fn qualified(name: &str) -> String { if name.contains('=') { name.to_owned() } else { format!("{NVIDIA}={name}") } }

fn is_gpu(name: &str) -> bool { name.split_once('=').is_some_and(|(kind, _)| kind == NVIDIA) }

// --- [OBSERVATION]

impl Accelerators {
    pub async fn observe(docker: &Docker, machine: &Machine, discovered: Option<&[DeviceInfo]>, bound: NonZero<usize>, workload: impl Fn(&Container) -> Option<&str>) -> Result<Self, DeviceError> {
        const SPECIFICATION: &str = "exec nvidia-ctk cdi generate --format=json --device-name-strategy=index --device-name-strategy=type-index --device-name-strategy=uuid";
        const PROCESSES: &str = r#"
            output=$(nvidia-smi --query-compute-apps=pid,gpu_uuid --format=csv,noheader) || exit
            printf '%s\n' "$output" | while IFS=', ' read -r pid gpu; do
                test -z "$pid" || printf '%s %s %s\n' "$pid" "$gpu" "$(grep -Eo '[0-9a-f]{64}' "/proc/$pid/cgroup" 2>/dev/null | tr '\n' ' ')"
            done"#;
        let offered = discovered.into_iter().flatten().filter_map(|device| device.id.as_deref()).filter(|name| is_gpu(name)).collect::<Vec<_>>();
        if offered.is_empty() {
            return Ok(Self::default());
        }
        let (containers, reports) = future::join(active(docker, bound), machine.batch([SPECIFICATION, PROCESSES])).await;
        let (containers, [specification, processes]) = (containers?, reports?);
        let gpus = parse_cdi_devices(machine, &machine.require_success(specification, || SPECIFICATION.to_owned())?)?;
        let processes = machine.require_success(processes, || "nvidia-smi --query-compute-apps".to_owned())?;
        let devices = individual_devices(&offered, &gpus);
        (!devices.is_empty()).ok_or_else(|| DeviceError::Inventory { host: machine.host().into_owned() })?;
        let assigned = containers.iter().map(|(id, container)| {
            let holder = workload(container).map_or_else(|| Holder::Container(container.name.clone()), |name| Holder::Workload(name.to_owned()));
            Ok((id.as_str(), (holder, assigned(container, &gpus, &devices)?)))
        });
        let assigned = assigned.collect::<Result<BTreeMap<_, _>, DeviceError>>()?;
        let instances = gpus.iter().filter(|(name, _)| matches!(Identity::of(name), Some(Identity::Instance(_)))).flat_map(|(_, nodes)| nodes).collect::<BTreeSet<_>>();
        let processes = String::from_utf8_lossy(&processes);
        let used = processes.lines().map(|line| {
            let unknown = || machine.malformed(format!("GPU compute process `{line}`"), None);
            let mut words = line.split_ascii_whitespace();
            let (id, gpu) = words.next_tuple().ok_or_else(unknown)?;
            let id = id.parse::<u32>().map_err(|_| unknown())?;
            let container = words.find_map(|named| assigned.get(named));
            let holder = container.map_or(Holder::Process(id), |(holder, _)| holder.clone());
            match (gpus.get(&qualified(gpu)), container) {
                (Some(nodes), _) => Ok((holder, nodes.iter().collect())),
                (None, Some((_, nodes))) if !nodes.is_empty() => Ok((holder, nodes.clone())),
                (None, _) if instances.is_empty() => Err(unknown()),
                (None, _) => Ok((holder, instances.clone())),
            }
        });
        let used = used.collect::<Result<Vec<_>, MachineError>>()?;
        let holders = |device: &BTreeSet<String>| {
            let holding = assigned.values().chain(&used).filter(|(_, nodes)| device.iter().all(|node| nodes.contains(node)));
            holding.map(|(holder, _)| holder.clone()).collect()
        };
        Ok(Self { devices: devices.into_iter().map(|(nodes, name)| (name.to_owned(), holders(nodes))).collect() })
    }
}

async fn active(docker: &Docker, bound: NonZero<usize>) -> Result<BTreeMap<String, Container>, DockerError> {
    let listed = docker.running_containers().await?;
    let ids = listed.iter().map(|summary| summary_id(summary).map(str::to_owned)).collect::<Result<Vec<_>, _>>()?;
    let inspected = stream::iter(ids).map(async |id| Ok::<_, DockerError>(docker.container(&id).await?.filter(Container::is_active).map(|container| (id, container))));
    inspected.buffer_unordered(bound.get()).try_filter_map(async |container| Ok(container)).try_collect().await
}

fn assigned<'gpu>(container: &Container, gpus: &'gpu BTreeMap<String, BTreeSet<String>>, devices: &BTreeMap<&'gpu BTreeSet<String>, &str>) -> Result<BTreeSet<&'gpu String>, DeviceError> {
    let (host, environment) = (container.inspection.host_config.as_ref(), container.inspection.config.as_ref().and_then(|config| config.env.as_deref()));
    let unknown = || DeviceError::Assignments { container: container.name.clone() };
    let stated = host.map_or_default(|host| requested(host, environment));
    let named = stated.iter().filter(|name| is_gpu(name)).map(|name| gpus.get(name).ok_or_else(unknown)).collect::<Result<Vec<_>, _>>()?;
    let paths = host.into_iter().flat_map(mapped);
    let reached = paths.flat_map(|path| devices.keys().copied().filter(move |nodes| nodes.iter().any(|node| Path::new(node).starts_with(path))));
    Ok(named.into_iter().chain(reached).flatten().collect())
}

fn individual_devices<'gpu>(offered: &[&'gpu str], gpus: &'gpu BTreeMap<String, BTreeSet<String>>) -> BTreeMap<&'gpu BTreeSet<String>, &'gpu str> {
    let single = offered.iter().filter(|name| !name.ends_with("=all"));
    let named = single.filter_map(|&name| Some((gpus.get(name)?, name))).into_grouping_map().min_by_key(|_, &name| Identity::of(name).ok_or(name));
    let is_whole = |nodes: &BTreeSet<String>| gpus.values().any(|part| part != nodes && part.is_subset(nodes));
    named.into_iter().filter(|(nodes, _)| !is_whole(nodes)).collect()
}

fn parse_cdi_devices(machine: &Machine, report: &[u8]) -> Result<BTreeMap<String, BTreeSet<String>>, MachineError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Specification {
        devices: Vec<Device>,
        #[serde(default)]
        container_edits: Edits,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Device {
        name: String,
        container_edits: Edits,
    }
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Edits {
        #[serde(default)]
        device_nodes: Vec<Node>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Node {
        path: String,
        host_path: Option<String>,
    }
    let Specification { devices, container_edits } = machine.decode("NVIDIA CDI specification", report)?;
    let paths = |edits: Edits| edits.device_nodes.into_iter().map(|node| node.host_path.unwrap_or(node.path)).collect::<BTreeSet<_>>();
    let shared = paths(container_edits);
    let own = devices.into_iter().map(|device| (qualified(&device.name), &paths(device.container_edits) - &shared));
    Ok(own.filter(|(_, nodes)| !nodes.is_empty()).collect())
}

// --- [ASSIGNMENT]

impl Accelerators {
    #[must_use]
    pub fn available(&self, requests: &BTreeMap<String, NonZero<u16>>) -> u32 {
        let kept = requests.iter().map(|(workload, &requested)| self.kept(workload, requested).count()).sum::<usize>();
        u32::try_from(self.free().count() + kept).unwrap_or(u32::MAX)
    }

    pub fn claim(&self, requests: &BTreeMap<String, NonZero<u16>>) -> Result<BTreeMap<String, DeviceRequest>, DeviceError> {
        let mut free = self.free();
        let claimed = requests.iter().map(|(workload, &requested)| {
            let devices = self.kept(workload, requested).chain(free.by_ref()).take(requested.get().into()).cloned().collect::<Vec<_>>();
            (devices.len() == usize::from(requested.get())).ok_or_else(|| DeviceError::Capacity { workload: workload.clone(), requested, available: devices.len() })?;
            let request = DeviceRequest { driver: Some("cdi".to_owned()), count: Some(0), device_ids: Some(devices), ..DeviceRequest::default() };
            Ok((workload.clone(), request))
        });
        claimed.collect()
    }

    fn free(&self) -> impl Iterator<Item = &String> { self.devices.iter().filter(|(_, holders)| holders.is_empty()).map(|(device, _)| device) }

    fn kept(&self, workload: &str, requested: NonZero<u16>) -> impl Iterator<Item = &String> {
        let is_own = move |holders: &BTreeSet<Holder>| matches!(holders.iter().exactly_one(), Ok(Holder::Workload(owner)) if owner == workload);
        self.devices.iter().filter(move |(_, holders)| is_own(holders)).map(|(device, _)| device).take(requested.get().into())
    }
}
