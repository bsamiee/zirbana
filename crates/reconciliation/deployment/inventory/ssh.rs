use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;
use std::sync::Arc;

use bollard::models::{ContainerInspectResponse, ContainerSummaryStateEnum, DeviceRequest};
use futures::future::OptionFuture;
use itertools::Itertools;
use serde::Serialize;
use serde::ser::SerializeMap;
use zirbana_docker::access::{GROUP, RELEASE};
use zirbana_docker::endpoint::dialed;
use zirbana_docker::DockerError;
use zirbana_docker::project::{Label, Project, belongs, labelled};
use zirbana_document::identity::ProcessReference;
use zirbana_document::names::Name;
use zirbana_machine::access::DockerState;
use zirbana_machine::MachineError;
use zirbana_machine::host::Host;
use zirbana_machine::network::Interface;
use zirbana_machine::storage::Filesystem;
use zirbana_plan::resources::Run;
use zirbana_plan::scheduling::Limits;
use zirbana_ssh::connection::Connection;

use crate::application::process::process_name;
use crate::{DeploymentError, DriverError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Observation {
    #[serde(flatten)]
    pub machine: Host,
    pub docker: Docker,
    #[serde(serialize_with = "interfaces")]
    pub connectivity: Result<Vec<Interface>, Arc<MachineError>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accelerators: Option<Accelerators>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", serialize_with = "running")]
    pub running: BTreeMap<ProcessReference, usize>,
    #[serde(rename = "runningError", skip_serializing_if = "Option::is_none")]
    running_error: Option<String>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub bootstrap: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum Accelerators {
    Available {
        assignable: u32,
        #[serde(skip)]
        inventory: zirbana_machine::devices::Accelerators,
    },
    Unavailable {
        error: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Docker {
    Available {
        id: Option<String>,
        name: Option<String>,
        version: Option<String>,
        distribution: Option<String>,
        cpus: Option<u64>,
        memory_bytes: Option<u64>,
        storage_driver: Option<String>,
        running_containers: Option<u64>,
        #[serde(flatten)]
        storage: Storage,
    },
    Unavailable {
        error: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all_fields = "camelCase", untagged)]
pub enum Storage {
    Observed { filesystem: Box<Filesystem> },
    Unreadable { storage_error: String },
    Unreported,
}

#[derive(Debug)]
pub(crate) struct GpuWorkloads<'placement>(BTreeMap<String, GpuWorkload<'placement>>);

#[derive(Debug)]
struct GpuWorkload<'placement> {
    process: &'placement ProcessReference,
    replica: Option<NonZero<usize>>,
    count: NonZero<u16>,
}

impl<'placement> GpuWorkloads<'placement> {
    pub(crate) fn from_runs<Assignment: 'placement>(project: &Project, runs: impl IntoIterator<Item = (&'placement Run<Assignment>, NonZero<usize>)>) -> Self {
        Self(
            runs.into_iter()
                .filter_map(|(run, copies)| Some((run, copies, run.gpus?)))
                .flat_map(|(run, copies, count)| {
                    (1..=copies.get()).filter_map(NonZero::new).map(move |replica| {
                        let replica = (!run.once.is_task()).then_some(replica);
                        let name = process_name(project, run.process.app.name(), &run.process.process, replica);
                        (name, GpuWorkload { process: &run.process, replica, count })
                    })
                })
                .collect(),
        )
    }

    fn requests(&self) -> BTreeMap<String, NonZero<u16>> { self.0.iter().map(|(name, workload)| (name.clone(), workload.count)).collect() }

    fn predecessor<'native>(&self, project: &Project, container: &'native ContainerInspectResponse) -> Option<&'native str> {
        let name = container.name.as_deref()?.trim_start_matches('/');
        let workload = self.0.get(name)?;
        let labels = container.config.as_ref()?.labels.as_ref();
        let application = labelled(labels, Label::Application).and_then(|host| ProcessReference::from_hostname(host).ok());
        (workload.replica.is_some()
            && belongs(labels, project)
            && labelled(labels, Label::Session).is_none()
            && labelled(labels, Label::Name) == Some(name)
            && application.as_ref() == Some(workload.process))
        .then_some(name)
    }

    pub(crate) fn claim(
        self,
        target: &Name,
        inventory: &zirbana_machine::devices::Accelerators,
    ) -> Result<BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>, DeploymentError> {
        let mut claimed = inventory.claim(&self.requests()).map_err(DriverError::from)?;
        self.0
            .into_iter()
            .map(|(name, GpuWorkload { process, replica, .. })| {
                let replica = replica.unwrap_or(NonZero::<usize>::MIN);
                let request = claimed.remove(&name).ok_or_else(|| DeploymentError::Unsupported {
                    target: target.clone(),
                    reason: format!("no GPU assignment for {process} replica {replica}"),
                })?;
                Ok(((process.clone(), replica), request))
            })
            .collect()
    }
}

