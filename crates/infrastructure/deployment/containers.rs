use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, NetworkingConfig};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use secrecy::{ExposeSecret, SecretString};
use strum::VariantArray;
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Container, Lifetime, Run};
use zirbana::errors::Site;
use zirbana::names::{Hostname, Name};
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::Addressed;
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::succession::Order;
use zirbana_docker::expiry::Deadlines;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Applied, Plan, Policy};
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Gateway, Host, Label, Project};
use zirbana_machine::Machine;
use zirbana_machine::Privilege;
use zirbana_provisioning::outputs::Outputs;
use zirbana_registry::{Client, PinnedImage};
use zirbana_service_manager::supervision::{Logs, OnChange, Stop};

use crate::application::image::image_volumes;
use crate::definition::values::{FileInput, Inputs};
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, labelled, network_alias};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::machines::supervisor::{self, LivenessProbe};
use crate::network::connectivity::Connectivity;
use crate::network::ingress::{PROBE_INTERVAL, PROBE_TIMEOUT};
use crate::services::containers::ServiceLifetime;
use crate::state::release::Replica;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::registration::Registration;
use crate::state::work::workloads::{self, Command, Containers};
use crate::state::work::{Infrastructure, Resource};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod volumes;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ContainerHost<'run> {
    pub files: &'run crate::host::Host,
    pub docker: &'run Docker,
    pub daemon: &'run Daemon,
    pub machine: Option<&'run Id<{ Kind::Machine }>>,
    pub declared: &'run [Container<Lifecycle<NonZero<u16>>>],
    pub ingress: Option<Routed<'run>>,
    pub ports: BTreeMap<Address, NonZero<u16>>,
    pub private: Option<&'run Connectivity<'run>>,
    pub addresses: Vec<IpAddr>,
    pub mounts: BTreeMap<Address, Result<Vec<Mount>, Arc<DeploymentError>>>,
    pub environments: BTreeMap<Address, Result<Inputs, Arc<DeploymentError>>>,
    pub lifetime: ServiceLifetime<'run>,
}

#[derive(Clone, Copy)]
pub(crate) struct Routed<'run> {
    pub placement: &'run zirbana_placement::placement::Placement,
    pub serving: &'run BTreeSet<String>,
}

#[derive(Clone)]
pub(crate) struct Program<'run> {
    pub mounts: Vec<Mount>,
    pub variables: &'run BTreeMap<String, SecretString>,
    pub uploads: Vec<Upload>,
    pub addresses: Vec<(IpAddr, Option<NonZero<u16>>)>,
    pub routes: Vec<&'run Addressed>,
    pub hosts: &'run BTreeSet<(Hostname, IpAddr)>,
}

