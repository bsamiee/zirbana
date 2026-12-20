use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, DeviceInfo, DeviceRequest, RestartPolicyNameEnum};
use bollard::query_parameters::ListContainersOptions;
use futures::{StreamExt, TryStreamExt, future, stream};
use uuid::Uuid;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::error::DockerError;
use zirbana_docker::rollout::gone;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;

use crate::error::MachineError;

const CDI: &str = "cdi";
const NVIDIA: &str = "nvidia";
const NVIDIA_GPU: &str = "nvidia.com/gpu";
const WHOLE_GPU: &str = "GPU-";

#[derive(Debug, Default)]
pub struct Accelerators {
    slots: BTreeMap<Uuid, Slot>,
    containers: BTreeMap<Arc<str>, ContainerSummary>,
}

#[derive(Debug)]
struct Slot {
    name: String,
    holders: BTreeSet<Arc<str>>,
    occupied: bool,
    unresolved: bool,
    reserved: bool,
}

#[derive(Debug)]
struct Gpu {
    uuid: Uuid,
    index: u32,
    minor: u32,
    whole: bool,
}

impl Accelerators {
    pub async fn observe(docker: &Docker, connection: &Connection, discovered: Option<&[DeviceInfo]>, bound: NonZero<usize>) -> Result<Self, MachineError> {
        let missing = || MachineError::GpuInventory { host: connection.host().to_owned() };
        let discovered = discovered.ok_or_else(|| MachineError::MissingCdiInventory { host: connection.host().to_owned() })?;
        let names = discovered
            .iter()
            .filter(|device| device.source.as_deref() == Some(CDI))
            .filter_map(|device| {
                let qualified = device.id.as_deref()?;
                match qualified.split_once('=')? {
                    (NVIDIA_GPU, name) => Some((uuid(name)?, qualified)),
                    _ => None,
                }
            })
            .collect::<BTreeMap<_, _>>();
        match (names.is_empty(), discovered.is_empty()) {
            (true, true) => Ok(Self::default()),
            (true, false) => Err(missing()),
            (false, _) => {
                let listed = docker.list_containers(Some(ListContainersOptions { all: true, ..ListContainersOptions::default() }));
                let (physical, containers, processes) = future::join3(physical(connection), listed, compute_processes(connection)).await;
                let physical = physical?;
                physical.iter().any(|gpu| names.contains_key(&gpu.uuid)).ok_or_else(missing)?;
                let indices = physical.iter().map(|gpu| (gpu.index, gpu.uuid)).collect::<BTreeMap<_, _>>();
                let minors = physical.iter().map(|gpu| (gpu.minor, gpu.uuid)).collect::<BTreeMap<_, _>>();
                let identities = physical.iter().map(|gpu| gpu.uuid).collect::<BTreeSet<_>>();
                let slots = physical
                    .iter()
                    .filter(|gpu| gpu.whole)
                    .filter_map(|gpu| {
                        let name = names.get(&gpu.uuid)?;
                        Some((gpu.uuid, Slot { name: (*name).to_owned(), holders: BTreeSet::new(), occupied: false, unresolved: false, reserved: false }))
                    })
                    .collect();
                let mut pool = stream::iter(containers.map_err(DockerError::from)?)
                    .map(async |summary| {
                        let id = summary.id.as_deref().map(Arc::<str>::from).ok_or_else(|| MachineError::GpuAssignments { container: "unidentified".to_owned() })?;
                        Ok::<_, MachineError>(gone(docker.inspect_container(&id, None).await)?.map(|container| (id, summary, container)))
                    })
                    .buffer_unordered(bound.get())
                    .try_filter_map(async |found| Ok(found))
                    .try_fold(Self { slots, containers: BTreeMap::new() }, async |mut pool, (id, summary, container)| {
                        pool.observe_assignments(id, summary, container, &identities, &indices, &minors)?;
                        Ok(pool)
                    })
                    .await?;
                let active = stream::iter(processes?)
                    .filter(|(gpu, _)| future::ready(pool.slots.contains_key(gpu)))
                    .map(async |(gpu, pid)| {
                        let cgroup = format!("/proc/{pid}/cgroup");
                        let ownership = connection.exec(["cat", "--", &cgroup], &[], Privilege::Login).await.ok();
                        (gpu, ownership)
                    })
                    .buffer_unordered(bound.get())
                    .collect::<Vec<_>>()
                    .await;
                active.into_iter().for_each(|(gpu, cgroup)| {
                    if let Some(slot) = pool.slots.get_mut(&gpu) {
                        let held = cgroup.as_deref().and_then(|groups| str::from_utf8(groups).ok()).is_some_and(|groups| {
                            groups.lines().any(|line| {
                                let components = line.splitn(3, ':').nth(2).into_iter().flat_map(|path| path.split('/'));
                                components.into_iter().any(|part| {
                                    let docker = part.strip_prefix("docker-").and_then(|scope| scope.strip_suffix(".scope")).unwrap_or(part);
                                    slot.holders.contains(docker)
                                })
                            })
                        });
                        slot.unresolved |= cgroup.as_deref().is_none_or(|groups| str::from_utf8(groups).is_err());
                        slot.occupied |= !held;
                    }
                });
                Ok(pool)
            }
        }
    }