impl Observation {
    pub(crate) fn limits(&self) -> Limits {
        let host = &self.machine;
        let host_cpus = host.cpus.0.as_ref().ok().map(|cpus| cpus.get());
        let host_memory = host.memory.0.as_ref().ok().map(|memory| memory.total.get());
        let gpus = match &self.accelerators {
            Some(Accelerators::Available { assignable, .. }) => Some(*assignable),
            Some(Accelerators::Unavailable { .. }) | None => None,
        };
        match &self.docker {
            Docker::Available { cpus, memory_bytes, storage, .. } => Limits {
                available: true,
                cpus: host_cpus.into_iter().chain(cpus.map(|count| u32::try_from(count).unwrap_or(u32::MAX))).min(),
                memory_bytes: host_memory.into_iter().chain(*memory_bytes).min(),
                gpus,
                disk_bytes: storage.writable_bytes(),
                ..Limits::default()
            },
            Docker::Unavailable { .. } => Limits { available: self.bootstrap, cpus: host_cpus, memory_bytes: host_memory, ..Limits::default() },
        }
    }

    pub(crate) fn addresses(&self) -> Option<BTreeSet<IpAddr>> {
        self.connectivity.as_ref().ok().map(|interfaces| interfaces.iter().flat_map(Interface::routable_addresses).collect())
    }
}

impl Storage {
    fn writable_bytes(&self) -> Option<u64> {
        match self {
            Self::Observed { filesystem } => filesystem.writable_bytes(),
            Self::Unreadable { .. } | Self::Unreported => None,
        }
    }
}

impl Docker {
    pub(super) fn identity(&self) -> Option<&str> {
        match self {
            Self::Available { id, .. } => id.as_deref(),
            Self::Unavailable { .. } => None,
        }
    }
}