impl From<&FileInput> for Upload {
    fn from(FileInput { path, owner, mode, change, content }: &FileInput) -> Self {
        let on_change = match change {
            OnChange::Restart => UploadChange::Recreate,
            OnChange::Reload => UploadChange::Reload,
            OnChange::None => UploadChange::Replace,
        };
        let owner = owner.as_ref().map_or(FileOwner::Container, |owner| {
            let (user, group) = owner.as_ref().split_once(':').map_or_else(|| (owner.as_ref(), None), |(user, group)| (user, Some(group.to_owned())));
            FileOwner::Named { user: user.to_owned(), group }
        });
        Self { path: path.clone(), mode: *mode, owner, bytes: content.expose_secret().to_vec().into(), on_change, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn kept_units(&self, project: &Project, awaited: &BTreeSet<Name>, is_declared: impl Fn(&Address) -> bool) -> BTreeSet<String> {
        let is_kept = |address: &Address| !is_declared(address) && self.protection(address).is_some();
        let containers = self.records.keys().filter(|address| is_kept(address)).filter_map(|address| if let [Segment::Container(name)] = address.segments() { Some(name.clone()) } else { None });
        let proxies = self.proxies(is_kept).into_iter().filter(|proxy| !is_declared(&Segment::Instance(proxy.clone()).into()));
        let instances = self.services.instances.iter().filter(|(name, _)| awaited.contains::<Name>(name) || is_kept(&self.services.address(name)));
        let units = instances.flat_map(|(name, instance)| {
            let roles = instance.engine().map_or(ServiceRole::VARIANTS, |engine| ServiceRole::of(engine.into()));
            roles.iter().map(move |role| role.container_name(project, name))
        });
        containers.chain(proxies).map(|name| project.container_name(name)).chain(units).chain(self.router_units(project)).collect()
    }

    pub(crate) fn router_units(&self, project: &Project) -> impl Iterator<Item = String> {
        let routed = self.services.instances.iter().filter(|(_, instance)| !instance.poolers.is_empty());
        routed.map(|(name, _)| ServiceRole::Router.container_name(project, name))
    }
}

#[must_use]
pub fn pinned(image: &ImageDigest) -> PinnedImage { PinnedImage::new(&image.reference, image.digest.clone()) }

pub(crate) fn declared(
    project: &Project,
    container: &Container<Lifecycle<NonZero<u16>>>,
    gateway: Gateway,
    image: &PinnedImage,
    now: Timestamp,
    (observed, deadlines): (&[zirbana_docker::containers::Container], &Deadlines),
    program: Program<'_>,
) -> Result<ContainerSpec, DeploymentError> {
    let former = container.names().skip(1).map(|former| project.container_name(former));
    let replaces = former.max_by_key(|former| observed.iter().any(|held| *held.name == *former));
    let spec = specification(project, &Component::Container(container.id.clone()), container, program, ContainerCreateBody::default(), gateway, image)?;
    Ok(deadlines.limit(ContainerSpec { replaces, ..spec }, now))
}

pub(crate) fn specification<I>(
    project: &Project,
    component: &Component,
    container: &Container<Lifecycle<NonZero<u16>>, (), I>,
    Program { mounts, variables, uploads, addresses, routes, hosts }: Program<'_>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &PinnedImage,
) -> Result<ContainerSpec, DeploymentError> {
    let is_declared = |mount: &&Mount| container.mounts.keys().any(|path| mount.target.as_deref() == Some(path.as_ref()));
    let existing_volumes = mounts.iter().filter(is_declared).filter_map(|mount| mount.source.clone()).collect();
    let published = container.port.filter(|_| !addresses.is_empty());
    let host = HostConfig {
        mounts: (!mounts.is_empty()).then_some(mounts),
        extra_hosts: (!hosts.is_empty()).then(|| hosts.iter().map(|(hostname, address)| format!("{hostname}:{address}")).collect()),
        port_bindings: published.map(|port| publish(addresses.into_iter().map(|(address, fixed)| PublishedPort::tcp(port, address, fixed)))),
        ..base.host_config.unwrap_or_default()
    };
    let env = variables.iter().map(|(key, value)| format!("{key}={}", value.expose_secret())).chain(base.env.into_iter().flatten()).collect::<Vec<_>>();
    let base = ContainerCreateBody { exposed_ports: published.map(|port| vec![ContainerPort::tcp(port).to_string()]), env: (!env.is_empty()).then_some(env), host_config: Some(host), ..base };
    let mut spec = spec(project, component, container, base, gateway, image, &nev![project.network().name])?;
    let routed = container.port.filter(|_| !routes.is_empty()).map(|port| LivenessProbe::routed(port, PROBE_INTERVAL, PROBE_TIMEOUT));
    supervisor::mark(&mut spec, &container.keep, routed)?;
    Ok(ContainerSpec { uploads, existing_volumes, ..spec })
}

pub(crate) fn spec<I>(
    project: &Project,
    component: &Component,
    container: &Container<Lifecycle<NonZero<u16>>, (), I>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &PinnedImage,
    networks: &NEVec<String>,
) -> Result<ContainerSpec, DeploymentError> {
    let Container { id, command, keep, port, logs, memory, cpus, .. } = container;
    let Lifecycle { ready, reload, stop: Stop { signal, within: stop }, .. } = keep;
    let probe = match ready {
        None => zirbana_docker::containers::health::Probe { port: *port, .. },
        Some(Ready { probe, within }) => zirbana_docker::containers::health::Probe { check: Some(probe.into()), within: (*within).into(), .. },
    };
    let mut host = limits(base.host_config.unwrap_or_default(), *memory, *cpus, &Site::from(id))?;
    let gateway = match gateway {
        Gateway::Bridge(address) => Some(format!("{HOST_ALIAS}:{address}")),
        Gateway::Native => None,
    };
    let is_replaced = |entry: &str| gateway.is_some() && entry.split_once(':').is_some_and(|(alias, _)| alias == HOST_ALIAS);
    let hosts = host.extra_hosts.take().into_iter().flatten().filter(|entry| !is_replaced(entry)).chain(gateway.clone()).collect::<Vec<_>>();
    let endpoint = |network: &String| (network.clone(), EndpointSettings { aliases: Some(vec![network_alias(project, id.name())]), ..EndpointSettings::default() });
    let labels = base.labels.into_iter().flatten().chain([component.label()]);
    let body = ContainerCreateBody {
        labels: Some(labels.collect()),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()).or(base.cmd),
        stop_signal: signal.map(|signal| format!("SIG{signal}")).or(base.stop_signal),
        stop_timeout: base.stop_timeout.or(Some(stop.seconds())),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(networks.iter().map(endpoint).collect()) }),
        host_config: Some(HostConfig { log_config: Some(log_limits(*logs)), network_mode: Some(networks.first().clone()), extra_hosts: (!hosts.is_empty()).then_some(hosts), ..host }),
        ..base
    };
    let service = ContainerSpec::service(project, id.name().as_ref(), image.clone(), &[], body);
    Ok(ContainerSpec { identity: service.name.clone(), probe, reload: reload.clone().unwrap_or_default(), drain: keep.drains_within().into(), ..service })
}

