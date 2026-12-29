use core::iter;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::PathBuf;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, NetworkingConfig};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Container, Lifetime, Run};
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::expiry::{Deadline, ended_lifetime};
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Gateway, Host, Label, Project};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_provisioning::outputs::Outputs;
use zirbana_registry::{Client, PinnedImage};
use zirbana_service_manager::supervision::{Logs, OnChange, Stop};

use crate::application::image::image_volumes;
use crate::definition::values::{FileInput, Inputs};
use crate::host::ownership::{Component, NAMESPACE, labelled, network_alias};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::network::connectivity::Publications;
use crate::services::containers::ServiceLifetime;
use crate::state::Claim;
use crate::state::record::{Replica, Volumes};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod volumes;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ContainerHost<'run> {
    pub files: &'run crate::host::Host,
    pub docker: &'run Docker,
    pub daemon: &'run Daemon,
    pub machine: Option<&'run Name>,
    pub declared: &'run [Container<Lifecycle<NonZero<u16>>>],
    pub ingress: Option<Routed<'run>>,
    pub ports: BTreeMap<Address, NonZero<u16>>,
    pub private: Option<&'run Publications>,
    pub mounts: BTreeMap<Address, Result<Vec<Mount>, Arc<DeploymentError>>>,
    pub environments: BTreeMap<Address, Result<Inputs, DeploymentError>>,
    pub lifetime: ServiceLifetime<'run>,
}

#[derive(Clone, Copy)]
pub(crate) struct Routed<'run> {
    pub origin: Option<IpAddr>,
    pub placement: &'run zirbana_placement::placement::Placement,
    pub serving: &'run BTreeSet<String>,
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

#[must_use]
pub fn pinned(image: &ImageDigest) -> PinnedImage { PinnedImage::new(&image.reference, image.digest.clone(), None) }

