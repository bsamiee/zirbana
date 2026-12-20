use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum;
use itertools::Itertools;
use serde::Serialize;
use serde::ser::SerializeMap;
use zirbana_docker::project::{Label, Project, belongs, labelled};
use zirbana_document::identity::ProcessReference;
use zirbana_machine::error::MachineError;
use zirbana_machine::host::{Filesystem, Host};
use zirbana_machine::interfaces::Interface;
use zirbana_plan::scheduling::Limits;
use zirbana_ssh::connection::Connection;

use crate::error::DeploymentError;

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
        #[serde(skip)]
        predecessors: BTreeMap<String, String>,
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
    Observed { filesystem: Filesystem },
    Unreadable { storage_error: String },
    Unreported {},
}

impl Observation {
    pub(crate) fn limits(&self) -> Limits {
        let host = &self.machine;
        let gpus = match &self.accelerators {
            Some(Accelerators::Available { assignable, .. }) => Some(*assignable),
            Some(Accelerators::Unavailable { .. }) | None => None,
        };
        match &self.docker {
            Docker::Available { cpus, memory_bytes, storage, .. } => Limits {
                available: true,
                cpus: Some(u32::try_from(cpus.unwrap_or(host.cpus).min(host.cpus)).unwrap_or(u32::MAX)),
                memory_bytes: Some(memory_bytes.unwrap_or(host.memory_bytes).min(host.memory_bytes)),
                gpus,
                disk_bytes: match storage {
                    Storage::Observed { filesystem } => Some(filesystem.available_bytes),
                    _ => None,
                },
                ..Limits::default()
            },
            Docker::Unavailable { .. } => Limits { available: self.bootstrap, cpus: Some(u32::try_from(host.cpus).unwrap_or(u32::MAX)), memory_bytes: Some(host.memory_bytes), ..Limits::default() },
        }
    }

