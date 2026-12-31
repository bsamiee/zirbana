use core::error::Error;
use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::ops::Add;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use bytesize::ByteSize;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{NEBTreeSet, nev};
use oci_spec::image::{Arch, Os};
use serde::{Serialize, Serializer};
use serde_with::{SerializeAs, serde_as};
use tokio::net::lookup_host;
use tokio::time::{Instant, timeout};
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_docker::containers::names;
use zirbana_docker::installation::{Installation, RELEASE, supports};
use zirbana_docker::registries::Configuration;
use zirbana_docker::{Daemon, DockerError, Label, Project, ProjectClient, projects};
use zirbana_machine::facts::network::{Interface, Socket};
use zirbana_machine::facts::storage::Filesystem;
use zirbana_machine::facts::{Fact, Host};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::inventory::{Availability, Compute, Limits};
use zirbana_placement::resources::Run;
use zirbana_provisioning::desired::ObservedState;
use zirbana_service_manager::supervision::Scope;

use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled, process_name, service_engine};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

pub(crate) struct Reached {
    pub connection: zirbana_ssh::Client,
    pub engine: Option<Engine>,
    pub at: Instant,
}

impl Reached {
    pub(crate) fn current(&self, within: Duration) -> Option<&Engine> { self.engine.as_ref().filter(|_| !self.connection.is_closed() && self.at.elapsed() < within) }
}

#[derive(Clone)]
pub(crate) struct Engine {
    pub docker: ProjectClient,
    pub daemon: Daemon,
    pub observed: Arc<projects::Observation>,
}

#[derive(Default, derive_more::Deref)]
pub(crate) struct Connections(pub BTreeMap<Name, Reached>);

impl Connections {
    pub(crate) fn engine(&self, machine: &Name) -> Option<&Engine> { self.get(machine)?.engine.as_ref() }

    pub(crate) fn engines(&self) -> BTreeMap<&Name, &Engine> { self.iter().filter_map(|(name, reached)| Some((name, reached.engine.as_ref()?))).collect() }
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
    pub const fn is_reconnecting(self) -> bool {
        match self {
            Self::Allocate | Self::Initialize | Self::Resize | Self::Start => true,
            Self::Adopt => false,
        }
    }

