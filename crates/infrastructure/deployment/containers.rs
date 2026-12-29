use core::iter;
use core::net::IpAddr;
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
use zirbana::names::{ContainerVariable, Name};
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::containers::files::Upload;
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
use zirbana_provisioning::execution::Outputs;
use zirbana_registry::{Client, PinnedImage, RegistryError};
use zirbana_service_manager::supervision::{Logs, Stop};

use crate::application::image::Runnable;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::network::connectivity::Publications;
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};
use crate::record::{Replica, Volumes};
use crate::services::containers::ServiceLifetime;
use crate::state::Claim;
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ContainerHost<'run> {
    pub files: &'run crate::host::Host,
    pub docker: &'run Docker,
    pub daemon: &'run Daemon,
    pub machine: Option<&'run Name>,
    pub declared: &'run [Container<Lifecycle<NonZero<u16>>>],
    pub ingress: Option<Routed<'run>>,
    pub private: Option<&'run Publications>,
    pub mounts: BTreeMap<Address, Result<Vec<Mount>, Arc<DeploymentError>>>,
    pub environments: BTreeMap<Address, Result<BTreeMap<ContainerVariable, SecretString>, DeploymentError>>,
    pub authorities: BTreeMap<String, String>,
    pub lifetime: ServiceLifetime<'run>,
}

#[derive(Clone, Copy)]
pub(crate) struct Routed<'run> {
    pub origin: Option<IpAddr>,
    pub placement: &'run zirbana_placement::placement::Placement,
    pub serving: &'run BTreeSet<String>,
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
    (storage, environment): (Vec<Mount>, &BTreeMap<ContainerVariable, SecretString>),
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
        ..spec(project, container, ContainerCreateBody { labels, host_config, env, ..ContainerCreateBody::default() }, gateway, image, &nev![format!("{NAMESPACE}.{project}")])?
    })
}