pub fn declared(
    project: &Project,
    container: &Container<Lifecycle<NonZero<u16>>>,
    gateway: Gateway,
    image: &PinnedImage,
    now: Timestamp,
    (observed, deadlines): (&[ContainerInspectResponse], &BTreeMap<String, Deadline>),
    (storage, environment): (Vec<Mount>, &BTreeMap<String, SecretString>),
) -> Result<ContainerSpec, DeploymentError> {
    let name = project.container_name(container.id.name());
    let former = container.names().skip(1).map(|former| project.container_name(former));
    let replaces = former.max_by_key(|former| observed.iter().any(|held| name_of(held) == Some(former)));
    let names = iter::once(name.as_str()).chain(replaces.as_deref());
    let labels = expiry(container.lifetime)?.map(|lifetime| lifetime.labels(&project.namespace, lifetime.deadline(project, names, observed, deadlines, now)));
    let declared_mounts = storage.iter().filter(|mount| container.mounts.keys().any(|path| mount.target.as_deref() == Some(path.as_ref())));
    let existing_volumes = declared_mounts.filter_map(|mount| mount.source.clone()).collect();
    let host_config = (!storage.is_empty()).then(|| HostConfig { mounts: Some(storage), ..HostConfig::default() });
    let env = (!environment.is_empty()).then(|| environment.iter().map(|(key, value)| format!("{key}={}", value.expose_secret())).collect());
    Ok(ContainerSpec {
        replaces,
        existing_volumes,
        ..spec(project, &Component::Container(container.id.clone()), container, ContainerCreateBody { labels, host_config, env, ..ContainerCreateBody::default() }, gateway, image, &nev![
            project.network().name
        ])?
    })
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
    let Lifecycle { ready, reload, stop: Stop { signal, within: stop } } = keep;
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
    Ok(ContainerSpec { identity: service.name.clone(), probe, reload: reload.clone().unwrap_or_default(), drain: (*stop).into(), ..service })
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
    ContainerHost { files, docker, daemon, machine: on, declared: containers, ingress, mounts, environments, .. }: &ContainerHost<'_>,
    parts: &[NEVec<ContainerSpec>],
    observed: &Observation,
    images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
) -> Result<(Plan, BTreeMap<Address, Outputs>, Vec<(Address, DeploymentError)>), DeploymentError> {
    let (machine, home, privilege) = match docker.host() {
        Host::Ssh(connection) => (Machine::from(connection.clone()), EngineHome::System, Privilege::Root),
        _ => (Machine::Local, EngineHome::User(&files.home), Privilege::User),
    };
    let folder = home.path(Location::Directory(Directory::Deadlines));
    let expiring = containers.iter().filter_map(|container| {
        let name = project.container_name(container.id.name());
        let ended = ended_lifetime(project, &name, &folder);
        expiry(container.lifetime).map(|expiring| expiring.map(|expiring| (name, (ended, expiring)))).transpose()
    });
    let expiring = expiring.collect::<Result<BTreeMap<_, _>, _>>()?;
    let tracked =
        containers.iter().filter(|container| matches!(container.lifetime, Lifetime::Expiring { .. })).flat_map(Container::names).map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
    let held = observed.containers.iter().filter(|container| name_of(container).is_some_and(|name| tracked.contains(name))).filter_map(|container| container.id.as_deref());
    let current = held.map(|id| (home.path(Location::Deadline { id }), id)).collect::<BTreeMap<_, _>>();
    let read = machine.read_all(current.keys().chain(expiring.values().map(|(ended, _)| ended)).map(PathBuf::as_path), privilege).await?;
    let recorded = current.iter().filter_map(|(file, id)| {
        let unreadable = |error: &DockerError| tracing::warn!(container = id, error = %Report::new(error), "its recorded deadline cannot be read, so it starts another");
        Deadline::decode(file, read.get(file)?).inspect_err(unreadable).ok().map(|deadline| ((*id).to_owned(), deadline))
    });
    let deadlines = recorded.collect::<BTreeMap<_, _>>();
    let has_ended = |(ended, policy): &(PathBuf, zirbana_docker::expiry::Lifetime)| read.get(ended).is_some_and(|record| policy.has_ended(record));
    let has_expired = |container: &Container<_>| expiring.get(&project.container_name(container.id.name())).is_some_and(has_ended);
    let serving = observed.containers.iter().filter(|container| ingress.zip(container.id.as_ref()).is_some_and(|(routed, id)| routed.serving.contains(id)));
    let handed = serving.filter_map(|container| slot(project, container)).collect::<BTreeSet<_>>();
    let now = Timestamp::now();
    let specified = |container: &Container<_>, Inputs { variables, files }: &Inputs| {
        let storage = mounts.get(&Address::from(&container.id)).cloned().transpose()?.unwrap_or_default();
        let mut row = declared(project, container, daemon.gateway, &images(container.image.as_ref())?, now, (&observed.containers, &deadlines), (storage, variables))?;
        row.uploads.extend(files.iter().map(Upload::from));
        let address = Address::from(&container.id);
        let routes = ingress.iter().flat_map(|routed| routed.placement.routes_to(&address));
        let has_route = routes.clone().next().is_some();
        if has_route || container.names().any(|name| handed.contains(name)) {
            row.retention = if container.keep_running { Retention::KeepRunning } else { Retention::Keep };
        }
        let origin = ingress.filter(|_| has_route).and_then(|routed| routed.origin);
        if let (Some(address), Some(port)) = (origin.or_else(|| on.is_none().then_some(Ipv4Addr::LOCALHOST.into())), container.port) {
            row.body.exposed_ports = Some(vec![ContainerPort::tcp(port).to_string()]);
            row.body.host_config.get_or_insert_default().port_bindings = Some(publish([PublishedPort::tcp(port, address, None)]));
        }
        container.port.map(|port| crate::network::ingress::liveness::mark(&mut row, port, &container.keep, routes)).transpose().map(drop)?;
        Ok::<_, DeploymentError>(row)
    };
    let pending = containers.iter().filter(|container| !has_expired(container)).filter_map(|container| {
        let address = Address::from(&container.id);
        let environment = environments.get(&address)?;
        let planned =
            environment.as_ref().map_err(|error| DeploymentError::Reported(Report::new(error).to_string())).and_then(|environment| specified(container, environment)).and_then(|spec| match container
                .run
            {
                Run::Continuous => Ok(Either::Left(spec)),
                Run::Manual =>
                    crate::application::workloads::Registration::container(on.cloned(), None, container.timeout, spec).outputs(None).map(|outputs| Either::Right((address.clone(), outputs))),
            });
        Some(planned.map_err(|error| (address, error)))
    });
    let (wanted, refused): (Vec<_>, Vec<_>) = pending.partition_result();
    let (wanted, prepared): (Vec<_>, BTreeMap<_, _>) = wanted.into_iter().partition_map(core::convert::identity);
    let kept = containers.iter().filter(|container| !environments.get(&Address::from(&container.id)).is_some_and(Result::is_ok));
    let kept = kept.flat_map(Container::names).map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
    let mut observed = observed.clone();
    observed.serving.extend(observed.containers.iter().filter(|container| name_of(container).is_some_and(|name| kept.contains(name))).filter_map(|container| container.id.clone()));
    Ok((Plan::new(project, &wanted, parts, &observed)?, prepared, refused))
}