    #[must_use]
    pub fn available(&self, mut reusable: impl FnMut(&str) -> bool) -> u32 {
        let count = self.slots.values().filter(|slot| slot.available(&mut reusable)).count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    pub fn holders(&self) -> impl Iterator<Item = &ContainerSummary> { self.containers.values() }

    pub fn occupied_on_host(&self) -> impl Iterator<Item = Uuid> { self.slots.iter().filter_map(|(id, slot)| slot.occupied.then_some(*id)) }

    pub fn unresolved_occupancy(&self) -> impl Iterator<Item = Uuid> { self.slots.iter().filter_map(|(id, slot)| slot.unresolved.then_some(*id)) }

    pub fn claim(&mut self, predecessor: Option<&str>, count: NonZero<u16>) -> Result<DeviceRequest, MachineError> {
        let requested = usize::from(count.get());
        let (retained, free): (Vec<_>, Vec<_>) = self.slots.values_mut().filter(|slot| slot.available(|held| predecessor == Some(held))).partition(|slot| !slot.holders.is_empty());
        let selected = retained.into_iter().chain(free).take(requested).collect::<Vec<_>>();
        (selected.len() == requested).ok_or_else(|| MachineError::GpuCapacity { requested: count, available: selected.len() })?;
        Ok(DeviceRequest {
            driver: Some(CDI.to_owned()),
            device_ids: Some(
                selected
                    .into_iter()
                    .map(|slot| {
                        slot.reserved = true;
                        slot.name.clone()
                    })
                    .collect(),
            ),
            ..DeviceRequest::default()
        })
    }

    fn observe_assignments(
        &mut self,
        id: Arc<str>,
        summary: ContainerSummary,
        container: ContainerInspectResponse,
        identities: &BTreeSet<Uuid>,
        indices: &BTreeMap<u32, Uuid>,
        minors: &BTreeMap<u32, Uuid>,
    ) -> Result<(), MachineError> {
        let unknown = || MachineError::GpuAssignments { container: id.to_string() };
        let host = container.host_config.ok_or_else(unknown)?;
        let inactive = matches!(container.state.and_then(|state| state.status), Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD))
            && matches!(host.restart_policy.as_ref().and_then(|policy| policy.name), None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY));
        match (inactive, host.privileged, host.device_cgroup_rules.as_deref()) {
            (true, _, _) => Ok(()),
            (_, Some(true), _) | (_, _, Some([_, ..])) => Err(unknown()),
            (false, _, _) => {
                let aliases = |name: &str| {
                    uuid(name).filter(|id| identities.contains(id)).or_else(|| {
                        let index = name.strip_prefix("gpu").unwrap_or(name).parse::<u32>().ok()?;
                        indices.get(&index).copied()
                    })
                };
                let mut assigned = BTreeSet::new();
                for request in host.device_requests.into_iter().flatten() {
                    let ids = request.device_ids.as_deref().unwrap_or_default();
                    match (request.driver.as_deref(), ids) {
                        (Some(CDI), [_, ..]) => ids.iter().try_for_each(|name| match name.split_once('=') {
                            Some((kind, _)) if !kind.ends_with("/gpu") => Ok(()),
                            Some((NVIDIA_GPU, "all")) => Ok(assigned.extend(self.slots.keys().copied())),
                            Some((NVIDIA_GPU, name)) => aliases(name)
                                .map(|gpu| {
                                    assigned.insert(gpu);
                                })
                                .ok_or_else(unknown),
                            _ => Err(unknown()),
                        }),
                        (Some(NVIDIA | "") | None, [_, ..]) => ids.iter().try_for_each(|name| {
                            aliases(name)
                                .map(|gpu| {
                                    assigned.insert(gpu);
                                })
                                .ok_or_else(unknown)
                        }),
                        (Some(NVIDIA | "") | None, []) if request.count == Some(-1) => Ok(assigned.extend(self.slots.keys().copied())),
                        _ => Err(unknown()),
                    }?;
                }
                host.devices
                    .into_iter()
                    .flatten()
                    .filter_map(|mapping| mapping.path_on_host)
                    .filter_map(|path| path.strip_prefix("/dev/nvidia").and_then(|device| device.parse::<u32>().ok()).map(|minor| minors.get(&minor).copied().ok_or_else(unknown)))
                    .try_for_each(|gpu| {
                        gpu.map(|gpu| {
                            assigned.insert(gpu);
                        })
                    })?;
                let holds_device = assigned.into_iter().fold(false, |any, uuid| self.slots.get_mut(&uuid).is_some_and(|slot| slot.holders.insert(id.clone())) || any);
                drop(holds_device.then(|| self.containers.insert(id, summary)));
                Ok(())
            }
        }
    }
}