pub(crate) fn limits(host: HostConfig, memory: Option<Size>, cpus: Option<Cpus>, at: &Site) -> Result<HostConfig, DeploymentError> {
    let memory = memory.map(|Size(bytes)| i64::try_from(bytes.get()).map_err(|_| at.key("memory").refuse("exceeds the memory Docker can represent"))).transpose()?;
    let nano_cpus = cpus.map(|cpus| i64::from(cpus.thousandths().get()) * 1_000_000);
    Ok(HostConfig { memory: memory.or(host.memory), nano_cpus: nano_cpus.or(host.nano_cpus), ..host })
}

pub fn expiry(lifetime: Lifetime) -> Result<Option<zirbana_docker::expiry::Lifetime>, DockerError> {
    match lifetime {
        Lifetime::Expiring { time, renew } => zirbana_docker::expiry::Lifetime::new(*time.as_ref(), renew).map(Some),
        Lifetime::Stable => Ok(None),
    }
}

pub(crate) async fn planned(
    project: &Project,
    ContainerHost { files, docker, daemon, machine: on, declared: containers, ingress, mounts, environments, addresses, .. }: &ContainerHost<'_>,
    parts: &[NEVec<ContainerSpec>],
    (observed, mut policy): (&Observation, Policy),
    images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
) -> Result<(Plan, BTreeMap<Address, Outputs<Infrastructure>>, Vec<(Address, DeploymentError)>), DeploymentError> {
    let (machine, home, privilege) = match docker.host() {
        Host::Ssh(connection) => (Machine::from(connection.clone()), EngineHome::System, Privilege::Root),
        _ => (Machine::LOCAL, EngineHome::User(&files.home), Privilege::User),
    };
    let lifetimes = containers.iter().filter_map(|container| expiry(container.lifetime).map(|lifetime| Some((project.container_name(container.id.name()), lifetime?))).transpose());
    let folder = home.path(Location::Directory(Directory::Deadlines));
    let deadlines = Deadlines::read(&machine.with_privilege(privilege), &folder, observed, lifetimes.collect::<Result<_, _>>()?).await?;
    let has_expired = |container: &Container<_>| deadlines.has_ended(&project.container_name(container.id.name()));
    let serving = observed.containers.iter().filter(|container| ingress.is_some_and(|routed| routed.serving.contains(&container.id)));
    let handed = serving.filter_map(|container| slot(project, container)).collect::<BTreeSet<_>>();
    let now = Timestamp::now();
    let is_reached = |container: &Address| ingress.is_none_or(|routed| routed.placement.is_routed(container) && routed.placement.entrances.iter().any(|entrance| Some(entrance) != *on));
    let specified = |container: &Container<_>, Inputs { variables, files, networks, hosts }: &Inputs| {
        let address = Address::from(&container.id);
        let program = Program {
            mounts: mounts.get(&address).cloned().transpose()?.unwrap_or_default(),
            variables,
            uploads: files.iter().map(Upload::from).collect(),
            addresses: addresses.iter().filter(|_| is_reached(&address)).map(|address| (*address, None)).collect(),
            routes: ingress.iter().flat_map(|routed| routed.placement.routes_to(&address)).collect(),
            hosts,
        };
        let is_routed = !program.routes.is_empty() || container.names().any(|name| handed.contains(name));
        let mut row = declared(project, container, daemon.gateway, &images(container.image.as_ref())?, now, (&observed.containers, &deadlines), program)?;
        if is_routed {
            row.keeps_predecessor = true;
            row.order = container.keep_running.then_some(Order::StartFirst);
        }
        Ok::<_, DeploymentError>(row.sharing(networks.iter().cloned()))
    };
    let pending = containers.iter().filter(|container| !has_expired(container)).filter_map(|container| {
        let address = Address::from(&container.id);
        let environment = environments.get(&address)?;
        let inputs = environment.as_ref().map_err(|error| DeploymentError::from(Arc::clone(error)));
        let planned = inputs.and_then(|inputs| specified(container, inputs)).map(|spec| match container.run {
            Run::Continuous => Either::Left(spec),
            Run::Manual => {
                let command = Command { registration: Some(Registration::container(on.cloned().map(ComputeTarget::from), None, container.timeout, spec)) };
                Either::Right((address.clone(), workloads::Container::complete(Containers::default(), command)))
            }
        });
        Some(planned.map_err(|error| (address, error)))
    });
    let (wanted, refused): (Vec<_>, Vec<_>) = pending.partition_result();
    let (wanted, prepared): (Vec<_>, BTreeMap<_, _>) = wanted.into_iter().partition_map(core::convert::identity);
    let kept = containers.iter().filter(|container| !environments.get(&Address::from(&container.id)).is_some_and(Result::is_ok));
    let kept = kept.flat_map(Container::names).map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
    policy.serving.extend(observed.containers.iter().filter(|container| kept.contains(container.name.as_str())).map(|container| container.id.clone()));
    Ok((Plan::new(&wanted, parts, observed, &policy)?, prepared, refused))
}

