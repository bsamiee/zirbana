use core::error::Error;
use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::Path;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, DeviceRequest, HostConfig};
use bytesize::ByteSize;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{NEBTreeSet, nev};
use oci_spec::image::Arch;
use serde::Serialize;
use serde_with::serde_as;
use tokio::net::lookup_host;
use tokio::time::Instant;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_docker::containers::names;
use zirbana_docker::devices::DeviceError;
use zirbana_docker::{Daemon, DockerError, Label, Project, projects};
use zirbana_machine::docker::{Configuration, GROUP, Installation, RELEASE, Registries};
use zirbana_machine::facts::network::{Interface, Socket};
use zirbana_machine::facts::storage::Filesystem;
use zirbana_machine::facts::{Fact, Host};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::inventory::{Availability, Compute, Limits};
use zirbana_placement::resources::Run;
use zirbana_service_manager::supervision::Scope;

use crate::DeploymentError;
use crate::changes::observation::ObservedState;
use crate::errors::{ErrorReport, Outcome};
use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled, service_engine};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{manager, service_prefix};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

pub(crate) struct Reached {
    pub connection: zirbana_ssh::Client,
    pub engine: Option<Engine>,
    pub at: Instant,
}

impl Reached {
    pub(crate) fn host(machine: &Machine, reached: Option<&Self>) -> Option<String> {
        reached.map(|reached| reached.connection.host().to_owned()).or_else(|| if let Capacity::Ssh(ssh) = &machine.capacity { Some(ssh.host.to_string()) } else { None })
    }

    pub(crate) fn current(&self, within: Duration) -> Option<&Engine> { self.engine.as_ref().filter(|_| !self.connection.is_closed() && self.at.elapsed() < within) }

    pub(crate) fn containers(&self) -> Option<&projects::Observation> { self.engine.as_ref().map(|engine| &engine.observed) }
}

#[derive(Clone)]
pub(crate) struct Engine {
    pub docker: zirbana_docker::Docker,
    pub daemon: Daemon,
    pub observed: projects::Observation,
}

// --- [SERVERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Provision {
    #[display("allocate provider server")]
    Allocate,
    #[display("complete server initialization")]
    Initialize,
    #[display("adopt provider server")]
    Adopt,
    #[display("resize provider server with downtime")]
    Resize,
    #[display("start provider server")]
    Start,
}

impl Provision {
    #[must_use]
    pub const fn is_reconnecting(self) -> bool {
        match self {
            Self::Allocate | Self::Initialize | Self::Resize | Self::Start => true,
            Self::Adopt => false,
        }
    }
}

impl From<Option<Provision>> for ObservedState {
    fn from(provision: Option<Provision>) -> Self {
        let differing = |field: &str| Self::Differs(NEBTreeSet::new(field.to_owned()));
        match provision {
            None | Some(Provision::Initialize) => Self::Current,
            Some(Provision::Allocate | Provision::Adopt) => differing("object"),
            Some(Provision::Resize) => differing("capacity"),
            Some(Provision::Start) => differing("running"),
        }
    }
}

// --- [FACTS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[schemars(rename = "HostFacts")]
pub struct Facts {
    #[serde(flatten)]
    pub machine: Host,
    pub docker: Runtime,
    pub connectivity: Fact<Vec<Interface>>,
    #[serde(skip)]
    pub(crate) login: Option<(SocketAddr, SocketAddr)>,
    #[serde(skip)]
    pub(crate) dialed: Vec<IpAddr>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase")]
#[schemars(rename = "HostRuntime")]
pub enum Runtime {
    Answering(Box<Docker>),
    Absent {
        #[serde_as(as = "ErrorReport")]
        #[schemars(with = "String")]
        reason: DeploymentError,
    },
    Unread {
        #[serde_as(as = "ErrorReport")]
        #[schemars(with = "String")]
        reason: DeploymentError,
    },
    Unused,
}

impl Runtime {
    fn answering(&self) -> Option<&Docker> { if let Self::Answering(docker) = self { Some(docker) } else { None } }