pub(crate) fn spec<I>(
    project: &Project,
    container: &Container<Lifecycle<NonZero<u16>>, (), I>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &PinnedImage,
    networks: &NEVec<String>,
) -> Result<ContainerSpec, DeploymentError> {
    let Container { id, command, keep, port, logs, memory, cpus, .. } = container;
    let Lifecycle { ready, stop: Stop { signal, within: stop } } = keep;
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
    let endpoint = |network: &String| (network.clone(), EndpointSettings { aliases: Some(vec![id.name().to_string()]), ..EndpointSettings::default() });
    let body = ContainerCreateBody {
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()).or(base.cmd),
        stop_signal: signal.map(|signal| format!("SIG{signal}")).or(base.stop_signal),
        stop_timeout: base.stop_timeout.or(Some(stop.seconds())),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(networks.iter().map(endpoint).collect()) }),
        host_config: Some(HostConfig { log_config: Some(log_limits(*logs)), network_mode: Some(networks.first().clone()), extra_hosts: (!hosts.is_empty()).then_some(hosts), ..host }),
        ..base
    };
    Ok(ContainerSpec { identity: id.to_string(), probe, drain: (*stop).into(), ..ContainerSpec::service(project, id.name().as_ref(), image.clone(), &[], body) })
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
    ContainerHost { files, docker, daemon, machine: on, declared: containers, ingress, mounts, environments, authorities, .. }: &ContainerHost<'_>,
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
        let ended = ended_lifetime(project, &container.id.to_string(), &folder);
        expiry(container.lifetime).map(|expiring| expiring.map(|expiring| (project.container_name(container.id.name()), (ended, expiring)))).transpose()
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
    let specified = |container: &Container<_>, environment: &BTreeMap<_, _>| {
        let storage = mounts.get(&Address::from(&container.id)).cloned().transpose()?.unwrap_or_default();
        let mut row = declared(project, container, daemon.gateway, &images(container.image.as_ref())?, now, (&observed.containers, &deadlines), (storage, environment))?;
        row.uploads.extend(authorities.iter().map(|(path, text)| Upload { path: path.clone(), mode: 0o644, bytes: text.clone().into_bytes().into(), .. }));
        let address = Address::from(&container.id);
        let routes = ingress.iter().flat_map(|routed| routed.placement.routes_to(&address));
        let has_route = routes.clone().next().is_some();
        if has_route || container.names().any(|name| handed.contains(name)) {
            row.retention = if container.keep_running { Retention::KeepRunning } else { Retention::Keep };
        }
        if let (Some(origin), Some(port)) = (ingress.filter(|_| has_route).and_then(|routed| routed.origin), container.port) {
            row.body.exposed_ports = Some(vec![ContainerPort::tcp(port).to_string()]);
            row.body.host_config.get_or_insert_default().port_bindings = Some(publish([PublishedPort::tcp(port, origin, None)]));
            row.fixed_ports = true;
        }
        container.port.map(|port| crate::ingress::liveness::mark(&mut row, port, &container.keep, routes)).transpose().map(drop)?;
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
                Run::Manual => crate::workloads::Registration::container(on.cloned(), None, container.timeout, spec).outputs(None).map(|outputs| Either::Right((address.clone(), outputs))),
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
    withdraw: impl AsyncFnOnce(core::time::Duration) -> Result<(), DeploymentError>,
) -> Result<Outputs, DeploymentError> {
    let container = host.declared.first().ok_or_else(|| crate::storage::refused(owner, "is not declared"))?;
    let names = container.names().map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
    let mut observed = observed;
    observed.serving.extend(observed.containers.iter().filter(|candidate| name_of(candidate).is_some_and(|name| !names.contains(name))).filter_map(|candidate| candidate.id.clone()));
    let (plan, mut prepared, refused) = planned(project, host, &[], &observed, image).await?;
    DeploymentError::all(refused.into_iter().map(|(_, error)| error))?;
    let plan = plan.select(|resource| names.contains(resource.name()))?;
    let drain = plan.interrupted(&observed).map(|spec| spec.drain).max();
    OptionFuture::from(drain.map(|within| withdraw(within))).await.transpose()?;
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
            let named = crate::volumes::mounts(project, volumes, &container.mounts);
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
            let image = held.filter(|_| container.run == Run::Continuous).map_or_default(|image| Runnable::from(image).volumes);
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
    let labels = labels(container);
    let is_other = labelled(labels, Label::Session).is_some() || [WorkloadLabel::Application, WorkloadLabel::Ingress].into_iter().any(|label| labelled(labels, label).is_some());
    labelled(labels, Label::Name).filter(|_| project.owns(labels) && !is_other)?.parse().ok()
}

pub(crate) async fn resolve_images<'read, 'registry>(
    (docker, platform): (&Docker, &Platform),
    references: impl IntoIterator<Item = &'read Reference>,
    (registry, supplied): (&Client, impl Future<Output = Result<&'registry Client, DeploymentError>>),
    bound: NonZero<usize>,
) -> Result<HashMap<&'read Reference, Result<PinnedImage, Arc<DeploymentError>>>, DeploymentError> {
    use futures::{FutureExt, TryFutureExt};

    let supplied = supplied.map_err(Arc::new).shared();
    let failure = |error: RegistryError| Arc::new(DeploymentError::from(error));
    let published = async |reference: &Reference| {
        let first = registry.resolve(reference).await;
        let retry = first.as_ref().is_err_and(RegistryError::can_retry_with_credentials).then(|| supplied.clone());
        let other = OptionFuture::from(retry).await.transpose()?.filter(|client| !core::ptr::eq(*client, registry));
        let resolved = OptionFuture::from(other.map(|client| client.resolve(reference))).await.unwrap_or(first);
        resolved.map(|(image, _)| image).map_err(failure)
    };
    stream::iter(references.into_iter().unique())
        .map(async |reference: &'read Reference| {
            let cached = reference.digest().map(|digest| docker.image(digest, Some(platform)));
            let resolved = match OptionFuture::from(cached).await.transpose()?.flatten() {
                Some(_) => PinnedImage::parse(&reference.whole()).map_err(failure),
                None => published(reference).await,
            };
            Ok::<_, DeploymentError>((reference, resolved))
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

pub(crate) async fn write_file(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), content: &[u8]) -> Result<(), DockerError> {
    docker.replace_file(&NAMESPACE, container, Upload { path: path.to_owned(), uid, gid, bytes: content.to_vec().into(), .. }).await
}