pub(crate) async fn apply_bound(
    project: &Project,
    host: &ContainerHost<'_>,
    owner: &Address,
    bound: NonZero<usize>,
    (observed, mut policy): (&Observation, Policy),
    image: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
    before_stop: impl AsyncFn(&[zirbana_docker::containers::Container]) -> Result<(), DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let container = host.declared.first().ok_or_else(|| crate::errors::refused(owner, "is not declared"))?;
    let names = container.names().map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
    policy.serving.extend(observed.containers.iter().filter(|candidate| !names.contains(candidate.name.as_str())).map(|candidate| candidate.id.clone()));
    let (plan, mut prepared, refused) = planned(project, host, &[], (observed, policy), image).await?;
    DeploymentError::all(refused.into_iter().map(|(_, error)| error))?;
    let plan = plan.select(|resource| names.contains(resource.name()))?;
    let Applied { failed, withheld, .. } = host.docker.advance_plan(plan, bound, before_stop).await;
    let failed = failed.into_iter().map(|(_, error)| error);
    let withheld = withheld.into_iter().map(|(resource, needs)| DeploymentError::reported(FailureClass::Unavailable, format!("{resource} waits for {}", needs.iter().format(", "))));
    DeploymentError::all(failed.chain(withheld)).map(|()| prepared.remove(owner).unwrap_or_default())
}

