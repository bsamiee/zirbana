use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, DeviceInfo, DeviceRequest, RestartPolicyNameEnum};
use bollard::query_parameters::ListContainersOptions;
use futures::{StreamExt, TryStreamExt, future, stream};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::{Machine, MachineError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Accelerators {
    pub devices: BTreeMap<String, BTreeSet<Holder>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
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
    Docker(#[from] Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accelerators {
    pub async fn observe(
        docker: &Docker,
        machine: &Machine,
        discovered: Option<&[DeviceInfo]>,
        bound: NonZero<usize>,
        workload: impl Fn(&ContainerInspectResponse) -> Option<&str>,
    ) -> Result<Self, DeviceError> {
        const SPECIFICATION: &str = "exec nvidia-ctk cdi generate --format=json --device-name-strategy=index --device-name-strategy=type-index --device-name-strategy=uuid";
        const GROUPS: &str = "grep -Eos '[0-9a-f]{64}' /proc/[0-9]*/cgroup";
        const PROCESSES: &str = "exec nvidia-smi --query-compute-apps=gpu_uuid,pid --format=csv,noheader";
        let host = machine.host();
        let malformed = |subject: &str, source: Option<Box<dyn core::error::Error + Send + Sync>>| MachineError::Malformed { host: host.clone().into_owned(), subject: subject.to_owned(), source };
        let offered = discovered
            .into_iter()
            .flatten()
            .filter_map(|device| {
                let name = device.id.as_deref()?;
                (name.starts_with("nvidia.com/gpu=")).then_some(name)
            })
            .collect::<BTreeSet<_>>();
        let Some(_) = offered.first() else { return Ok(Self::default()) };
        let probes = machine.batch([SPECIFICATION, GROUPS, PROCESSES], [""; 0]);
        let (containers, probes) = future::join(inspected(docker, bound), probes).await;
        let (containers, [specification, groups, processes]) = (containers?, probes?);
        let gpus = specified(machine, &machine.require_success(specification, || SPECIFICATION.to_owned())?.stdout)?;
        let devices = distinct(&offered, &gpus);
        (!devices.is_empty()).ok_or_else(|| DeviceError::Inventory { host: host.clone().into_owned() })?;
        let named = |container: &ContainerInspectResponse| container.name.as_deref().unwrap_or_default().trim_start_matches('/').to_owned();
        let owner = |container: &ContainerInspectResponse| workload(container).map_or_else(|| Holder::Container(named(container)), |name| Holder::Workload(name.to_owned()));
        let declared = containers
            .values()
            .filter(|container| active(container))
            .flat_map(|container| {
                let requested = selected(container).into_iter().map(|name| gpus.get(&name).ok_or_else(|| DeviceError::Assignments { container: named(container) }));
                let paths = container.host_config.iter().flat_map(|config| config.devices.iter().flatten()).filter_map(|device| device.path_on_host.as_ref());
                let mapped = paths.flat_map(|path| devices.keys().copied().filter(move |nodes| nodes.contains(path))).map(Ok);
                requested.chain(mapped).map(|nodes| Ok((owner(container), nodes?)))
            })
            .collect::<Result<Vec<_>, DeviceError>>()?;
        let groups = String::from_utf8_lossy(&groups.stdout);
        let members = groups
            .lines()
            .filter_map(|line| {
                let (process, id) = line.strip_prefix("/proc/")?.split_once("/cgroup:")?;
                Some((process, containers.get(id)?))
            })
            .collect::<BTreeMap<_, _>>();
        let field = "GPU compute processes";
        let computing = str::from_utf8(&machine.require_success(processes, || PROCESSES.to_owned())?.stdout)
            .map_err(|source| malformed(field, Some(Box::new(source))))?
            .lines()
            .map(|line| {
                let (uuid, process) = line.split_once(", ").ok_or_else(|| malformed(field, None))?;
                let holder = match members.get(process) {
                    Some(container) => owner(container),
                    None => Holder::Process(process.parse().map_err(|source| malformed(field, Some(Box::new(source))))?),
                };
                let nodes = gpu(uuid).and_then(|name| gpus.get(&name));
                Ok((holder, nodes.ok_or_else(|| malformed(&format!("CDI device for process {process} on `{uuid}`"), None))?))
            })
            .collect::<Result<Vec<_>, DeviceError>>()?;
        let holders = |nodes: &BTreeSet<String>| declared.iter().chain(&computing).filter(|(_, held)| nodes.is_subset(held)).map(|(holder, _)| holder.clone()).collect();
        Ok(Self { devices: devices.into_iter().map(|(nodes, name)| (name.to_owned(), holders(nodes))).collect() })
    }
}

fn gpu(name: &str) -> Option<String> {
    const NVIDIA: &str = "nvidia.com/gpu";
    match name.split_once('=') {
        Some((NVIDIA, _)) => Some(name.to_owned()),
        Some(_) => None,
        None => Some(format!("{NVIDIA}={name}")),
    }
}

fn distinct<'gpu>(offered: &BTreeSet<&'gpu str>, gpus: &'gpu BTreeMap<String, BTreeSet<String>>) -> BTreeMap<&'gpu BTreeSet<String>, &'gpu str> {
    let mut names = offered.iter().copied().filter(|&name| name != "nvidia.com/gpu=all").collect::<Vec<_>>();
    names.sort_by_key(|&name| (uuid(name), core::cmp::Reverse(name)));
    names
        .into_iter()
        .filter_map(|name| {
            let nodes = gpus.get(name)?;
            (!gpus.values().any(|part| part != nodes && part.is_subset(nodes))).then_some((nodes, name))
        })
        .collect()
}

fn uuid(name: &str) -> bool {
    name.split_once('=').and_then(|(_, identity)| identity.split_once('-')).is_some_and(|(kind, identity)| matches!(kind, "GPU" | "MIG") && Uuid::try_parse(identity).is_ok())
}

fn active(container: &ContainerInspectResponse) -> bool {
    let state = container.state.as_ref();
    let policy = container.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    match state.and_then(|state| state.status) {
        Some(ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::STOPPED) => false,
        Some(ContainerStateStatusEnum::EXITED) =>
            policy == Some(RestartPolicyNameEnum::ALWAYS) || policy == Some(RestartPolicyNameEnum::ON_FAILURE) && state.and_then(|state| state.exit_code) != Some(0),
        _ => true,
    }
}

fn selected(container: &ContainerInspectResponse) -> Vec<String> {
    let host = container.host_config.as_ref();
    let requests = host.iter().flat_map(|host| host.device_requests.iter().flatten()).flat_map(|request| {
        let nvidia = match request.driver.as_deref().filter(|driver| !driver.is_empty()) {
            Some(driver) => driver == "nvidia",
            None => request.capabilities.iter().flatten().flatten().any(|capability| matches!(capability.as_str(), "gpu" | "nvidia")),
        };
        let count = request.count.unwrap_or_default();
        let has_ids = request.device_ids.as_deref().is_some_and(|ids| !ids.is_empty());
        let counted = (nvidia && !has_ids).then(|| (0..count).map(|index| index.to_string()).chain((count < 0).then(|| "all".to_owned())));
        let named = request.device_ids.iter().flatten().filter(move |id| nvidia || id.starts_with("nvidia.com/gpu=")).cloned();
        named.chain(counted.into_iter().flatten())
    });
    let requested = requests.filter_map(|name| gpu(&name)).collect::<Vec<_>>();
    match host.and_then(|host| host.runtime.as_deref()) {
        Some(runtime) if requested.is_empty() && runtime.starts_with("nvidia") => {
            let visible = container
                .config
                .as_ref()
                .and_then(|config| config.env.as_deref())
                .unwrap_or_default()
                .iter()
                .rev()
                .find_map(|pair| pair.strip_prefix("NVIDIA_VISIBLE_DEVICES="))
                .into_iter()
                .flat_map(|names| names.split(','));
            visible.map(str::trim_ascii).filter(|name| !matches!(*name, "" | "none" | "void")).filter_map(gpu).collect()
        }
        _ => requested,
    }
}

fn specified(machine: &Machine, report: &[u8]) -> Result<BTreeMap<String, BTreeSet<String>>, MachineError> {
    #[derive(Deserialize)]
    struct Specification {
        devices: Vec<Device>,
        #[serde(default, rename = "containerEdits")]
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
    let path = |node: Node| node.host_path.filter(|host_path| !host_path.is_empty()).unwrap_or(node.path);
    let shared = container_edits.device_nodes.into_iter().map(path).collect::<BTreeSet<_>>();
    Ok(devices
        .into_iter()
        .filter_map(|device| {
            let nodes = device.container_edits.device_nodes.into_iter().map(path).filter(|node| !shared.contains(node)).collect::<BTreeSet<_>>();
            (!nodes.is_empty()).then_some((gpu(&device.name)?, nodes))
        })
        .collect())
}

async fn inspected(docker: &Docker, bound: NonZero<usize>) -> Result<BTreeMap<String, ContainerInspectResponse>, Error> {
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, ..ListContainersOptions::default() })).await?;
    stream::iter(listed.into_iter().filter_map(|container| container.id))
        .map(async |id| match docker.inspect_container(&id, None).await {
            Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(None),
            inspected => inspected.map(|container| Some((id, container))),
        })
        .buffer_unordered(bound.get())
        .try_filter_map(async |container| Ok(container))
        .try_collect()
        .await
}