    pub(crate) fn state(provision: Option<Self>) -> ObservedState {
        let field = match provision {
            None | Some(Self::Initialize) => return ObservedState::Current,
            Some(Self::Allocate | Self::Adopt) => "object",
            Some(Self::Resize) => "capacity",
            Some(Self::Start) => "running",
        };
        ObservedState::Differs(NEBTreeSet::new(field.to_owned()))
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
    pub(crate) home: PathBuf,
    #[serde(skip)]
    pub(crate) hostname: Arc<str>,
    #[serde(skip)]
    pub(crate) dialed: Vec<IpAddr>,
    #[serde(skip)]
    pub(crate) login: Option<(SocketAddr, SocketAddr)>,
    #[serde(skip)]
    pub(crate) ssh_port: NonZero<u16>,
    #[serde(skip)]
    pub(crate) host_key: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase")]
#[schemars(rename = "HostRuntime")]
pub enum Runtime {
    Answering(Box<Docker>),
    Absent {
        reason: DeploymentError,
        #[serde(skip)]
        is_installed: bool,
    },
    Unread {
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
struct Container {
    id: String,
    process: Option<ProcessReference>,
    running: bool,
    release: Option<uuid::Uuid>,
}

impl From<&zirbana_docker::containers::Container> for Container {
    fn from(native: &zirbana_docker::containers::Container) -> Self {
        let labels = native.labels();
        let process = if let Some(Component::Process { process, .. }) = Component::read(labels) { Some(process) } else { None };
        Self { id: native.id.clone(), process, running: native.is_running(), release: labelled(labels, WorkloadLabel::Release).and_then(|release| release.parse().ok()) }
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
    pub accelerators: Option<Result<Accelerators, DockerError>>,
    #[serde(serialize_with = "current_containers")]
    #[schemars(with = "zirbana_machine::facts::Reading<BTreeMap<String, Container>>")]
    containers: Result<Arc<projects::Observation>, DeploymentError>,
    #[serde_as(as = "Option<Outcome>")]
    #[schemars(with = "Option<zirbana_machine::facts::Reading<Usage>>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Result<Usage, DeploymentError>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Usage {
    #[serde(flatten)]
    pub memory: Memory,
    #[serde(skip)]
    pub listeners: BTreeSet<SocketAddr>,
    #[serde(skip)]
    invocations: Vec<(Address, Compute)>,
}

#[expect(clippy::struct_field_names, reason = "Programs read these numbers from JSON, where only the name can hold the unit")]
#[derive(Debug, Default, Serialize, derive_more::Add, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub own_bytes: u64,
    pub promised_bytes: u64,
    #[serde(skip)]
    reserved_bytes: u64,
}

impl Memory {
    async fn of(engine: &ProjectClient, container: &ContainerSummary, total: Option<u64>) -> Result<(Self, Option<(Address, Compute)>), DockerError> {
        let (id, marks) = (container.id.as_deref().unwrap_or_default(), container.labels.as_ref());
        let memory = engine.memory(id).await?;
        let used = memory.and_then(|memory| memory.working_set_bytes).unwrap_or_default();
        let invocation = labelled(marks, Label::Invocation);
        let program = invocation.filter(|name| engine.project.owns_invocation(marks, name)).and_then(|_| Component::read(marks)?.program());
        let native = OptionFuture::from(program.as_ref().map(|_| engine.container(id))).await.transpose()?.flatten();
        let active = program.zip(native.filter(zirbana_docker::containers::Container::is_running));
        let active = active.map(|(program, native)| (program, requested(&native).reserve(Compute { memory: NonZero::new(used).map(Size), .. })));
        if active.is_some() || invocation.is_none() && engine.project.owns(marks) {
            return Ok((Self { own_bytes: used, ..Self::default() }, active));
        }
        let reserved_bytes = memory.and_then(|memory| memory.limit_bytes).filter(|&limit| total.is_some_and(|total| limit < total)).unwrap_or_default();
        Ok((Self { promised_bytes: reserved_bytes.saturating_sub(used), reserved_bytes, ..Self::default() }, None))
    }
}

impl Usage {
    async fn observe(engine: &ProjectClient, entrance: &Project, host: &zirbana_machine::Machine, observed: &projects::Observation, total: Option<u64>) -> Result<Self, DeploymentError> {
        let measured = async {
            let running = engine.running_containers().await?;
            let measuring = stream::iter(&running).map(|container| Memory::of(engine, container, total)).buffered(engine.concurrency.get());
            let measured = measuring.try_collect::<Vec<_>>().await?;
            let shared = running.iter().filter(|held| entrance.owns(held.labels.as_ref()) && Component::read(held.labels.as_ref()) == Some(Component::Ingress));
            let sockets = shared.flat_map(|held| held.ports.iter().flatten()).filter_map(|port| Some(SocketAddr::new(port.ip.as_deref()?.parse().ok()?, port.public_port?)));
            Ok::<_, DockerError>((measured, sockets.collect::<BTreeSet<_>>()))
        };
        let (services, prefix) = (manager(host.clone(), &EngineHome::System.path(Location::Data)), service_prefix(&engine.project));
        let (supervised, sockets, measured) = tokio::join!(services.statuses(Scope::System, &prefix, None), Socket::observe(host), measured);
        let supervised = supervised.inspect_err(|error| tracing::debug!(error = %Report::new(error), "the memory of this project's daemons is unknown")).ok().flatten();
        let own_bytes = supervised.iter().flat_map(BTreeMap::values).filter_map(|status| status.memory_bytes).sum();
        let (measured, shared) = measured?;
        let (containers, invocations): (Vec<_>, Vec<_>) = measured.into_iter().unzip();
        let published = observed.containers.iter().flat_map(zirbana_docker::containers::Container::served).filter_map(|port| port.socket()).chain(shared).collect::<BTreeSet<_>>();
        let memory = containers.into_iter().fold(Memory { own_bytes, ..Memory::default() }, Memory::add);
        let listening = sockets?.into_iter().filter(|socket| socket.peer.is_none()).map(|socket| socket.address);
        Ok(Self { memory, listeners: listening.filter(|address| !published.contains(address)).collect(), invocations: invocations.into_iter().flatten().collect() })
    }
}

impl Facts {
    pub(crate) fn host(machine: &Machine, reached: Option<&Self>) -> Option<String> {
        reached.map(|facts| facts.hostname.to_string()).or_else(|| if let Capacity::Ssh(ssh) = &machine.capacity { Some(ssh.host.to_string()) } else { None })
    }

    pub(crate) fn booted(&self, observed: Timestamp) -> Option<Timestamp> {
        let uptime = SignedDuration::try_from_secs_f64(*self.machine.uptime_seconds.0.as_ref().ok()?).ok()?;
        observed.checked_sub(uptime).ok()
    }

    pub(crate) fn engine_refusal(&self) -> Option<String> {
        let distribution = self.machine.distribution.0.as_ref().ok()?;
        let is_missing = matches!(self.docker, Runtime::Absent { is_installed: false, .. });
        (is_missing && !supports(distribution)).then(|| format!("Docker is not installed and publishes no packages for {distribution}"))
    }

    pub(crate) fn limits(&self) -> Limits {
        let docker = self.docker.answering();
        let usage = self.usage();
        let used = self.machine.memory.0.as_ref().ok().and_then(|memory| memory.total.get().checked_sub(memory.available?));
        let unreserved_bytes = usage.zip(used).map_or(0, |(Usage { memory: Memory { own_bytes, promised_bytes, reserved_bytes }, .. }, used)| {
            let covered = reserved_bytes.saturating_sub(*promised_bytes);
            used.saturating_sub(*own_bytes).saturating_sub(covered)
        });
        let (cpus, memory) = (self.machine.cpus.0.as_ref().ok().map(|count| count.get()), self.machine.memory.0.as_ref().ok().map(|memory| memory.total.get()));
        Limits {
            availability: if self.docker.is_silent() { Availability::Unreachable } else { Availability::Active },
            cpus: docker.map_or(cpus, |docker| Some(docker.cpus?.get().min(cpus.unwrap_or(u32::MAX)))),
            memory_bytes: memory.into_iter().chain(docker.and_then(|docker| docker.memory_bytes)).min(),
            reserved_bytes: usage.map_or(0, |usage| usage.memory.reserved_bytes),
            unreserved_bytes,
            gpus: self.accelerators().map(|accelerators| accelerators.assignable),
            disk_bytes: docker.and_then(|docker| Some(docker.filesystem.0.as_ref().ok()?.writable_bytes())),
            listeners: usage.map_or_default(|usage| usage.listeners.clone()),
            ..Limits::default()
        }
    }

    pub(crate) fn addresses(&self) -> Option<BTreeSet<IpAddr>> { self.connectivity.0.as_ref().ok().map(|interfaces| interfaces.iter().flat_map(Interface::routable_addresses).collect()) }

    fn usage(&self) -> Option<&Usage> { self.docker.answering()?.usage.as_ref()?.as_ref().ok() }

    pub(crate) fn lists_containers(&self) -> bool { self.docker.answering().is_some_and(|docker| docker.containers.is_ok()) }

    pub(crate) fn workloads<'held>(&'held self, refreshed: Option<&'held projects::Observation>) -> impl Iterator<Item = (Address, Compute)> {
        let observed = refreshed.or_else(|| self.docker.answering()?.containers.as_deref().ok());
        observed.into_iter().flat_map(running_workloads).chain(self.usage().into_iter().flat_map(|usage| usage.invocations.iter().cloned()))
    }

    pub(crate) fn lacks_registries(&self) -> bool { self.docker.answering().is_none_or(|docker| docker.missing_registries.0.as_ref().map_or(true, |missing| !missing.is_empty())) }

    pub(crate) fn engine(&self) -> Option<&str> { self.docker.answering()?.id.as_deref() }

    pub(crate) fn accelerators(&self) -> Option<&Accelerators> { self.docker.answering()?.accelerators.as_ref()?.as_ref().ok() }
}

impl fmt::Display for Facts {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine: Host { platform, cpus, memory, pressure, .. }, docker, .. } = self;
        write!(out, "{} {} ({})", platform.operating_system, platform.kernel, platform.architecture)?;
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
            Self::Absent { reason, .. } => write!(out, "Docker unknown ({}), `apply` prepares Docker and then reads its disk", Report::new(reason)),
            Self::Unread { reason } => write!(out, "Docker unknown ({})", Report::new(reason)),
            Self::Unused => out.write_str("no containers"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

struct Outcome;

impl<T: Serialize, E: Error> SerializeAs<Result<T, E>> for Outcome {
    fn serialize_as<S: Serializer>(outcome: &Result<T, E>, serializer: S) -> Result<S::Ok, S::Error> { zirbana_machine::facts::outcome(outcome, serializer) }
}

fn current_containers<S: Serializer>(containers: &Result<Arc<projects::Observation>, DeploymentError>, serializer: S) -> Result<S::Ok, S::Error> {
    let current = containers.as_ref().map(|observed| {
        let named = observed.containers.iter().filter_map(|native| Some((unit(&observed.project, native)?, Container::from(native))));
        named.sorted_by_key(|(_, container)| container.running).collect::<BTreeMap<_, _>>()
    });
    Outcome::serialize_as(&current, serializer)
}

fn running_workloads(observed: &projects::Observation) -> impl Iterator<Item = (Address, Compute)> {
    observed.containers.iter().filter(move |native| native.is_running() && unit(&observed.project, native).is_some()).filter_map(|native| {
        let labels = native.labels();
        let owner = match Component::read(labels)? {
            Component::Process { process, replica: Some(_) } => Address::from(&process),
            Component::Container(container) => Address::from(&container),
            Component::Service { instance, role: ServiceRole::Server } if service_engine(labels) != Some(ServiceEngine::Traefik) => Segment::Instance(instance).into(),
            Component::Process { replica: None, .. } | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => return None,
        };
        Some((owner, requested(native)))
    })
}

fn requested(container: &zirbana_docker::containers::Container) -> Compute {
    let Some(limits) = &container.inspection.host_config else { return Compute { .. } };
    let devices = limits.device_requests.iter().flatten().flat_map(|request| request.device_ids.iter().flatten()).count();
    let positive = |value: Option<i64>| NonZero::new(u64::try_from(value?).ok()?);
    Compute {
        cpus: positive(limits.nano_cpus).and_then(|nanos| Cpus::from_thousandths(u32::try_from(nanos.get().div_ceil(1_000_000)).ok()?)),
        memory: positive(limits.memory).map(Size),
        gpus: u16::try_from(devices).ok().and_then(NonZero::new),
        ..
    }
}

impl Operator<'_> {
    pub(crate) async fn observe_host(&self, connection: zirbana_ssh::Client, requests: Option<&BTreeMap<String, NonZero<u16>>>) -> Result<(Facts, Reached), DeploymentError> {
        let (host, at) = (zirbana_machine::Machine::from(connection.clone()), Instant::now());
        let answering = OptionFuture::from(requests.map(|requests| Box::pin(self.observe_engine(&connection, &host, requests))));
        let dialed = lookup_host((&*connection.config().host, connection.config().port.get()));
        let (machine, home, connectivity, login, dialed, answered) = tokio::join!(Host::observe(&host), host.home(), Interface::observe(&host), host.ssh_connection(), dialed, answering);
        let machine = machine?;
        let system = &machine.platform.operating_system;
        (*system == Os::Linux).ok_or_else(|| DeploymentError::refused(&connection.config().host, format!("needs Linux, got {system}")))?;
        let login = login.inspect_err(|error| tracing::debug!(error = %Report::new(error), "the machine did not say from where this login comes"));
        let dialed = dialed.inspect_err(|error| tracing::debug!(error = %Report::new(error), "the host name of the machine leads to no address"));
        let dialed = dialed.into_iter().flatten().map(|address| address.ip()).collect();
        let (docker, engine) = answered.transpose()?.unwrap_or((Runtime::Unused, None));
        let (login, config) = (login.ok().flatten(), connection.config());
        let facts = Facts {
            machine,
            docker,
            connectivity: connectivity.into(),
            home: home?,
            hostname: config.host.clone(),
            dialed,
            login,
            ssh_port: login.and_then(|(_, address)| NonZero::new(address.port())).unwrap_or(config.port),
            host_key: connection.host_key().to_openssh().ok(),
        };
        Ok((facts, Reached { connection, engine, at }))
    }

    async fn observe_engine(&self, connection: &zirbana_ssh::Client, host: &zirbana_machine::Machine, requests: &BTreeMap<String, NonZero<u16>>) -> Result<(Runtime, Option<Engine>), DeploymentError> {
        const ANSWER_TIME: Duration = Duration::from_secs(30);
        let docker = self.engine(connection)?;
        let Ok((daemon, observed)) = timeout(ANSWER_TIME, join(docker.daemon(), docker.observe())).await else {
            let reason = DeploymentError::reported(FailureClass::Unavailable, format!("its Docker engine did not answer within {}s", ANSWER_TIME.as_secs()));
            return Ok((Runtime::Unread { reason }, None));
        };
        let daemon = match daemon {
            Ok(daemon) => daemon,
            Err(error @ DockerError::ImageStore { .. }) => return Ok((Runtime::Unread { reason: error.into() }, None)),
            Err(error) => {
                let runtime = match Installation::observe(host).await {
                    Ok(installation) if installation.changes(&RELEASE).is_empty() => Runtime::Unread { reason: error.into() },
                    Ok(installation) => Runtime::Absent { reason: error.into(), is_installed: installation.release.is_some() },
                    Err(unread) => Runtime::Unread { reason: DeploymentError::from(nev![DeploymentError::from(error), unread.into()]) },
                };
                return Ok((runtime, None));
            }
        };
        let info = &daemon.info;
        let memory_bytes = info.mem_total.and_then(|bytes| u64::try_from(bytes).ok()).filter(|&bytes| bytes > 0);
        let storage = async {
            let folder = info.docker_root_dir.as_deref().filter(|folder| !folder.is_empty()).ok_or_else(|| host.malformed("Docker data folder", None))?;
            Filesystem::observe(host, Path::new(folder)).await
        };
        let accelerators = OptionFuture::from((!requests.is_empty()).then(async || {
            let discovered = info.discovered_devices.as_deref();
            let observing = zirbana_docker::devices::Accelerators::observe(&docker, host, discovered, docker.concurrency, |container| {
                let is_copy = Component::read(container.labels()).is_some_and(|component| component.is_copy());
                unit(&docker.project, container).filter(|name| is_copy && requests.contains_key(*name))
            });
            let inventory = observing.await?;
            Ok(Accelerators { assignable: inventory.available(requests), inventory })
        }));
        let entrance = self.entrance();
        let usage = OptionFuture::from(observed.as_ref().ok().map(|observed| Usage::observe(&docker, &entrance, host, observed, memory_bytes)));
        let (owner, registry) = (host.root(), self.registry()?);
        let (filesystem, accelerators, missing, usage) = tokio::join!(storage, accelerators, Configuration::System.missing(&owner, &registry.connections), usage);
        let containers = observed.map(Arc::new).map_err(DeploymentError::from);
        let observed = containers.as_ref().ok().cloned();
        let facts = Docker {
            id: Some(daemon.id.clone()),
            name: info.name.clone(),
            version: info.server_version.clone(),
            architecture: daemon.platform.architecture().clone(),
            cpus: info.ncpu.filter(|_| info.cpu_cfs_quota != Some(false)).and_then(|count| NonZero::new(u32::try_from(count).ok()?)),
            memory_bytes,
            filesystem: filesystem.into(),
            missing_registries: missing.into(),
            accelerators,
            containers,
            usage,
            warnings: info.warnings.clone().unwrap_or_default(),
        };
        Ok((Runtime::Answering(facts.into()), observed.map(|observed| Engine { docker, daemon, observed })))
    }
}

pub(crate) fn gpu_requests<'placement, Assignment: 'placement>(project: &Project, runs: impl IntoIterator<Item = (&'placement Run<Assignment>, NonZero<usize>)>) -> BTreeMap<String, NonZero<u16>> {
    let requesting = runs.into_iter().filter_map(|(run, copies)| Some((run, copies, run.gpus?)));
    let requests = requesting.flat_map(|(run, copies, count)| {
        let numbers = (1..=copies.get()).filter_map(NonZero::new);
        numbers.map(move |number| (process_name(project, &run.process, (!run.trigger.is_task()).then_some(number)), count))
    });
    requests.collect()
}

fn known<T, E: Error>(out: &mut fmt::Formatter<'_>, subject: &str, reading: &Result<T, E>, show: impl FnOnce(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
    match reading {
        Ok(value) => show(out, value),
        Err(error) => write!(out, ", {subject} unknown ({})", Report::new(error)),
    }
}