pub(crate) async fn mounts(
    claim: Option<&Claim>,
    volumes: &Volumes,
    (docker, project, observed): (&Docker, &Project, &Observation),
    machine: Option<&Id<{ Kind::Machine }>>,
    declared: &[Container<Lifecycle<NonZero<u16>>>],
    images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
) -> Result<BTreeMap<Address, Result<Vec<Mount>, Arc<DeploymentError>>>, DeploymentError> {
    let reading = declared.iter().map(|container| (Replica { owner: (&container.id).into(), target: machine.cloned().map(ComputeTarget::Machine), number: None }, container));
    let reading = reading.filter(|(replica, _)| claim.is_none_or(|claim| claim.writes(&replica.owner))).map(async |(replica, container)| {
        let stored = async {
            let named = volumes::mounts(project, volumes, &container.mounts);
            if !matches!(container.lifetime, Lifetime::Stable) {
                return Ok((named, Vec::new()));
            }
            if container.run == Run::Continuous {
                let mounted = volumes.mounted_by(&replica.owner).filter(|(point, _)| point.replica == replica).map(VolumeEntry::from);
                RecordError::retained(mounted.filter_map(|volume| volume.lost(observed)))?;
            }
            let pinned = images(container.image.as_ref())?;
            let held = match claim {
                Some(_) => Some(docker.acquire(&pinned, None).await?),
                None => docker.image(pinned.digest.as_ref(), None).await?,
            };
            let image = held.filter(|_| container.run == Run::Continuous).map_or_default(image_volumes);
            let paths = image.into_iter().filter(|path| container.mounts.keys().all(|mounted| mounted.as_ref() != path)).collect();
            Ok::<_, DeploymentError>((named, paths))
        };
        let paths = stored.await;
        (replica, paths)
    });
    let read = join_all(reading).await;
    let draw = |held: &mut Volumes| {
        let mounted = read.into_iter().map(|(replica, paths)| {
            let mounts = paths.map(|(named, paths)| named.into_iter().chain(held.mount(project, &replica, paths)).collect()).map_err(Arc::new);
            (replica.owner, mounts)
        });
        mounted.collect()
    };
    match claim {
        Some(claim) => claim.update(|next| Ok(draw(&mut next.volumes))).await,
        None => Ok(draw(&mut volumes.clone())),
    }
}

fn slot(project: &Project, container: &zirbana_docker::containers::Container) -> Option<Id<{ Kind::Container }>> {
    let labels = container.labels().filter(|&labels| project.owns(Some(labels)) && labelled(Some(labels), Label::Session).is_none());
    match Component::read(labels)? {
        Component::Container(id) => Some(id),
        Component::Process { .. } | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
    }
}

pub(crate) async fn resolve_images<'read>(
    (docker, platform): (&Docker, &Platform),
    references: impl IntoIterator<Item = &'read Reference>,
    registry: &Client,
    bound: NonZero<usize>,
) -> Result<HashMap<&'read Reference, Result<PinnedImage, Arc<DeploymentError>>>, DeploymentError> {
    stream::iter(references.into_iter().unique())
        .map(async |reference: &'read Reference| {
            let cached = reference.digest().map(|digest| docker.image(digest, Some(platform)));
            let resolved = match OptionFuture::from(cached).await.transpose()?.flatten() {
                Some(_) => reference.whole().parse(),
                None => registry.resolve(reference).await.map(|found| found.image),
            };
            Ok::<_, DeploymentError>((reference, resolved.map_err(|error| Arc::new(DeploymentError::from(error)))))
        })
        .buffer_unordered(bound.get())
        .try_collect()
        .await
}

fn log_limits(Logs { max_size: Size(size), max_files }: Logs<Size>) -> HostConfigLogConfig {
    let labels = [Label::Project, Label::Name].map(|label| NAMESPACE.key(label)).join(",");
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", labels)];
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect()) }
}