    pub(crate) fn is_silent(&self) -> bool {
        match self {
            Self::Answering(docker) => docker.containers.is_err(),
            Self::Unread { .. } => true,
            Self::Absent { .. } | Self::Unused => false,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(crate) struct Container {
    pub(crate) id: String,
    process: Option<ProcessReference>,
    pub(crate) running: bool,
    pub(crate) release: Option<uuid::Uuid>,
    #[serde(skip)]
    workload: Option<(Address, Compute)>,
}

impl Container {
    fn read<'held>(project: &Project, native: &'held zirbana_docker::containers::Container) -> Option<(&'held str, Self)> {
        let labels = native.labels();
        let name = unit(project, native)?;
        let (id, component) = (native.id.clone(), Component::read(labels));
        let release = labelled(labels, WorkloadLabel::Release).and_then(|release| release.parse().ok());
        let running = native.is_running();
        let owner = || match component.as_ref()? {
            Component::Process { process, replica: Some(_) } => Some(Address::from(process)),
            Component::Container(container) => Some(Address::from(container)),
            Component::Service { instance, role: ServiceRole::Server } => (service_engine(labels) != Some(ServiceEngine::Traefik)).then(|| Segment::Instance(instance.clone()).into()),
            Component::Process { replica: None, .. } | Component::Service { role: ServiceRole::Pooler | ServiceRole::Router, .. } | Component::Ingress | Component::Tunnel(_) => None,
        };
        let workload = running.then(owner).flatten().map(|address| (address, native.inspection.host_config.as_ref().map_or_default(Self::compute)));
        let process = match component {
            Some(Component::Process { process, .. }) => Some(process),
            Some(Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_)) | None => None,
        };
        Some((name, Self { id, process, running, release, workload }))
    }

    fn compute(limits: &HostConfig) -> Compute {
        let devices = limits.device_requests.iter().flatten().flat_map(|request| request.device_ids.iter().flatten()).count();
        let positive = |value: Option<i64>| NonZero::new(u64::try_from(value?).ok()?);
        Compute {
            cpus: positive(limits.nano_cpus).and_then(|nanos| Cpus::from_thousandths(u32::try_from(nanos.get().div_ceil(1_000_000)).ok()?)),
            memory: positive(limits.memory).map(Size),
            gpus: u16::try_from(devices).ok().and_then(NonZero::new),
            ..
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Accelerators {
    pub assignable: u32,
    #[serde(flatten)]
    pub inventory: zirbana_docker::devices::Accelerators,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Docker {
    pub id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    #[schemars(with = "String")]
    pub architecture: Arch,
    pub cpus: Option<NonZero<u32>>,
    pub memory_bytes: Option<u64>,
    pub filesystem: Fact<Filesystem>,
    pub missing_registries: Fact<BTreeSet<String>>,
    #[serde_as(as = "Option<Outcome>")]
    #[schemars(with = "Option<zirbana_machine::facts::Reading<Accelerators>>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accelerators: Option<Result<Accelerators, DeviceError>>,
    #[serde_as(as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<BTreeMap<String, Container>>")]
    pub(crate) containers: Result<BTreeMap<String, Container>, DeploymentError>,
    #[serde_as(as = "Option<Outcome>")]
    #[schemars(with = "Option<zirbana_machine::facts::Reading<Usage>>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Result<Usage, DeploymentError>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub own_bytes: u64,
    pub promised_bytes: u64,
    #[serde(skip)]
    reserved_bytes: u64,
    #[serde(skip)]
    pub listeners: BTreeSet<SocketAddr>,
    #[serde(skip)]
    invocations: Vec<(Address, Compute)>,
}

impl Usage {
    async fn observe(
        (engine, host): (&zirbana_docker::Docker, &zirbana_machine::Machine),
        project: &Project,
        (observed, total): (&projects::Observation, Option<u64>),
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
        let measured = async {
            let running = engine.running_containers().await?;
            let gateway = crate::host::ownership::ingress_project(project);
            let shared = running.iter().filter(|held| gateway.owns(held.labels.as_ref()) && Component::read(held.labels.as_ref()) == Some(Component::Ingress));
            let sockets = shared.flat_map(|held| held.ports.iter().flatten()).filter_map(|port| Some(SocketAddr::new(port.ip.as_deref()?.parse().ok()?, port.public_port?))).collect::<BTreeSet<_>>();
            let measured = stream::iter(&running).map(async |held| {
                let id = held.id.as_deref().unwrap_or_default();
                let memory = engine.memory(id).await?;
                let limit = memory.and_then(|memory| memory.limit).filter(|&limit| total.is_some_and(|total| limit < total));
                let used = memory.and_then(|memory| memory.working_set).unwrap_or_default();
                let marks = held.labels.as_ref();
                let invocation = labelled(marks, Label::Invocation);
                let owner = invocation.filter(|name| project.owns_invocation(marks, name)).and_then(|_| match Component::read(marks)? {
                    Component::Process { process, .. } => Some(Address::from(&process)),
                    Component::Container(container) => Some(Address::from(&container)),
                    Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
                });
                let active = OptionFuture::from(owner.map(async |workload| {
                    let native = engine.container(id).await?;
                    Ok::<_, DockerError>(native.filter(zirbana_docker::containers::Container::is_running).map(|native| {
                        let limits = native.inspection.host_config.as_ref().map_or_default(Container::compute);
                        (workload, limits.reserve(Compute { memory: NonZero::new(used).map(Size), .. }))
                    }))
                }))
                .await
                .transpose()?
                .flatten();
                let (current, reserved) = if active.is_some() || invocation.is_none() && project.owns(marks) { (used, 0) } else { (0, limit.unwrap_or_default()) };
                Ok::<_, DeploymentError>((current, reserved, reserved.saturating_sub(used), active))
            });
            Ok::<_, DeploymentError>((measured.buffered(bound.get()).try_collect::<Vec<_>>().await?, sockets))
        };
        let (services, prefix) = (manager(host.clone(), &EngineHome::System.path(Location::Data)), service_prefix(project));
        let supervised = services.statuses(Scope::System, &prefix, None);
        let (supervised, listening, measured) = tokio::join!(supervised, tcp_listeners(host), measured);
        let supervised = supervised.inspect_err(|error| tracing::debug!(error = %Report::new(error), "the memory of this project's daemons is unknown")).ok().flatten();
        let supervised = supervised.iter().flat_map(BTreeMap::values).filter_map(|status| status.memory_bytes).sum::<u64>();
        let (usage, shared) = measured?;
        let published = observed.containers.iter().flat_map(zirbana_docker::containers::Container::served).filter_map(|port| port.socket()).collect::<BTreeSet<_>>();
        let listeners = listening?.into_iter().filter(|socket| !published.contains(socket) && !shared.contains(socket)).collect();
        let own_bytes = usage.iter().map(|(own, ..)| own).sum::<u64>() + supervised;
        let reserved_bytes = usage.iter().map(|(_, reserved, ..)| *reserved).fold(0, u64::saturating_add);
        let promised_bytes = usage.iter().map(|(_, _, promised, _)| *promised).fold(0, u64::saturating_add);
        let invocations = usage.into_iter().filter_map(|(.., active)| active).collect();
        Ok(Self { own_bytes, promised_bytes, reserved_bytes, listeners, invocations })
    }
}

// --- [ACCELERATORS]

#[derive(Debug)]
pub(crate) struct GpuWorkloads<'placement>(BTreeMap<String, GpuWorkload<'placement>>);

#[derive(Debug)]
struct GpuWorkload<'placement> {
    process: &'placement ProcessReference,
    replica: Option<NonZero<usize>>,
    count: NonZero<u16>,
}

impl<'placement> GpuWorkloads<'placement> {
    pub(crate) fn new<Assignment: 'placement>(
        runs: impl IntoIterator<Item = (&'placement Run<Assignment>, NonZero<usize>)>,
        container: impl Fn(&ProcessReference, Option<NonZero<usize>>) -> String,
    ) -> Self {
        let copies = runs.into_iter().filter_map(|(run, copies)| Some((run, copies, run.gpus?))).flat_map(|(run, copies, count)| {
            let numbers = (1..=copies.get()).filter_map(NonZero::new);
            numbers.map(move |number| GpuWorkload { process: &run.process, replica: (!run.trigger.is_task()).then_some(number), count })
        });
        Self(copies.map(|workload| (container(workload.process, workload.replica), workload)).collect())
    }

    pub(crate) const fn is_empty(&self) -> bool { self.0.is_empty() }

    fn requests(&self) -> BTreeMap<String, NonZero<u16>> { self.0.iter().map(|(name, workload)| (name.clone(), workload.count)).collect() }

    fn predecessor<'native>(&self, project: &Project, container: &'native zirbana_docker::containers::Container) -> Option<&'native str> {
        let name = unit(project, container)?;
        self.0.get(name)?.replica.map(|_| name)
    }

    pub(crate) fn claim(self, target: &Name, inventory: &zirbana_docker::devices::Accelerators) -> Result<BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>, DeploymentError> {
        let mut claimed = inventory.claim(&self.requests()).map_err(|error| DeploymentError::from(error).at(Segment::Machine(target.clone())))?;
        let assigned = self.0.into_iter().filter_map(|(name, GpuWorkload { process, replica, .. })| Some(((process.clone(), replica.unwrap_or(NonZero::<usize>::MIN)), claimed.remove(&name)?)));
        Ok(assigned.collect())
    }
}

impl Facts {
    pub(crate) fn booted(&self, observed: Timestamp) -> Option<Timestamp> {
        let uptime = SignedDuration::try_from_secs_f64(*self.machine.activity.uptime_seconds.0.as_ref().ok()?).ok()?;
        observed.checked_sub(uptime).ok()
    }

