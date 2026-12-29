use core::error::Error;
use core::fmt;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::Path;

use bollard::models::{ContainerInspectResponse, ContainerSummary, DeviceRequest, HostConfig};
use bollard::query_parameters::{ListContainersOptions, StatsOptions};
use bytesize::ByteSize;
use futures::TryStreamExt;
use futures::future::OptionFuture;
use itertools::Either;
use nonempty_collections::nev;
use oci_spec::image::Arch;
use serde::Serialize;
use serde_with::{serde_as, skip_serializing_none};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::ports::served;
use zirbana_docker::containers::{is_running, labels, name_of, names};
use zirbana_docker::devices::DeviceError;
use zirbana_docker::statistics::Measurements;
use zirbana_docker::{Daemon, DockerError, Label, Project};
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{GROUP, Installation, RELEASE, Registries};
use zirbana_machine::facts::network::Interface;
use zirbana_machine::facts::storage::Filesystem;
use zirbana_machine::facts::{Fact, Host};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::Run;
use zirbana_placement::scheduling::{Compute, Limits};

use super::each;
use crate::DeploymentError;
use crate::application::container::process_name;
use crate::machines::daemons::service_prefix;
use crate::ownership::{WorkloadLabel, labelled};
use crate::report::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[skip_serializing_none]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Observation {
    #[serde(flatten)]
    pub machine: Host,
    #[serde_as(as = "Outcome")]
    #[schemars(with = "zirbana_machine::facts::Reading<Docker>")]
    pub docker: Result<Docker, DeploymentError>,
    pub connectivity: Fact<Vec<Interface>>,
    #[serde(skip)]
    pub(crate) login: Option<(SocketAddr, SocketAddr)>,
    #[serde_as(as = "Option<Outcome>")]
    #[schemars(with = "Option<zirbana_machine::facts::Reading<Accelerators>>")]
    pub accelerators: Option<Result<Accelerators, DeviceError>>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub bootstrap: bool,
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
    fn read<'held>(project: &Project, native: &'held ContainerInspectResponse) -> Option<(Cow<'held, str>, Self)> {
        let labels = labels(native);
        let (name, unit) = current_name(project, labels).filter(|(name, _)| name_of(native) == Some(name.as_ref()))?;
        let id = native.id.clone()?;
        let process = labelled(labels, WorkloadLabel::Application).and_then(|host| ProcessReference::from_hostname(host).ok());
        let release = labelled(labels, WorkloadLabel::Release).and_then(|release| release.parse().ok());
        let running = is_running(native);
        let owner = || match (&process, unit) {
            (Some(process), _) => {
                let replica = name.rsplit_once('.')?.1.parse().ok()?;
                (name == process_name(project, process.app.name(), &process.process, Some(replica))).then(|| Address::from(process))
            }
            (None, Some(unit)) if let Some(engine) = labelled(labels, WorkloadLabel::ServiceEngine) => (engine != <&str>::from(ServiceEngine::Traefik)).then(|| Segment::Instance(unit.into()).into()),
            (None, unit) => unit.as_ref().map(Address::from),
        };
        let workload = running.then(owner).flatten().map(|address| (address, native.host_config.as_ref().map_or_default(Self::compute)));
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
        (observed, total): (&zirbana_docker::projects::Observation, Option<u64>),
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
        let units = format!("{}*", service_prefix(project));
        let measured = async {
            let running = engine.api().list_containers(None::<ListContainersOptions>).await?;
            let gateway = crate::ownership::ingress_project(project);
            let shared = running.iter().filter(|held| gateway.owns(held.labels.as_ref()) && labelled(held.labels.as_ref(), WorkloadLabel::Ingress).is_some());
            let sockets = shared.flat_map(|held| held.ports.iter().flatten()).filter_map(|port| Some(SocketAddr::new(port.ip.as_deref()?.parse().ok()?, port.public_port?))).collect::<BTreeSet<_>>();
            let measured = each(&running, bound, async |held| {
                let id = held.id.as_deref().unwrap_or_default();
                let frame = match engine.api().stats(id, Some(StatsOptions { stream: false, one_shot: true })).try_next().await {
                    Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => None,
                    answer => answer?,
                };
                let limit = frame.as_ref().and_then(|frame| frame.memory_stats.as_ref()?.limit).filter(|&limit| total.is_some_and(|total| limit < total));
                let sample = frame.map(|frame| Measurements::new(frame, None, None)).transpose()?.flatten();
                let used = sample.and_then(|sample| sample.working_set_bytes).unwrap_or_default();
                let marks = held.labels.as_ref();
                let invocation = labelled(marks, Label::Invocation);
                let owner = invocation.filter(|name| project.owns_invocation(marks, name)).and_then(|_| labelled(marks, WorkloadLabel::Workload)?.parse::<Address>().ok());
                let owner = owner.filter(|owner| matches!(owner.segments(), [Segment::Container(_)] | [Segment::App(_), Segment::Process(_)]));
                let active = OptionFuture::from(owner.map(async |workload| {
                    let native = engine.container(id).await?;
                    Ok::<_, DockerError>(native.filter(is_running).map(|native| {
                        let limits = native.host_config.as_ref().map_or_default(Container::compute);
                        (workload, limits.reserve(Compute { memory: NonZero::new(used).map(Size), .. }))
                    }))
                }))
                .await
                .transpose()?
                .flatten();
                let (current, reserved) = if active.is_some() || invocation.is_none() && project.owns(marks) { (used, 0) } else { (0, limit.unwrap_or_default()) };
                Ok::<_, DeploymentError>((current, reserved, reserved.saturating_sub(used), active))
            });
            measured.await.into_iter().collect::<Result<Vec<_>, DeploymentError>>().map(|usage| (usage, sockets))
        };
        let supervised = host.exec(["systemctl", "show", "--property=MemoryCurrent", "--value", &units], &[], Privilege::User);
        let (supervised, listening, measured) = tokio::join!(supervised, tcp_listeners(host), measured);
        let supervised = supervised.inspect_err(|error| tracing::debug!(error = %Report::new(error), "no systemd states the memory of this project's units")).unwrap_or_default();
        let supervised = String::from_utf8_lossy(&supervised).lines().filter_map(|bytes| bytes.parse::<u64>().ok()).filter(|&bytes| bytes < u64::MAX).sum::<u64>();
        let (usage, shared) = measured?;
        let published = observed.containers.iter().flat_map(served).filter_map(|port| port.socket()).collect::<BTreeSet<_>>();
        let listeners = listening?.into_iter().filter(|socket| !published.contains(socket) && !shared.contains(socket)).collect();
        let own_bytes = usage.iter().map(|(own, ..)| own).sum::<u64>() + supervised;
        let reserved_bytes = usage.iter().map(|(_, reserved, ..)| *reserved).fold(0, u64::saturating_add);
        let promised_bytes = usage.iter().map(|(_, _, promised, _)| *promised).fold(0, u64::saturating_add);
        let invocations = usage.into_iter().filter_map(|(.., active)| active).collect();
        Ok(Self { own_bytes, promised_bytes, reserved_bytes, listeners, invocations })
    }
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
        let (name, labels) = (name_of(container)?, labels(container));
        let is_replica = self.0.get(name)?.replica.is_some();
        (is_replica && project.owns(labels) && labelled(labels, Label::Session).is_none() && labelled(labels, Label::Name) == Some(name)).then_some(name)
    }

    pub(crate) fn claim(self, target: &Name, inventory: &zirbana_docker::devices::Accelerators) -> Result<BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>, DeploymentError> {
        let mut claimed = inventory.claim(&self.requests()).map_err(|error| DeploymentError::from(error).at(Segment::Machine(target.clone())))?;
        let assigned = self.0.into_iter().filter_map(|(name, GpuWorkload { process, replica, .. })| Some(((process.clone(), replica.unwrap_or(NonZero::<usize>::MIN)), claimed.remove(&name)?)));
        Ok(assigned.collect())
    }
}