impl Slot {
    fn available(&self, mut reusable: impl FnMut(&str) -> bool) -> bool { !self.reserved && !self.occupied && self.holders.len() <= 1 && self.holders.iter().all(|holder| reusable(holder)) }
}

fn uuid(name: &str) -> Option<Uuid> { name.strip_prefix(WHOLE_GPU)?.parse().ok() }

async fn physical(connection: &Connection) -> Result<Vec<Gpu>, MachineError> {
    let arguments = ["env", "LC_ALL=C", "nvidia-smi", "--query-gpu=uuid,index,minor_number,mig.mode.current", "--format=csv,noheader,nounits"];
    let stdout = connection.exec(arguments, &[], Privilege::Login).await?;
    let invalid = || MachineError::Reading { host: connection.host().to_owned(), field: "NVIDIA GPU identity or MIG state" };
    str::from_utf8(&stdout)
        .map_err(|_| invalid())?
        .lines()
        .map(|line| {
            let mut fields = line.split(',').map(str::trim_ascii);
            let [name, index, minor, mode] = fields.next_chunk().map_err(|_| invalid())?;
            fields.next().is_none().ok_or_else(invalid)?;
            let whole = match mode {
                "Disabled" | "[N/A]" | "N/A" => Ok(true),
                "Enabled" => Ok(false),
                _ => Err(invalid()),
            }?;
            Ok(Gpu { uuid: uuid(name).ok_or_else(invalid)?, index: index.parse().map_err(|_| invalid())?, minor: minor.parse().map_err(|_| invalid())?, whole })
        })
        .collect()
}

async fn compute_processes(connection: &Connection) -> Result<Vec<(Uuid, NonZero<u32>)>, MachineError> {
    let stdout = connection.exec(["nvidia-smi", "--query-compute-apps=gpu_uuid,pid", "--format=csv,noheader,nounits"], &[], Privilege::Login).await?;
    let invalid = || MachineError::Reading { host: connection.host().to_owned(), field: "NVIDIA compute process inventory" };
    str::from_utf8(&stdout)
        .map_err(|_| invalid())?
        .lines()
        .filter_map(|line| {
            let Some((gpu, pid)) = line.split_once(',') else { return Some(Err(invalid())) };
            let gpu = gpu.trim_ascii();
            match gpu.strip_prefix("MIG-") {
                Some(_) => None,
                None => Some(uuid(gpu).ok_or_else(invalid).and_then(|gpu| pid.trim_ascii().parse().map(|pid| (gpu, pid)).map_err(|_| invalid()))),
            }
        })
        .collect()
}