    pub(crate) fn limits(&self) -> Limits {
        let docker = self.docker.answering();
        let usage = docker.and_then(|docker| docker.usage.as_ref()?.as_ref().ok());
        let used = self.machine.memory.0.as_ref().ok().and_then(|memory| memory.total.get().checked_sub(memory.available?));
        let unreserved_bytes = usage.zip(used).map_or(0, |(usage, used)| {
            let covered = usage.reserved_bytes.saturating_sub(usage.promised_bytes);
            used.saturating_sub(usage.own_bytes).saturating_sub(covered)
        });
        let (cpus, memory) = (self.machine.cpus.0.as_ref().ok().map(|count| count.get()), self.machine.memory.0.as_ref().ok().map(|memory| memory.total.get()));
        Limits {
            availability: if self.docker.is_silent() { Availability::Unreachable } else { Availability::Active },
            cpus: docker.map_or(cpus, |docker| Some(docker.cpus?.get().min(cpus.unwrap_or(u32::MAX)))),
            memory_bytes: memory.into_iter().chain(docker.and_then(|docker| docker.memory_bytes)).min(),
            reserved_bytes: usage.map_or(0, |usage| usage.reserved_bytes),
            unreserved_bytes,
            gpus: self.accelerators().map(|accelerators| accelerators.assignable),
            disk_bytes: docker.and_then(|docker| Some(docker.filesystem.0.as_ref().ok()?.writable_bytes())),
            listeners: usage.map_or_default(|usage| usage.listeners.clone()),
            ..Limits::default()
        }
    }