impl Observation {
    pub(crate) fn limits(&self) -> Limits {
        let docker = self.docker.as_ref().ok();
        let usage = docker.and_then(|docker| docker.usage.as_ref()?.as_ref().ok());
        let used = self.machine.memory.0.as_ref().ok().and_then(|memory| memory.total.get().checked_sub(memory.available?));
        let unreserved_bytes = usage.zip(used).map_or(0, |(usage, used)| {
            let covered = usage.reserved_bytes.saturating_sub(usage.promised_bytes);
            used.saturating_sub(usage.own_bytes).saturating_sub(covered)
        });
        let (cpus, memory) = (self.machine.cpus.0.as_ref().ok().map(|count| count.get()), self.machine.memory.0.as_ref().ok().map(|memory| memory.total.get()));
        Limits {
            available: self.containers().is_some() || self.bootstrap,
            cpus: docker.map_or(cpus, |docker| Some(docker.cpus?.get().min(cpus.unwrap_or(u32::MAX)))),
            memory_bytes: memory.into_iter().chain(docker.and_then(|docker| docker.memory_bytes)).min(),
            reserved_bytes: usage.map_or(0, |usage| usage.reserved_bytes),
            unreserved_bytes,
            gpus: self.accelerators.as_ref().and_then(|observed| Some(observed.as_ref().ok()?.assignable)),
            disk_bytes: docker.and_then(|docker| Some(docker.filesystem.0.as_ref().ok()?.writable_bytes())),
            listeners: usage.map_or_default(|usage| usage.listeners.clone()),
            ..Limits::default()
        }
    }