impl Accelerators {
    #[must_use]
    pub fn available(&self, requests: &BTreeMap<String, NonZero<u16>>) -> u32 {
        let free = self.devices.values().filter(|holders| holders.is_empty()).count();
        let retained = requests.iter().map(|(workload, requested)| self.retained(workload).take(requested.get().into()).count()).sum::<usize>();
        u32::try_from(free.saturating_add(retained)).unwrap_or(u32::MAX)
    }

    pub fn claim(&self, requests: &BTreeMap<String, NonZero<u16>>) -> Result<BTreeMap<String, DeviceRequest>, DeviceError> {
        let mut free = self.devices.iter().filter(|(_, holders)| holders.is_empty()).map(|(device, _)| device);
        requests
            .iter()
            .map(|(workload, &requested)| {
                let devices = self.retained(workload).chain(free.by_ref()).take(requested.get().into()).cloned().collect::<Vec<_>>();
                (devices.len() == usize::from(requested.get())).ok_or_else(|| DeviceError::Capacity { workload: workload.clone(), requested, available: devices.len() })?;
                let device_ids = Some(devices);
                Ok((workload.clone(), DeviceRequest { driver: Some("cdi".to_owned()), count: Some(0), device_ids, ..DeviceRequest::default() }))
            })
            .collect()
    }

    fn retained(&self, workload: &str) -> impl Iterator<Item = &String> {
        self.devices.iter().filter_map(move |(device, holders)| match (holders.len(), holders.first()) {
            (1, Some(Holder::Workload(owner))) if owner == workload => Some(device),
            _ => None,
        })
    }
}