pub(crate) async fn apply_bound(
    project: &Project,
    host: &ContainerHost<'_>,
    owner: &Address,
    bound: NonZero<usize>,
    observed: Observation,
    image: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
    withdraw: impl AsyncFnOnce() -> Result<(), DeploymentError>,
) -> Result<Outputs, DeploymentError> {
    let container = host.declared.first().ok_or_else(|| crate::errors::refused(owner, "is not declared"))?;
    let names = container.names().map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
    let mut observed = observed;
    observed.serving.extend(observed.containers.iter().filter(|candidate| name_of(candidate).is_some_and(|name| !names.contains(name))).filter_map(|candidate| candidate.id.clone()));
    let (plan, mut prepared, refused) = planned(project, host, &[], &observed, image).await?;
    DeploymentError::all(refused.into_iter().map(|(_, error)| error))?;
    let plan = plan.select(|resource| names.contains(resource.name()))?;
    let is_interrupted = plan.interrupted().next().is_some();
    OptionFuture::from(is_interrupted.then(|| withdraw())).await.transpose()?;
    let progress = host.docker.advance_plan(project, plan, bound).await;
    let failed = progress.failed.into_iter().map(|(_, error)| error.into());
    let withheld = progress.withheld.into_iter().map(|(resource, needs)| DeploymentError::Reported(format!("{resource} waits for {needs:?}")));
    DeploymentError::all(failed.chain(withheld)).map(|()| prepared.remove(owner).unwrap_or_default())
}

pub(crate) async fn mounts(
    claim: Option<&Claim>,
    volumes: &Volumes,
    (docker, project, observed): (&Docker, &Project, &Observation),
    machine: Option<&Name>,
    declared: &[Container<Lifecycle<NonZero<u16>>>],
    images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
) -> Result<BTreeMap<Address, Result<Vec<Mount>, Arc<DeploymentError>>>, DeploymentError> {
    let reading = declared.iter().map(|container| (Replica { owner: (&container.id).into(), machine: machine.cloned(), number: None }, container));
    let reading = reading.filter(|(replica, _)| claim.is_none_or(|claim| claim.writes(&replica.owner))).map(async |(replica, container)| {
        let stored = async {
            let named = volumes::mounts(project, volumes, &container.mounts);
            if !matches!(container.lifetime, Lifetime::Stable) {
                return Ok((named, Vec::new()));
            }
            if container.run == Run::Continuous {
                RecordError::retained(volumes.lost(observed, machine).filter(|(lost, _)| **lost == replica).map(|(_, reason)| reason))?;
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

fn slot(project: &Project, container: &ContainerInspectResponse) -> Option<Id<{ Kind::Container }>> {
    let labels = labels(container).filter(|&labels| project.owns(Some(labels)) && labelled(Some(labels), Label::Session).is_none());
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
                None => registry.resolve(reference).await.map(|(image, _)| image),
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
