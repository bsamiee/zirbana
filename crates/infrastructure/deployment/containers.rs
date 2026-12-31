use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, NetworkingConfig};
use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use secrecy::ExposeSecret;
use strum::VariantArray;
use zirbana::app::process::{Lifecycle, Live, Ready};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Container, Lifetime, Run};
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::liveness::{Liveness, Question};
use zirbana_docker::containers::succession::Order;
use zirbana_docker::expiry::Deadlines;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Desired, Plan};
use zirbana_docker::{ContainerSpec, Daemon, Gateway, Label, Project, ProjectClient};
use zirbana_provisioning::outputs::Outputs;
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::{Logs, OnChange, Stop};

use crate::definition::values::{FileInput, Inputs};
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, labelled, network_alias};
use crate::host::paths::{EngineHome, Location};
use crate::machines::supervisor;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::{PROBE_INTERVAL, PROBE_TIMEOUT};
use crate::services::RecordSource;
use crate::state::Snapshot;
use crate::state::release::Replica;
use crate::state::volumes::{VolumeEntry, Volumes};
use crate::state::work::Infrastructure;
use crate::state::work::registration::Registration;
use crate::state::work::workloads::{self, Containers};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod volumes;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOSTS]

#[derive(Clone, Copy)]
pub(crate) struct HostContainers<'run> {
    pub docker: &'run ProjectClient,
    pub daemon: &'run Daemon,
    pub observed: &'run Observation,
    pub home: EngineHome<'run>,
    pub machine: Option<&'run Id<{ Kind::Machine }>>,
    pub declared: &'run [Container<Lifecycle<NonZero<u16>>>],
    pub network: Option<&'run Connectivity<'run>>,
    pub serving: &'run BTreeSet<String>,
}

// --- [SPECIFICATIONS]

pub(crate) struct Base<'run> {
    pub project: &'run Project,
    pub component: Component,
    pub gateway: Gateway,
    pub image: &'run PinnedImage,
    pub networks: NEVec<String>,
    pub alias: Option<String>,
    pub body: ContainerCreateBody,
}

pub(crate) struct Program<'run> {
    pub component: Component,
    pub image: &'run PinnedImage,
    pub alias: Option<String>,
    pub mounts: Vec<Mount>,
    pub inputs: &'run Inputs,
    pub addresses: Vec<(IpAddr, Option<NonZero<u16>>)>,
    pub is_routed: bool,
    pub body: ContainerCreateBody,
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

pub fn pinned(image: &ImageDigest) -> PinnedImage { PinnedImage::new(&image.reference, image.digest.clone()) }

impl<'run> HostContainers<'run> {
    // --- [ADDRESSES]

    pub(crate) fn addresses(&self) -> Vec<IpAddr> { self.network.zip(self.machine).map_or_else(|| vec![Ipv4Addr::LOCALHOST.into()], |(network, on)| network.addresses(on).into_iter().collect()) }

    // --- [CHANGES]