    pub(crate) fn addresses(&self) -> Option<BTreeSet<IpAddr>> { self.connectivity.0.as_ref().ok().map(|interfaces| interfaces.iter().flat_map(Interface::routable_addresses).collect()) }

    pub(crate) fn containers(&self) -> Option<&BTreeMap<String, Container>> { self.docker.answering()?.containers.as_ref().ok() }

    pub(crate) fn invocations(&self) -> impl Iterator<Item = &(Address, Compute)> {
        self.docker.answering().and_then(|docker| docker.usage.as_ref()?.as_ref().ok()).into_iter().flat_map(|usage| &usage.invocations)
    }

    pub(crate) fn workloads(&self, project: &Project, refreshed: Option<&projects::Observation>) -> impl Iterator<Item = (Cow<'_, Address>, Compute)> {
        match refreshed {
            Some(held) => Either::Left(held.containers.iter().filter_map(move |native| {
                let (owner, compute) = Container::read(project, native)?.1.workload?;
                Some((Cow::Owned(owner), compute))
            })),
            None => Either::Right(self.containers().into_iter().flatten().filter_map(|(_, held)| {
                let (owner, compute) = held.workload.as_ref()?;
                Some((Cow::Borrowed(owner), *compute))
            })),
        }
    }

    pub(crate) fn lacks_registries(&self) -> bool { self.docker.answering().is_none_or(|docker| docker.missing_registries.0.as_ref().map_or(true, |missing| !missing.is_empty())) }

    pub(crate) fn engine(&self) -> Option<&str> { self.docker.answering()?.id.as_deref() }

    pub(crate) fn accelerators(&self) -> Option<&Accelerators> { self.docker.answering()?.accelerators.as_ref()?.as_ref().ok() }

