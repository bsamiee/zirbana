use core::error::Error;
use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;
use std::sync::Arc;

use bollard::models::{ContainerInspectResponse, ContainerSummary, ContainerSummaryStateEnum, DeviceRequest, PortSummaryTypeEnum, SystemInfo};
use bytesize::ByteSize;
use futures::future::OptionFuture;
use serde::Serialize;
use serde_with::{serde_as, skip_serializing_none};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_docker::devices::DeviceError;
use zirbana_docker::{Daemon, DockerError, Label, Project};
use zirbana_machine::docker::{GROUP, Installation, RELEASE};
use zirbana_machine::facts::network::Interface;
use zirbana_machine::facts::storage::Filesystem;
use zirbana_machine::facts::{Fact, Host};
use zirbana_placement::resources::Run;
use zirbana_placement::scheduling::Limits;

use crate::DeploymentError;
use crate::application::container::process_name;
use crate::ownership::{WorkloadLabel, labelled};
use crate::report::outcomes::Outcome;

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[skip_serializing_none]
#[derive(Debug, Serialize)]
pub struct Observation {
    #[serde(flatten)]
    pub machine: Host,
    #[serde_as(as = "Outcome")]
    pub docker: Result<Docker, Arc<DockerError>>,
    pub connectivity: Fact<Vec<Interface>>,
    #[serde_as(as = "Option<Outcome>")]
    pub accelerators: Option<Result<Accelerators, DeviceError>>,
    #[serde_as(as = "Option<Outcome>")]
    containers: Option<Result<BTreeMap<String, Container>, Arc<DockerError>>>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub bootstrap: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Container {
    pub(crate) id: String,
    pub(crate) process: Option<ProcessReference>,
    pub(crate) running: bool,
    pub(crate) release: Option<uuid::Uuid>,
    bridge: Option<IpAddr>,
    ports: Vec<(u16, SocketAddr)>,
}

impl Container {
    fn read(native: &ContainerSummary, bridge: &str) -> Option<Self> {
        let id = native.id.clone()?;
        let bridge = native
            .network_settings
            .as_ref()
            .and_then(|settings| settings.networks.as_ref()?.get(bridge))
            .and_then(|endpoint| endpoint.ip_address.iter().chain(&endpoint.global_ipv6_address).find_map(|address| address.parse::<IpAddr>().ok().map(|ip| ip.to_canonical())));
        let ports = native
            .ports
            .iter()
            .flatten()
            .filter(|port| port.typ == Some(PortSummaryTypeEnum::TCP))
            .filter_map(|port| {
                let ip = port.ip.as_ref()?.parse::<IpAddr>().ok()?.to_canonical();
                let outer = NonZero::new(port.public_port?)?;
                Some((port.private_port, SocketAddr::new(ip, outer.get())))
            })
            .collect();
        let process = labelled(native.labels.as_ref(), WorkloadLabel::Application).and_then(|host| ProcessReference::from_hostname(host).ok());
        let release = labelled(native.labels.as_ref(), WorkloadLabel::Release).and_then(|release| release.parse().ok());
        Some(Self { id, process, running: native.state == Some(ContainerSummaryStateEnum::RUNNING), release, bridge, ports })
    }