    pub(crate) async fn plan(
        &self,
        records: RecordSource<'_>,
        inputs: impl IntoIterator<Item = (&'run Container<Lifecycle<NonZero<u16>>>, Result<Inputs, DeploymentError>)>,
        pin: impl AsyncFn(&Reference) -> Result<PinnedImage, DeploymentError>,
        desired: Desired,
    ) -> Result<(Plan, BTreeMap<Address, Outputs<Infrastructure>>, Vec<(Address, DeploymentError)>), DeploymentError> {
        let Self { docker, observed, machine, .. } = self;
        let project = &docker.project;
        let (state, claim) = (records.state(), records.claim());
        let name = |container: &Container<_>| project.container_name(container.id.name());

        // --- [REQUIREMENTS]

        let written = inputs.into_iter().filter(|(container, _)| claim.is_none_or(|claim| claim.writes(&Address::from(&container.id))));
        let groups = written.into_group_map_by(|(container, _)| -> &Reference { container.image.as_ref() });
        let reading = stream::iter(groups).map(async |(reference, containers)| {
            let pinned = pin(reference).await.map_err(Arc::new);
            let read = containers.into_iter().map(async |(container, inputs)| {
                let replica = Replica { owner: (&container.id).into(), target: machine.cloned().map(ComputeTarget::Machine), number: None };
                let required = async {
                    let (inputs, image) = (inputs?, pinned.clone()?);
                    let keeps_data = container.run == Run::Continuous && matches!(container.lifetime, Lifetime::Stable);
                    let mounted = state.volumes.mounted_by(&replica.owner).filter(|(point, _)| keeps_data && point.replica == replica).map(VolumeEntry::from);
                    RecordError::retained(mounted.filter_map(|volume| volume.lost(observed)))?;
                    let held = match (container.lifetime, claim) {
                        (Lifetime::Expiring { .. }, _) => None,
                        (Lifetime::Stable, Some(_)) => Some(docker.acquire(&image, None).await?),
                        (Lifetime::Stable, None) => docker.image(image.digest.as_ref(), None).await?,
                    };
                    let paths = held.filter(|_| keeps_data).and_then(|image| image.config?.volumes);
                    let unmounted = paths.into_iter().flatten().filter(|path| container.mounts.keys().all(|mounted| mounted.as_ref() != path)).collect::<Vec<_>>();
                    Ok::<_, DeploymentError>((image, inputs, unmounted))
                };
                let required = required.await;
                (container, replica, required)
            });
            join_all(read).await
        });
        let required = reading.buffer_unordered(docker.concurrency.get()).collect::<Vec<_>>().await;

        // --- [SPECIFICATIONS]

        let lifetimes = self.declared.iter().filter_map(|container| match container.lifetime {
            Lifetime::Expiring { time, renew } => Some(zirbana_docker::expiry::Lifetime::new(*time.as_ref(), renew).map(|lifetime| (name(container), lifetime))),
            Lifetime::Stable => None,
        });
        let (host, folder) = (docker.host().machine.with_privilege(self.home.scope().into()), self.home.path(Location::Deadlines));
        let deadlines = Deadlines::read(&host, &folder, observed, lifetimes.collect::<Result<_, _>>()?).await?;
        let is_current = |container: &Container<_>| !deadlines.has_ended(&name(container));
        let now = Timestamp::now();
        let specify = |volumes: &mut Volumes| {
            let current = required.into_iter().flatten().filter(|(container, ..)| is_current(container));
            let specified = current.map(|(container, replica, required)| {
                let spec = required.and_then(|(image, inputs, unmounted)| {
                    let named = volumes::mounts(project, volumes, &container.mounts);
                    let mounts = named.into_iter().chain(volumes.mount(project, &replica, unmounted)).collect();
                    Ok(deadlines.limit(self.specification(container, &image, mounts, &inputs)?, now))
                });
                spec.map(|spec| (container, spec)).map_err(|error| (replica.owner, error))
            });
            specified.partition_result()
        };
        let (specs, refused): (Vec<_>, Vec<_>) = match claim {
            Some(claim) => claim.update(|next| Ok::<_, DeploymentError>(specify(&mut next.volumes))).await?,
            None => specify(&mut state.volumes.clone()),
        };

        // --- [PLAN]

        let unspecified = self.declared.iter().filter(|declared| is_current(declared) && specs.iter().all(|(container, _)| container.id != declared.id));
        let unspecified = unspecified.flat_map(Container::names).map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
        let kept = observed.containers.iter().filter(|held| unspecified.contains(held.name.as_str())).map(|held| held.id.clone());
        let (continuous, prepared): (Vec<_>, BTreeMap<_, _>) = specs.into_iter().partition_map(|(container, spec)| match container.run {
            Run::Continuous => Either::Left(nev![spec]),
            Run::Manual => {
                let registration = Registration::container(machine.cloned().map(ComputeTarget::from), None, container.timeout, spec);
                Either::Right((Address::from(&container.id), Outputs::confidential::<workloads::Container>(Containers::default(), Some(registration))))
            }
        });
        let desired = Desired { containers: continuous.into_iter().chain(desired.containers).collect(), serving: desired.serving.into_iter().chain(kept).collect(), ..desired };
        Ok((docker.plan(&desired, observed)?, prepared, refused))
    }

    fn specification(&self, container: &Container<Lifecycle<NonZero<u16>>>, image: &PinnedImage, mounts: Vec<Mount>, inputs: &Inputs) -> Result<ContainerSpec, DeploymentError> {
        let Self { docker, daemon, observed, machine, .. } = self;
        let project = &docker.project;
        let placement = self.network.map(|network| network.placement);
        let is_routed = placement.is_some_and(|placement| placement.is_routed(&(&container.id).into()));
        let is_reached = placement.is_none_or(|placement| is_routed && placement.entrances.iter().any(|entrance| Some(entrance) != *machine));
        let program = Program {
            component: Component::Container(container.id.clone()),
            image,
            alias: Some(network_alias(project, container.id.name())),
            mounts,
            inputs,
            addresses: self.addresses().into_iter().filter(|_| is_reached).map(|address| (address, None)).collect(),
            is_routed,
            body: ContainerCreateBody::default(),
        };
        let spec = program.spec(project, daemon.gateway, container)?;
        let former = container.names().skip(1).map(|former| project.container_name(former));
        let replaces = former.max_by_key(|former| observed.containers.iter().any(|held| held.name == *former));
        let is_own = |labels| matches!(Component::read(labels), Some(Component::Container(id)) if container.names().any(|name| name == id.name()));
        let mut serving = observed.containers.iter().filter(|held| self.serving.contains(&held.id)).map(|held| held.labels());
        let keeps_predecessor = is_routed || serving.any(|labels| project.owns(labels) && labelled(labels, Label::Session).is_none() && is_own(labels));
        let order = (keeps_predecessor && container.keep_running).then_some(Order::StartFirst);
        Ok(ContainerSpec { replaces, keeps_predecessor, order, ..spec }.sharing(project, inputs.networks.iter().cloned()))
    }
}

impl Program<'_> {
    pub(crate) fn spec<I>(self, project: &Project, gateway: Gateway, container: &Container<Lifecycle<NonZero<u16>>, (), I>) -> Result<ContainerSpec, DeploymentError> {
        let Self { component, image, alias, mounts, inputs: Inputs { variables, files, hosts, .. }, addresses, is_routed, body } = self;
        let is_declared = |mount: &&Mount| container.mounts.keys().any(|path| mount.target.as_deref() == Some(path.as_ref()));
        let existing_volumes = mounts.iter().filter(is_declared).filter_map(|mount| mount.source.clone()).collect();
        let published = container.port.filter(|_| !addresses.is_empty());
        let host = HostConfig {
            mounts: (!mounts.is_empty()).then_some(mounts),
            extra_hosts: (!hosts.is_empty()).then(|| hosts.iter().map(|(hostname, address)| format!("{hostname}:{address}")).collect()),
            port_bindings: published.map(|port| publish(addresses.into_iter().map(|(address, fixed)| PublishedPort::tcp(port, address, fixed)))),
            ..body.host_config.unwrap_or_default()
        };
        let env = variables.iter().map(|(key, value)| format!("{key}={}", value.expose_secret())).chain(body.env.into_iter().flatten()).collect::<Vec<_>>();
        let body = ContainerCreateBody { exposed_ports: published.map(|port| vec![ContainerPort::tcp(port).to_string()]), env: (!env.is_empty()).then_some(env), host_config: Some(host), ..body };
        let spec = Base { project, component, gateway, image, networks: nev![project.network().name], alias, body }.spec(container)?;
        let routed = |port| Liveness { question: Question::Response(port), every: PROBE_INTERVAL, within: PROBE_TIMEOUT, failures: <Live>::FAILURES };
        let liveness = container.keep.live.as_ref().map(supervisor::declared).or_else(|| container.port.filter(|_| is_routed).map(routed));
        Ok(ContainerSpec { uploads: files.iter().map(Upload::from).collect(), existing_volumes, liveness, ..spec })
    }
}