    pub(crate) fn addresses(&self) -> Option<BTreeSet<IpAddr>> {
        self.connectivity.as_ref().ok().map(|interfaces| interfaces.iter().flat_map(|interface| &interface.addresses).map(ipnet::IpNet::addr).filter(|address| !address.is_loopback()).collect())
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
        let Host { cpus, memory_bytes, operating_system, kernel, architecture, .. } = &self.machine;
        write!(f, "{cpus} CPUs, {} memory, {operating_system} {kernel} ({architecture})", bytesize::ByteSize(*memory_bytes))?;
        match &self.docker {
            Docker::Available { name, version, storage, .. } => {
                write!(f, ", Docker {}", version.as_deref().unwrap_or("version unavailable"))?;
                name.iter().try_for_each(|name| write!(f, " on {name}"))?;
                match storage {
                    Storage::Observed { filesystem } => write!(f, ", {} available storage", bytesize::ByteSize(filesystem.available_bytes)),
                    Storage::Unreadable { storage_error } => write!(f, ", Docker storage unknown ({storage_error})"),
                    Storage::Unreported {} => f.write_str(", Docker storage root unreported"),
                }
            }
            Docker::Unavailable { error } => write!(f, ", Docker unavailable ({error})"),
        }?;
        if self.bootstrap {
            f.write_str(", Docker baseline precedes disk admission")?;
        }
        match &self.accelerators {
            Some(Accelerators::Available { assignable, .. }) => write!(f, ", {assignable} allocatable GPUs")?,
            Some(Accelerators::Unavailable { error }) => write!(f, ", GPU availability unknown ({error})")?,
            None => {}
        }
        self.machine.pressure.iter().try_for_each(|(resource, measured)| match measured {
            Ok(pressure) => {
                write!(f, ", {resource} pressure {:.2}% over 10s", pressure.some.avg10)?;
                pressure.full.iter().try_for_each(|stall| write!(f, " ({:.2}% all non-idle tasks stalled)", stall.avg10))
            }
            Err(error) => write!(f, ", {resource} pressure unknown ({error})"),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn observe(connection: &Connection, project: &Project, names: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Observation, DeploymentError> {
    let engine = zirbana_docker::endpoint::dialed(connection);
    let active = async {
        let Some(engine) = engine.as_ref().ok() else { return BTreeMap::new() };
        engine
            .project_containers(project)
            .await
            .into_iter()
            .flatten()
            .filter(|native| native.id.is_some() && native.state == Some(ContainerSummaryStateEnum::RUNNING))
            .filter_map(|native| ProcessReference::from_hostname(labelled(native.labels.as_ref(), Label::Application)?).ok())
            .counts()
            .into_iter()
            .collect()
    };
    let (host, running) = tokio::join!(collect(connection, engine.as_ref(), project, names, bound), active);
    let host = host?;
    let bootstrap = matches!(host.docker, Docker::Unavailable { .. })
        && zirbana_machine::baseline::Baseline::observe(connection).await.is_ok_and(|baseline| baseline.preparation().changes().iter().any(|change| matches!(change, zirbana_machine::baseline::Change::Docker(_))));
    Ok(Observation { running, bootstrap, ..host })
}

pub(crate) async fn reached(connection: &Connection, engine: &zirbana_docker::endpoint::Docker, project: &Project, names: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Observation, DeploymentError> {
    collect(connection, Ok(engine), project, names, bound).await
}

async fn collect(
    connection: &Connection,
    engine: Result<&zirbana_docker::endpoint::Docker, &zirbana_docker::error::DockerError>,
    project: &Project,
    names: &BTreeSet<String>,
    bound: NonZero<usize>,
) -> Result<Observation, DeploymentError> {
    let docker = async {
        let engine = engine.map_err(|error| Report::new(error).to_string())?;
        let info = engine.info().await.map_err(|error| Report::new(error).to_string())?;
        let storage = async {
            match info.docker_root_dir.as_deref() {
                Some(path) => match Filesystem::observe(connection, Path::new(path)).await {
                    Ok(filesystem) => Storage::Observed { filesystem },
                    Err(error) => Storage::Unreadable { storage_error: Report::new(error).to_string() },
                },
                None => Storage::Unreported {},
            }
        };
        let accelerators = async {
            match names.is_empty() {
                true => None,
                false => {
                    let surveyed = async {
                        let inventory = zirbana_machine::devices::Accelerators::observe(engine, connection, info.discovered_devices.as_deref(), bound).await.map_err(crate::error::DriverError::from)?;
                        let predecessors = inventory
                            .holders()
                            .filter(|container| belongs(container.labels.as_ref(), project))
                            .flat_map(|container| {
                                container.names.iter().flatten().filter_map(|name| {
                                    let name = name.trim_start_matches('/');
                                    names.contains(name).then_some((name.to_owned(), container.id.clone()?))
                                })
                            })
                            .collect::<BTreeMap<_, _>>();
                        let reusable = predecessors.values().map(String::as_str).collect::<BTreeSet<_>>();
                        let assignable = inventory.available(|holder| reusable.contains(holder));
                        Ok::<_, DeploymentError>(Accelerators::Available { assignable, inventory, predecessors })
                    }
                    .await;
                    Some(surveyed.unwrap_or_else(|error| Accelerators::Unavailable { error: Report::new(error).to_string() }))
                }
            }
        };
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
    let (machine, docker, interfaces) = tokio::join!(Host::observe(connection), docker, Interface::observe(connection));
    let (docker, accelerators) = docker.unwrap_or_else(|error| (Docker::Unavailable { error }, None));
    let connectivity = interfaces.map_err(Arc::new);
    Ok(Observation { machine: machine.map_err(crate::error::DriverError::from)?, docker, accelerators, connectivity, running: BTreeMap::new(), bootstrap: false })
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

fn positive(value: Option<i64>) -> Option<u64> { value.and_then(|value| u64::try_from(value).ok()).filter(|&value| value > 0) }