impl fmt::Display for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Host { cpus, memory, operating_system, kernel, architecture, .. } = &self.machine;
        write!(f, "{operating_system} {kernel} ({architecture})")?;
        match &cpus.0 {
            Ok(cpus) => write!(f, ", {cpus} CPUs")?,
            Err(error) => write!(f, ", CPU count unknown ({})", Report::new(error.as_ref()))?,
        }
        match &memory.0 {
            Ok(memory) => write!(f, ", {} memory", bytesize::ByteSize(memory.total.get()))?,
            Err(error) => write!(f, ", memory unknown ({})", Report::new(error.as_ref()))?,
        }
        match &self.docker {
            Docker::Available { name, version, storage, .. } => {
                write!(f, ", Docker {}", version.as_deref().unwrap_or("version unavailable"))?;
                name.iter().try_for_each(|name| write!(f, " on {name}"))?;
                match storage {
                    Storage::Observed { filesystem } => match filesystem.writable_bytes() {
                        Some(bytes) => write!(f, ", {} available storage", bytesize::ByteSize(bytes)),
                        None => match filesystem.mount.0.as_ref() {
                            Ok(_) => f.write_str(", Docker storage writability unknown"),
                            Err(error) => write!(f, ", Docker storage unknown ({})", Report::new(error.as_ref())),
                        },
                    },
                    Storage::Unreadable { storage_error } => write!(f, ", Docker storage unknown ({storage_error})"),
                    Storage::Unreported => f.write_str(", Docker storage root unreported"),
                }
            }
            Docker::Unavailable { error } => write!(f, ", Docker unavailable ({error})"),
        }?;
        if self.bootstrap { f.write_str(", Docker baseline precedes disk admission")? }
        match &self.accelerators {
            Some(Accelerators::Available { assignable, .. }) => write!(f, ", {assignable} allocatable GPUs")?,
            Some(Accelerators::Unavailable { error }) => write!(f, ", GPU availability unknown ({error})")?,
            None => {}
        }
        self.running_error.iter().try_for_each(|error| write!(f, ", running processes unknown ({error})"))?;
        self.machine.pressure.iter().try_for_each(|(resource, measured)| match &measured.0 {
            Ok(pressure) => {
                write!(f, ", {resource} pressure {:.2}% over 10s", pressure.some.avg10)?;
                pressure.full.iter().try_for_each(|stall| write!(f, " ({:.2}% all non-idle tasks stalled)", stall.avg10))
            }
            Err(error) => write!(f, ", {resource} pressure unknown ({})", Report::new(error.as_ref())),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn observe(connection: &Connection, project: &Project, workloads: &GpuWorkloads<'_>, bound: NonZero<usize>) -> Result<Observation, DeploymentError> {
    let engine = dialed(connection);
    let active = async {
        let engine = engine.as_ref().map_err(|error| Report::new(error).to_string())?;
        let containers = engine.project_containers(project).await.map_err(|error| Report::new(error).to_string())?;
        Ok::<_, String>(containers
            .into_iter()
            .filter(|native| native.id.is_some() && native.state == Some(ContainerSummaryStateEnum::RUNNING) && project.current_container(native))
            .filter_map(|native| ProcessReference::from_hostname(labelled(native.labels.as_ref(), Label::Application)?).ok())
            .counts()
            .into_iter()
            .collect())
    };
    let (host, running) = tokio::join!(collect(connection, engine.as_ref(), project, workloads, bound), active);
    let host = host?;
    let bootstrap = matches!(host.docker, Docker::Unavailable { .. })
        && DockerState::observe(connection, GROUP).await.is_ok_and(|state| !state.changes(&RELEASE).is_empty());
    let (running, running_error) = match running {
        Ok(running) => (running, None),
        Err(error) => (BTreeMap::new(), Some(error)),
    };
    Ok(Observation { running, running_error, bootstrap, ..host })
}

pub(crate) async fn reached(connection: &Connection, engine: &zirbana_docker::endpoint::Docker, project: &Project, workloads: &GpuWorkloads<'_>, bound: NonZero<usize>) -> Result<Observation, DeploymentError> {
    collect(connection, Ok(engine), project, workloads, bound).await
}

async fn collect(
    connection: &Connection,
    engine: Result<&zirbana_docker::endpoint::Docker, &DockerError>,
    project: &Project,
    workloads: &GpuWorkloads<'_>,
    bound: NonZero<usize>,
) -> Result<Observation, DeploymentError> {
    let docker = async {
        let engine = engine.map_err(|error| Report::new(error).to_string())?;
        let info = engine.info().await.map_err(|error| Report::new(error).to_string())?;
        let storage = async {
            match info.docker_root_dir.as_deref().filter(|path| !path.is_empty()) {
                Some(path) => match Filesystem::observe(connection, Path::new(path)).await {
                    Ok(filesystem) => Storage::Observed { filesystem: Box::new(filesystem) },
                    Err(error) => Storage::Unreadable { storage_error: Report::new(error).to_string() },
                },
                None => Storage::Unreported,
            }
        };
        let accelerators = OptionFuture::from((!workloads.0.is_empty()).then(async || {
            let observed = zirbana_machine::devices::Accelerators::observe(engine, connection, info.discovered_devices.as_deref(), bound, |container| {
                workloads.predecessor(project, container)
            }).await;
            match observed {
                Ok(inventory) => Accelerators::Available { assignable: inventory.available(&workloads.requests()), inventory },
                Err(error) => Accelerators::Unavailable { error: Report::new(error).to_string() },
            }
        }));
        let (storage, accelerators) = tokio::join!(storage, accelerators);
        Ok::<_, String>((
            Docker::Available {
                id: info.id.filter(|id| !id.is_empty()),
                name: info.name,
                version: info.server_version,
                distribution: info.operating_system,
                cpus: positive(info.ncpu),
                memory_bytes: positive(info.mem_total),
                storage_driver: info.driver,
                running_containers: info.containers_running.and_then(|count| u64::try_from(count).ok()),
                storage,
            },
            accelerators,
        ))
    };
    let (machine, docker, interfaces) = tokio::join!(Host::observe(connection), Box::pin(docker), Interface::observe(connection));
    let (docker, accelerators) = docker.unwrap_or_else(|error| (Docker::Unavailable { error }, None));
    let connectivity = interfaces.map_err(Arc::new);
    Ok(Observation { machine: machine.map_err(DriverError::from)?, docker, connectivity, accelerators, running: BTreeMap::new(), running_error: None, bootstrap: false })
}

fn interfaces<S: serde::Serializer>(reading: &Result<Vec<Interface>, Arc<MachineError>>, serializer: S) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(1))?;
    match reading {
        Ok(interfaces) => map.serialize_entry("interfaces", interfaces)?,
        Err(error) => map.serialize_entry("error", &Report::new(error).to_string())?,
    }
    map.end()
}

fn running<S: serde::Serializer>(running: &BTreeMap<ProcessReference, usize>, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(running) }

fn positive(value: Option<i64>) -> Option<u64> { value.and_then(|value| u64::try_from(value).ok()).and_then(NonZero::new).map(NonZero::get) }