    pub(crate) fn endpoint(&self, origin: Option<IpAddr>, port: u16) -> Option<SocketAddr> {
        match origin.as_ref().map(IpAddr::to_canonical) {
            Some(ip) => self.ports.iter().find_map(|&(inside, outside)| (inside == port && outside.ip() == ip).then_some(outside)),
            None => self.bridge.map(|ip| SocketAddr::new(ip, port)),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Accelerators {
    pub assignable: u32,
    #[serde(skip)]
    pub inventory: zirbana_docker::devices::Accelerators,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Docker {
    pub id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub distribution: Option<String>,
    pub cpus: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub storage_driver: Option<String>,
    pub running_containers: Option<u64>,
    pub filesystem: Option<Fact<Filesystem>>,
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
                        let replica = (!run.trigger.is_task()).then_some(replica);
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
        let application = labelled(labels, WorkloadLabel::Application).and_then(|host| ProcessReference::from_hostname(host).ok());
        (workload.replica.is_some()
            && project.owns(labels)
            && labelled(labels, Label::Session).is_none()
            && labelled(labels, Label::Name) == Some(name)
            && application.as_ref() == Some(workload.process))
        .then_some(name)
    }

    pub(crate) fn claim(self, target: &Name, inventory: &zirbana_docker::devices::Accelerators) -> Result<BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>, DeploymentError> {
        let mut claimed = inventory.claim(&self.requests())?;
        self.0
            .into_iter()
            .map(|(name, GpuWorkload { process, replica, .. })| {
                let replica = replica.unwrap_or(NonZero::<usize>::MIN);
                let request = claimed.remove(&name).ok_or_else(|| DeploymentError::Unsupported { target: target.clone(), reason: format!("no GPU assignment for {process} replica {replica}") })?;
                Ok(((process.clone(), replica), request))
            })
            .collect()
    }
}

impl Observation {
    pub(crate) fn limits(&self) -> Limits {
        let (cpus, memory, docker) = (self.machine.cpus.0.as_ref().ok(), self.machine.memory.0.as_ref().ok(), self.docker.as_ref().ok());
        let docker_cpus = docker.and_then(|docker| docker.cpus).map(|count| u32::try_from(count).unwrap_or(u32::MAX));
        Limits {
            available: docker.is_some() || self.bootstrap,
            cpus: cpus.map(|cpus| cpus.get()).into_iter().chain(docker_cpus).min(),
            memory_bytes: memory.map(|memory| memory.total.get()).into_iter().chain(docker.and_then(|docker| docker.memory_bytes)).min(),
            gpus: self.accelerators.as_ref().and_then(|observed| Some(observed.as_ref().ok()?.assignable)),
            disk_bytes: docker.and_then(|docker| docker.filesystem.as_ref()?.0.as_ref().ok()?.writable_bytes()),
            ..Limits::default()
        }
    }

    pub(crate) fn addresses(&self) -> Option<BTreeSet<IpAddr>> { self.connectivity.0.as_ref().ok().map(|interfaces| interfaces.iter().flat_map(Interface::routable_addresses).collect()) }

    pub(crate) fn containers(&self) -> Option<&BTreeMap<String, Container>> { self.containers.as_ref()?.as_ref().ok() }

    pub(crate) fn engine(&self) -> Option<&str> { self.docker.as_ref().ok()?.id.as_deref() }
}

impl fmt::Display for Observation {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine: Host { cpus, memory, operating_system, kernel, architecture, pressure, .. }, docker, accelerators, containers, bootstrap, .. } = self;
        write!(out, "{operating_system} {kernel} ({architecture})")?;
        known(out, "CPU count", &cpus.0, |out, cpus| write!(out, ", {cpus} CPUs"))?;
        known(out, "memory", &memory.0, |out, memory| write!(out, ", {} memory", ByteSize(memory.total.get())))?;
        known(out, "Docker", docker, |out, Docker { name, version, filesystem, .. }| {
            write!(out, ", Docker {}", version.as_deref().unwrap_or("version unavailable"))?;
            name.iter().try_for_each(|name| write!(out, " on {name}"))?;
            let Some(filesystem) = filesystem else { return out.write_str(", Docker storage root unreported") };
            known(out, "Docker storage", &filesystem.0, |out, filesystem| match filesystem.writable_bytes() {
                Some(bytes) => write!(out, ", {} available storage", ByteSize(bytes)),
                None => known(out, "Docker storage", &filesystem.mount.0, |out, _| out.write_str(", Docker storage writability unknown")),
            })
        })?;
        if *bootstrap {
            out.write_str(", Docker baseline precedes disk admission")?;
        }
        accelerators.iter().try_for_each(|observed| known(out, "GPU availability", observed, |out, Accelerators { assignable, .. }| write!(out, ", {assignable} allocatable GPUs")))?;
        containers.iter().try_for_each(|observed| known(out, "running processes", observed, |_, _| Ok(())))?;
        pressure.iter().try_for_each(|(resource, measured)| {
            known(out, &format!("{resource} pressure"), &measured.0, |out, load| {
                write!(out, ", {resource} pressure {:.2}% over 10s", load.some.avg10)?;
                load.full.iter().try_for_each(|stall| write!(out, " ({:.2}% all non-idle tasks stalled)", stall.avg10))
            })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn current<'inventory>(project: &'inventory Project, containers: &'inventory [ContainerSummary]) -> impl Iterator<Item = (Cow<'inventory, str>, &'inventory ContainerSummary)> + Clone {
    containers.iter().filter_map(move |native| {
        let labels = native.labels.as_ref();
        let name = labelled(labels, Label::Name)?;
        let name = name.parse::<Id<{ Kind::Container }>>().map_or(Cow::Borrowed(name), |container| Cow::Owned(project.container_name(container.name())));
        let canonical = project.runs_currently(native) && labelled(labels, Label::Session).is_none() && native.names.iter().flatten().any(|actual| actual.trim_start_matches('/') == name.as_ref());
        canonical.then_some((name, native))
    })
}

pub(crate) type Engine = (zirbana_docker::Docker, Daemon, zirbana_docker::projects::Observation);

pub(crate) async fn observe(connection: &zirbana_ssh::Client, project: &Project, workloads: &GpuWorkloads<'_>, bound: NonZero<usize>) -> Result<(Observation, Option<Engine>), DeploymentError> {
    let host = zirbana_machine::Machine::from(connection.clone());
    let engine = async {
        let engine = zirbana_docker::Docker::connect(zirbana_docker::Host::from(connection))?;
        let (daemon, held) = tokio::join!(engine.daemon(), engine.observe_project(project, bound));
        let held = held.map_err(|failures| failures.into_iter().next().unwrap_or_else(|| DockerError::Missing { subject: project.to_string() }));
        let (daemon, held) = (daemon?, held?);
        let root = daemon.info.docker_root_dir.as_deref().filter(|path| !path.is_empty()).map(Path::new);
        let filesystem = OptionFuture::from(root.map(async |path| Fact::from(Filesystem::observe(&host, path).await)));
        let accelerators = OptionFuture::from((!workloads.0.is_empty()).then(async || {
            let discovered = daemon.info.discovered_devices.as_deref();
            let inventory = zirbana_docker::devices::Accelerators::observe(&engine, &host, discovered, bound, |container| workloads.predecessor(project, container)).await?;
            Ok(Accelerators { assignable: inventory.available(&workloads.requests()), inventory })
        }));
        let (filesystem, accelerators) = tokio::join!(filesystem, accelerators);
        Ok::<_, DockerError>((Docker::read(&daemon.info, filesystem), accelerators, (engine, daemon, held)))
    };
    let (machine, engine, interfaces) = tokio::join!(Host::observe(&host), Box::pin(engine), Interface::observe(&host));
    let (docker, accelerators, engine) = match engine {
        Ok((docker, accelerators, engine)) => (Ok(docker), accelerators, Some(engine)),
        Err(error) => (Err(Arc::new(error)), None, None),
    };
    let bridge = project.network().name;
    let owned = engine.iter().flat_map(|(_, _, held)| &held.listed).filter(|native| project.owns(native.labels.as_ref())).cloned().collect::<Vec<_>>();
    let containers = current(project, &owned).filter_map(|(name, native)| Some((name.into_owned(), Container::read(native, &bridge)?))).collect();
    let containers = docker.as_ref().map(|_| containers).map_err(Arc::clone);
    let bootstrap = docker.is_err() && Installation::observe(&host, GROUP).await.is_ok_and(|state| !state.changes(&RELEASE).is_empty());
    Ok((Observation { machine: machine?, docker, connectivity: interfaces.into(), accelerators, containers: Some(containers), bootstrap }, engine))
}

impl Docker {
    fn read(info: &SystemInfo, filesystem: Option<Fact<Filesystem>>) -> Self {
        Self {
            id: info.id.clone().filter(|id| !id.is_empty()),
            name: info.name.clone(),
            version: info.server_version.clone(),
            distribution: info.operating_system.clone(),
            cpus: positive(info.ncpu),
            memory_bytes: positive(info.mem_total),
            storage_driver: info.driver.clone(),
            running_containers: info.containers_running.and_then(|count| u64::try_from(count).ok()),
            filesystem,
        }
    }
}

fn known<T, E: Error>(out: &mut fmt::Formatter<'_>, subject: &str, reading: &Result<T, E>, show: impl FnOnce(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
    match reading {
        Ok(value) => show(out, value),
        Err(error) => write!(out, ", {subject} unknown ({})", Report::new(error)),
    }
}

fn positive(value: Option<i64>) -> Option<u64> { value.and_then(|value| u64::try_from(value).ok()).and_then(NonZero::new).map(NonZero::get) }