    pub(crate) fn ssh_port(&self, dialed: NonZero<u16>) -> NonZero<u16> { self.login.and_then(|(_, address)| NonZero::new(address.port())).unwrap_or(dialed) }
}

impl fmt::Display for Facts {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine: Host { cpus, memory, operating_system, kernel, architecture, pressure, .. }, docker, .. } = self;
        write!(out, "{operating_system} {kernel} ({architecture})")?;
        let limits = self.limits();
        match (limits.cpus, &cpus.0) {
            (Some(count), _) => write!(out, ", {count} CPUs")?,
            (None, Err(error)) => write!(out, ", CPU count unknown ({})", Report::new(error))?,
            (None, Ok(count)) => write!(out, ", {count} CPUs that Docker cannot limit")?,
        }
        match (limits.memory_bytes, &memory.0) {
            (Some(bytes), _) => write!(out, ", {} memory", ByteSize(bytes))?,
            (None, reading) => known(out, "memory", reading, |_, _| Ok(()))?,
        }
        let occupied = limits.occupied_bytes();
        if occupied > 0 {
            write!(out, " with {} held by other projects and programs", ByteSize(occupied))?;
        }
        match docker {
            Runtime::Unused => Ok(()),
            Runtime::Answering(_) | Runtime::Absent { .. } | Runtime::Unread { .. } => write!(out, ", {docker}"),
        }?;
        pressure.iter().try_for_each(|(resource, measured)| {
            known(out, &format!("{resource} pressure"), &measured.0, |out, load| {
                write!(out, ", {resource} pressure {:.2}% over 10s", load.some.avg10)?;
                load.full.iter().try_for_each(|stall| write!(out, " ({:.2}% all non-idle tasks stalled)", stall.avg10))
            })
        })?;
        docker.answering().into_iter().flat_map(|docker| &docker.warnings).try_for_each(|warning| write!(out, "\n  {warning}"))
    }
}

impl fmt::Display for Runtime {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answering(docker) => {
                let Docker { name, version, filesystem, missing_registries, containers, usage, accelerators, .. } = &**docker;
                write!(out, "Docker {}", version.as_deref().unwrap_or("version unavailable"))?;
                name.iter().try_for_each(|name| write!(out, " on {name}"))?;
                known(out, "Docker storage", &filesystem.0, |out, filesystem| write!(out, ", {} available storage", ByteSize(filesystem.writable_bytes())))?;
                known(out, "Docker's registries", &missing_registries.0, |out, missing| {
                    missing.iter().try_for_each(|host| write!(out, ", `apply` lets its Docker reach {host} as `registries` states"))
                })?;
                known(out, "containers of this project", containers, |_, _| Ok(()))?;
                usage.iter().try_for_each(|usage| known(out, "memory and ports of other projects and programs", usage, |_, _| Ok(())))?;
                accelerators.iter().try_for_each(|observed| {
                    known(out, "GPU availability", observed, |out, Accelerators { assignable, inventory }| write!(out, ", {assignable} of {} GPUs allocatable", inventory.devices.len()))
                })
            }
            Self::Absent { reason } => write!(out, "Docker unknown ({}), `apply` prepares Docker and then reads its disk", Report::new(reason)),
            Self::Unread { reason } => write!(out, "Docker unknown ({})", Report::new(reason)),
            Self::Unused => out.write_str("no containers"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn tcp_listeners(host: &zirbana_machine::Machine) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    Ok(Socket::observe(host).await?.into_iter().filter(|socket| socket.peer.is_none()).map(|socket| socket.address).collect())
}

pub(crate) fn current<'inventory>(project: &'inventory Project, containers: &'inventory [ContainerSummary]) -> impl Iterator<Item = (&'inventory str, &'inventory ContainerSummary)> {
    let current = containers.iter().filter_map(move |native| Some((current_name(project, native.labels.as_ref(), names(native))?, native)));
    current.sorted_by_key(|(_, native)| native.state == Some(ContainerSummaryStateEnum::RUNNING))
}

pub(crate) fn unit<'held>(project: &Project, native: &'held zirbana_docker::containers::Container) -> Option<&'held str> {
    current_name(project, native.labels(), core::iter::once(native.name.as_str()))
}

fn current_name<'held>(project: &Project, labels: Option<&'held HashMap<String, String>>, mut names: impl Iterator<Item = &'held str>) -> Option<&'held str> {
    let labels = labels.filter(|&labels| project.owns(Some(labels)) && [Label::Session, Label::Invocation].into_iter().all(|label| labelled(Some(labels), label).is_none()));
    let unit = labelled(labels, Label::Name)?;
    let is_copy = Component::read(labels).is_some_and(|component| component.is_copy());
    (is_copy || names.any(|name| name == unit)).then_some(unit)
}