    pub(crate) fn addresses(&self) -> Option<BTreeSet<IpAddr>> { self.connectivity.0.as_ref().ok().map(|interfaces| interfaces.iter().flat_map(Interface::routable_addresses).collect()) }

    pub(crate) fn containers(&self) -> Option<&BTreeMap<String, Container>> { self.docker.as_ref().ok()?.containers.as_ref().ok() }

    pub(super) fn invocations(&self) -> impl Iterator<Item = &(Address, Compute)> { self.docker.iter().filter_map(|docker| docker.usage.as_ref()?.as_ref().ok()).flat_map(|usage| &usage.invocations) }

    pub(super) fn workloads(&self, project: &Project, refreshed: Option<&zirbana_docker::projects::Observation>) -> impl Iterator<Item = (Cow<'_, Address>, Compute)> {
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

    pub(crate) fn engine(&self) -> Option<&str> { self.docker.as_ref().ok()?.id.as_deref() }
}

impl fmt::Display for Observation {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine: Host { cpus, memory, operating_system, kernel, architecture, pressure, .. }, docker, accelerators, bootstrap, .. } = self;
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
        known(out, "Docker", docker, |out, Docker { name, version, filesystem, missing_registries, containers, usage, .. }| {
            write!(out, ", Docker {}", version.as_deref().unwrap_or("version unavailable"))?;
            name.iter().try_for_each(|name| write!(out, " on {name}"))?;
            known(out, "Docker storage", &filesystem.0, |out, filesystem| write!(out, ", {} available storage", ByteSize(filesystem.writable_bytes())))?;
            known(out, "Docker's registries", &missing_registries.0, |out, missing| missing.iter().try_for_each(|host| write!(out, ", `apply` lets its Docker reach {host} as `registries` states")))?;
            known(out, "containers of this project", containers, |_, _| Ok(()))?;
            usage.iter().try_for_each(|usage| known(out, "memory and ports of other projects and programs", usage, |_, _| Ok(())))
        })?;
        if *bootstrap {
            out.write_str(", `apply` prepares Docker and then reads its disk")?;
        }
        accelerators.iter().try_for_each(|observed| {
            known(out, "GPU availability", observed, |out, Accelerators { assignable, inventory }| write!(out, ", {assignable} of {} GPUs allocatable", inventory.devices.len()))
        })?;
        pressure.iter().try_for_each(|(resource, measured)| {
            known(out, &format!("{resource} pressure"), &measured.0, |out, load| {
                write!(out, ", {resource} pressure {:.2}% over 10s", load.some.avg10)?;
                load.full.iter().try_for_each(|stall| write!(out, " ({:.2}% all non-idle tasks stalled)", stall.avg10))
            })
        })?;
        docker.iter().flat_map(|docker| &docker.warnings).try_for_each(|warning| write!(out, "\n  {warning}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn tcp_listeners(host: &zirbana_machine::Machine) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let printed = host.exec(["ss", "-Hltn"], &[], Privilege::User).await?;
    Ok(listeners(&String::from_utf8_lossy(&printed)).collect())
}

fn listeners(printed: &str) -> impl Iterator<Item = SocketAddr> {
    printed.lines().filter_map(|line| {
        let (address, port) = line.split_whitespace().nth(3)?.rsplit_once(':')?;
        let address = match address.split('%').next()?.trim_matches(['[', ']']) {
            "*" => Ipv4Addr::UNSPECIFIED.into(),
            address => address.parse::<IpAddr>().ok()?.to_canonical(),
        };
        Some(SocketAddr::new(address, port.parse().ok()?))
    })
}

pub(crate) fn current<'inventory>(project: &'inventory Project, containers: &'inventory [ContainerSummary]) -> impl Iterator<Item = (Cow<'inventory, str>, &'inventory ContainerSummary)> {
    containers.iter().filter_map(move |native| {
        let (name, _) = current_name(project, native.labels.as_ref())?;
        names(native).any(|actual| actual == name.as_ref()).then_some((name, native))
    })
}

fn current_name<'held>(project: &Project, labels: Option<&'held HashMap<String, String>>) -> Option<(Cow<'held, str>, Option<Id<{ Kind::Container }>>)> {
    let labels = labels.filter(|&labels| project.owns(Some(labels)) && [Label::Session, Label::Invocation].into_iter().all(|label| labelled(Some(labels), label).is_none()));
    let stated = labelled(labels, Label::Name)?;
    let unit = stated.parse::<Id<{ Kind::Container }>>().ok();
    let name = unit.as_ref().map_or(Cow::Borrowed(stated), |container| Cow::Owned(project.container_name(container.name())));
    Some((name, unit))
}