impl Base<'_> {
    pub(crate) fn spec<I>(self, container: &Container<Lifecycle<NonZero<u16>>, (), I>) -> Result<ContainerSpec, DeploymentError> {
        let (Self { project, component, gateway, image, networks, alias, body: base }, Container { id, command, keep, port, logs, memory, cpus, .. }) = (self, container);
        let Lifecycle { ready, reload, stop: Stop { signal, within: stop }, .. } = keep;
        let probe = match ready {
            None => zirbana_docker::containers::health::Probe { port: *port, .. },
            Some(Ready { probe, within }) => zirbana_docker::containers::health::Probe { check: Some(probe.into()), within: (*within).into(), .. },
        };
        let mut host = limits(base.host_config.unwrap_or_default(), *memory, *cpus, &Site::from(Address::from(&component)))?;
        let gateway = match gateway {
            Gateway::Bridge(address) => Some(format!("{HOST_ALIAS}:{address}")),
            Gateway::Native => None,
        };
        let is_replaced = |entry: &str| gateway.is_some() && entry.split_once(':').is_some_and(|(alias, _)| alias == HOST_ALIAS);
        let hosts = host.extra_hosts.take().into_iter().flatten().filter(|entry| !is_replaced(entry)).chain(gateway.clone()).collect::<Vec<_>>();
        let endpoint = EndpointSettings { aliases: alias.map(|alias| vec![alias]), ..EndpointSettings::default() };
        let endpoints = networks.iter().map(|network| (network.clone(), endpoint.clone())).collect();
        let body = ContainerCreateBody {
            labels: Some(base.labels.into_iter().flatten().chain([component.label()]).collect()),
            cmd: command.as_ref().map(|command| command.iter().cloned().collect()).or(base.cmd),
            stop_signal: signal.map(|signal| format!("SIG{signal}")).or(base.stop_signal),
            stop_timeout: base.stop_timeout.or(Some(stop.seconds())),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(endpoints) }),
            host_config: Some(HostConfig { log_config: Some(log_limits(*logs)), network_mode: Some(networks.first().clone()), extra_hosts: (!hosts.is_empty()).then_some(hosts), ..host }),
            ..base
        };
        let service = ContainerSpec::service(project, id.name().as_ref(), image.clone(), &[], body);
        Ok(ContainerSpec { identity: service.name.clone(), probe, reload: reload.clone().unwrap_or_default(), drain: keep.drains_within().into(), ..service })
    }
}

pub(crate) fn limits(host: HostConfig, memory: Option<Size>, cpus: Option<Cpus>, at: &Site) -> Result<HostConfig, DeploymentError> {
    let memory = memory.map(|Size(bytes)| i64::try_from(bytes.get()).map_err(|_| at.key("memory").refuse("exceeds the memory Docker can represent"))).transpose()?;
    let nano_cpus = cpus.map(|cpus| i64::from(cpus.thousandths().get()) * 1_000_000);
    Ok(HostConfig { memory: memory.or(host.memory), nano_cpus: nano_cpus.or(host.nano_cpus), ..host })
}

fn log_limits(Logs { max_size: Size(size), max_files }: Logs<Size>) -> HostConfigLogConfig {
    let labels = [Label::Project, Label::Name].map(|label| NAMESPACE.key(label)).join(",");
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", labels)];
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect()) }
}