pub(crate) async fn observe(
    connection: &zirbana_ssh::Client,
    containers: Option<(&Project, &GpuWorkloads<'_>, &Registries)>,
    bound: NonZero<usize>,
) -> Result<(Facts, Option<Engine>), DeploymentError> {
    let host = zirbana_machine::Machine::from(connection.clone());
    let answered = async {
        let Some((project, workloads, registries)) = containers else { return Ok::<_, DockerError>((Runtime::Unused, None)) };
        let docker = zirbana_docker::Docker::connect(zirbana_docker::Host::from(connection))?;
        let (daemon, held) = tokio::join!(docker.daemon(), docker.observe_project(project, bound));
        match daemon {
            Ok(daemon) => {
                let info = &daemon.info;
                let memory_bytes = info.mem_total.and_then(|bytes| u64::try_from(bytes).ok()).filter(|&bytes| bytes > 0);
                let storage = async {
                    let folder = info.docker_root_dir.as_deref().filter(|folder| !folder.is_empty()).ok_or_else(|| host.malformed("Docker data folder", None))?;
                    Filesystem::observe(&host, Path::new(folder)).await
                };
                let accelerators = OptionFuture::from((!workloads.is_empty()).then(async || {
                    let discovered = info.discovered_devices.as_deref();
                    let inventory = zirbana_docker::devices::Accelerators::observe(&docker, &host, discovered, bound, |container| workloads.predecessor(project, container)).await?;
                    Ok(Accelerators { assignable: inventory.available(&workloads.requests()), inventory })
                }));
                let usage = OptionFuture::from(held.as_ref().ok().map(|held| Usage::observe((&docker, &host), project, (held, memory_bytes), bound)));
                let owner = host.root();
                let (filesystem, accelerators, missing, usage) = tokio::join!(storage, accelerators, registries.missing(&owner, &Configuration::System), usage);
                let (containers, held) = match held {
                    Ok(held) => {
                        let containers = held.containers.iter().filter_map(|native| Container::read(project, native)).map(|(name, held)| (name.to_owned(), held));
                        let containers = containers.sorted_by_key(|(_, held)| held.running).collect();
                        (Ok(containers), Some(held))
                    }
                    Err(failures) => (Err(failures.into()), None),
                };
                let facts = Docker {
                    id: Some(daemon.id.clone()),
                    name: info.name.clone(),
                    version: info.server_version.clone(),
                    architecture: daemon.platform.architecture().clone(),
                    cpus: info.ncpu.filter(|_| info.cpu_cfs_quota != Some(false)).and_then(|count| NonZero::new(u32::try_from(count).ok()?)),
                    memory_bytes,
                    filesystem: filesystem.into(),
                    missing_registries: missing.map(|missing| missing.hosts().cloned().collect()).into(),
                    accelerators,
                    containers,
                    usage,
                    warnings: info.warnings.clone().unwrap_or_default(),
                };
                Ok((Runtime::Answering(facts.into()), held.map(|observed| Engine { docker, daemon, observed })))
            }
            Err(error @ DockerError::ImageStore { .. }) => Ok((Runtime::Unread { reason: error.into() }, None)),
            Err(error) => {
                let runtime = match Installation::observe(&host, GROUP).await {
                    Ok(installation) if installation.changes(&RELEASE).is_empty() => Runtime::Unread { reason: error.into() },
                    Ok(_) => Runtime::Absent { reason: error.into() },
                    Err(unread) => Runtime::Unread { reason: DeploymentError::Failed(nev![error.into(), unread.into()]) },
                };
                Ok((runtime, None))
            }
        }
    };
    let dialed = lookup_host((connection.host(), connection.port().get()));
    let (machine, connectivity, login, dialed, answered) = tokio::join!(Host::observe(&host), Interface::observe(&host), host.ssh_connection(), dialed, Box::pin(answered));
    let login = login.inspect_err(|error| tracing::debug!(error = %Report::new(error), "the machine did not say from where this login comes"));
    let dialed = dialed.inspect_err(|error| tracing::debug!(error = %Report::new(error), "the host name of the machine leads to no address"));
    let dialed = dialed.into_iter().flatten().map(|address| address.ip()).collect();
    let (docker, engine) = answered?;
    Ok((Facts { machine: machine?, docker, connectivity: connectivity.into(), login: login.ok().flatten(), dialed }, engine))
}

fn known<T, E: Error>(out: &mut fmt::Formatter<'_>, subject: &str, reading: &Result<T, E>, show: impl FnOnce(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
    match reading {
        Ok(value) => show(out, value),
        Err(error) => write!(out, ", {subject} unknown ({})", Report::new(error)),
    }
}