pub(crate) type Engine = (zirbana_docker::Docker, Daemon, zirbana_docker::projects::Observation);

pub(crate) async fn observe(
    connection: &zirbana_ssh::Client,
    project: &Project,
    workloads: &GpuWorkloads<'_>,
    registries: &Registries,
    bound: NonZero<usize>,
) -> Result<(Observation, Option<Engine>), DeploymentError> {
    let host = zirbana_machine::Machine::from(connection.clone());
    let engine = zirbana_docker::Docker::connect(zirbana_docker::Host::from(connection))?;
    let answered = async {
        let (daemon, held) = tokio::join!(engine.daemon(), engine.observe_project(project, bound));
        match daemon {
            Ok(daemon) => {
                let info = &daemon.info;
                let memory_bytes = info.mem_total.and_then(|bytes| u64::try_from(bytes).ok()).filter(|&bytes| bytes > 0);
                let storage = async {
                    let folder = info.docker_root_dir.as_deref().filter(|folder| !folder.is_empty()).ok_or_else(|| host.malformed("Docker data folder", None))?;
                    Filesystem::observe(&host, Path::new(folder)).await
                };
                let accelerators = OptionFuture::from((!workloads.0.is_empty()).then(async || {
                    let discovered = info.discovered_devices.as_deref();
                    let inventory = zirbana_docker::devices::Accelerators::observe(&engine, &host, discovered, bound, |container| workloads.predecessor(project, container)).await?;
                    Ok(Accelerators { assignable: inventory.available(&workloads.requests()), inventory })
                }));
                let usage = OptionFuture::from(held.as_ref().ok().map(|held| Usage::observe((&engine, &host), project, (held, memory_bytes), bound)));
                let (filesystem, accelerators, missing, usage) = tokio::join!(storage, accelerators, registries.missing(&host), usage);
                let (containers, held) = match held {
                    Ok(held) => {
                        let containers = held.containers.iter().filter_map(|native| Container::read(project, native)).map(|(name, held)| (name.into_owned(), held)).collect();
                        (Ok(containers), Some(held))
                    }
                    Err(failures) => (Err(failures.into()), None),
                };
                let docker = Docker {
                    id: info.id.clone().filter(|id| !id.is_empty()),
                    name: info.name.clone(),
                    version: info.server_version.clone(),
                    architecture: daemon.platform.architecture().clone(),
                    cpus: info.ncpu.filter(|_| info.cpu_cfs_quota != Some(false)).and_then(|count| NonZero::new(u32::try_from(count).ok()?)),
                    memory_bytes,
                    filesystem: filesystem.into(),
                    missing_registries: missing.map(|missing| missing.hosts().cloned().collect()).into(),
                    containers,
                    usage,
                    warnings: info.warnings.clone().unwrap_or_default(),
                };
                (Ok(docker), accelerators, held.map(|held| (engine.clone(), daemon, held)), false)
            }
            Err(error @ DockerError::ImageStore { .. }) => (Err(error.into()), None, None, false),
            Err(error) => match Installation::observe(&host, GROUP).await {
                Ok(installation) => (Err(error.into()), None, None, !installation.changes(&RELEASE).is_empty()),
                Err(unread) => (Err(DeploymentError::Failed(nev![error.into(), unread.into()])), None, None, false),
            },
        }
    };
    let (machine, connectivity, login, (docker, accelerators, reached, bootstrap)) = tokio::join!(Host::observe(&host), Interface::observe(&host), host.ssh_connection(), Box::pin(answered));
    let login = login.inspect_err(|error| tracing::debug!(error = %Report::new(error), "the machine did not say from where this login comes"));
    Ok((Observation { machine: machine?, docker, connectivity: connectivity.into(), login: login.ok().flatten(), accelerators, bootstrap }, reached))
}

fn known<T, E: Error>(out: &mut fmt::Formatter<'_>, subject: &str, reading: &Result<T, E>, show: impl FnOnce(&mut fmt::Formatter<'_>, &T) -> fmt::Result) -> fmt::Result {
    match reading {
        Ok(value) => show(out, value),
        Err(error) => write!(out, ", {subject} unknown ({})", Report::new(error)),
    }
}
