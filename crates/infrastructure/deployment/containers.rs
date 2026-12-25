use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::PathBuf;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType, NetworkingConfig};
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use uuid::Uuid;
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Container, Lifetime};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::expiry::{Deadline, ended_lifetime};
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Gateway, Host, Label, Project};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_registry::{Client, PinnedImage, RegistryError};
use zirbana_service_manager::supervision::{Logs, Stop};

use crate::host::paths::{Directory, EngineHome, Location};
use crate::network::connectivity::Publications;
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};
use crate::record::{MountPoint, Volumes};
use crate::services::containers::ServiceLifetime;
use crate::state::Claim;
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ContainerHost<'run> {
    pub files: &'run crate::host::Host,
    pub docker: &'run Docker,
    pub daemon: &'run Daemon,
    pub declared: &'run [Container<Lifecycle<NonZero<u16>>>],
    pub ingress: Option<Routed<'run>>,
    pub private: Option<&'run Publications>,
    pub kept: BTreeMap<Address, Result<Vec<Mount>, Arc<DeploymentError>>>,
    pub lifetime: ServiceLifetime<'run>,
}

#[derive(Clone, Copy)]
pub(crate) struct Routed<'run> {
    pub origin: Option<IpAddr>,
    pub containers: &'run BTreeSet<Id<{ Kind::Container }>>,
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
    storage: Vec<Mount>,
) -> Result<ContainerSpec, DeploymentError> {
    let name = project.container_name(container.id.name());
    let former = container.options.aliases.iter().filter_map(|former| if let [Segment::Container(former)] = former.segments() { Some(project.container_name(former)) } else { None });
    let replaces = former.max_by_key(|former| observed.iter().any(|held| name_of(held) == Some(former)));
    let names = iter::once(name.as_str()).chain(replaces.as_deref());
    let labels = expiry(container.lifetime)?.map(|lifetime| lifetime.labels(&project.namespace, lifetime.deadline(project, names, observed, deadlines, now)));
    let host_config = (!storage.is_empty()).then(|| HostConfig { mounts: Some(storage), ..HostConfig::default() });
    Ok(ContainerSpec { replaces, ..spec(project, container, ContainerCreateBody { labels, host_config, ..ContainerCreateBody::default() }, gateway, image, &nev![format!("{NAMESPACE}.{project}")])? })
}

pub(crate) fn spec<I>(
    project: &Project,
    container: &Container<Lifecycle<NonZero<u16>>, (), I>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &PinnedImage,
    networks: &NEVec<String>,
) -> Result<ContainerSpec, DeploymentError> {
    let Container { id, image: _, command, env, lifetime: _, keep, port, logs, on: (), origin: _, options: _ } = container;
    let Lifecycle { ready, stop: Stop { signal, within: stop } } = keep;
    let probe = match ready {
        None => zirbana_docker::containers::health::Probe { port: *port, .. },
        Some(Ready::Probe { probe, within }) => zirbana_docker::containers::health::Probe { check: Some(probe.into()), within: (*within).into(), .. },
        Some(Ready::Notify) => return Err(DeploymentError::Unsupported { target: id.name().clone(), reason: "a container cannot announce readiness through `notify`".to_owned() }),
    };
    let env = base.env.into_iter().flatten().chain(env.iter().map(|(key, value)| format!("{key}={value}"))).collect::<Vec<_>>();
    let mut host = base.host_config.unwrap_or_default();
    let gateway = match gateway {
        Gateway::Bridge(address) => Some(format!("{HOST_ALIAS}:{address}")),
        Gateway::Native => None,
    };
    let is_replaced = |entry: &str| gateway.is_some() && entry.split_once(':').is_some_and(|(alias, _)| alias == HOST_ALIAS);
    let hosts = host.extra_hosts.take().into_iter().flatten().filter(|entry| !is_replaced(entry)).chain(gateway.clone()).collect::<Vec<_>>();
    let endpoint = |network: &String| (network.clone(), EndpointSettings { aliases: Some(vec![id.name().to_string()]), ..EndpointSettings::default() });
    let body = ContainerCreateBody {
        env: (!env.is_empty()).then_some(env),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()).or(base.cmd),
        stop_signal: signal.map(|signal| format!("SIG{signal}")).or(base.stop_signal),
        stop_timeout: base.stop_timeout.or(Some(stop.seconds())),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(networks.iter().map(endpoint).collect()) }),
        host_config: Some(HostConfig { log_config: Some(log_limits(*logs)), network_mode: Some(networks.first().clone()), extra_hosts: (!hosts.is_empty()).then_some(hosts), ..host }),
        ..base
    };
    Ok(ContainerSpec { identity: id.to_string(), probe, drain: (*stop).into(), ..ContainerSpec::service(project, id.name().as_ref(), image.clone(), &[], body) })
}

pub fn expiry(lifetime: Lifetime) -> Result<Option<zirbana_docker::expiry::Lifetime>, DockerError> {
    match lifetime {
        Lifetime::Expiring { time, renew } => zirbana_docker::expiry::Lifetime::new(*time.as_ref(), renew).map(Some),
        Lifetime::Stable => Ok(None),
    }
}

pub(crate) async fn planned(
    project: &Project,
    ContainerHost { files, docker, daemon, declared: containers, ingress, kept, .. }: &ContainerHost<'_>,
    parts: &[NEVec<ContainerSpec>],
    observed: &Observation,
    images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
) -> Result<(Plan, Vec<(Address, DeploymentError)>), DeploymentError> {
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
    let held = observed.containers.iter().filter(|container| name_of(container).is_some_and(|name| expiring.contains_key(name))).filter_map(|container| container.id.as_deref());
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
    let specified = |container: &Container<_>| {
        let storage = kept.get(&Address::from(&container.id)).cloned().transpose()?.unwrap_or_default();
        let mut row = declared(project, container, daemon.gateway, &images(container.image.as_ref())?, now, (&observed.containers, &deadlines), storage)?;
        let routed = ingress.filter(|routed| routed.containers.contains(&container.id));
        if routed.is_some() || handed.iter().any(|former| *former == container.id || container.options.aliases.contains(&former.into())) {
            row.retention = Retention::KeepRunning;
        }
        if let (Some(address), Some(port)) = (routed.and_then(|routed| routed.origin), container.port) {
            row.body.exposed_ports = Some(vec![ContainerPort::tcp(port).to_string()]);
            row.body.host_config.get_or_insert_default().port_bindings = Some(publish([PublishedPort::tcp(port, address, None)]));
        }
        Ok::<_, DeploymentError>(row)
    };
    let pending = containers.iter().filter(|container| !has_expired(container));
    let (wanted, refused): (Vec<_>, Vec<_>) = pending.map(|container| specified(container).map_err(|error| Box::new((Address::from(&container.id), error)))).partition_result();
    Ok((Plan::new(project, &wanted, parts, observed)?, refused.into_iter().map(|refused| *refused).collect()))
}

pub(crate) async fn kept(
    claim: Option<&Claim>,
    volumes: &Volumes,
    (docker, project, observed): (&Docker, &Project, &Observation),
    machine: Option<&Name>,
    declared: &[Container<Lifecycle<NonZero<u16>>>],
    images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
) -> Result<BTreeMap<Address, Result<Vec<Mount>, Arc<DeploymentError>>>, DeploymentError> {
    let lasting = declared.iter().filter(|container| matches!(container.lifetime, Lifetime::Stable)).map(|container| (Address::from(&container.id), container));
    let reading = lasting.filter(|(owner, _)| claim.is_none_or(|claim| claim.writes(owner))).map(async |(owner, container)| {
        let stored = async {
            RecordError::retained(volumes.lost(observed, |point| point.owner == owner).map(|(.., reason)| reason))?;
            Ok::<_, DeploymentError>(docker.acquire(&images(container.image.as_ref())?, None).await?.config.and_then(|config| config.volumes).unwrap_or_default())
        };
        let paths = stored.await;
        (owner, paths)
    });
    let read = join_all(reading).await;
    let draw = |held: &mut Volumes| {
        let mounted = read.into_iter().map(|(owner, paths)| {
            let mounts = paths.map_err(Arc::new).map(|paths| {
                let stored = paths.into_iter().map(|path| {
                    let point = MountPoint { owner: owner.clone(), machine: machine.cloned(), copy: None, path: path.clone() };
                    let volume = held.keep(point, || project.container_name(Uuid::new_v4().simple())).volume.clone();
                    Mount { typ: Some(MountType::VOLUME), source: Some(volume), target: Some(path), ..Mount::default() }
                });
                stored.collect()
            });
            (owner, mounts)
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

pub(crate) async fn resolve_images<'read>(
    (docker, platform): (&Docker, &Platform),
    references: impl IntoIterator<Item = &'read Reference>,
    registry: &Client,
    bound: NonZero<usize>,
) -> Result<HashMap<&'read Reference, Result<PinnedImage, RegistryError>>, DeploymentError> {
    let (mut images, missing): (HashMap<_, _>, Vec<_>) = stream::iter(references.into_iter().unique())
        .map(async |reference| {
            if reference.digest().is_some() {
                let pinned = PinnedImage::parse(&reference.whole())?;
                if docker.image(pinned.digest.as_ref(), Some(platform)).await?.is_some() {
                    return Ok(Either::Left((reference, Ok(pinned))));
                }
            }
            Ok::<_, DeploymentError>(Either::Right(reference))
        })
        .buffer_unordered(bound.get())
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .partition_map(core::convert::identity);
    images.extend(registry.resolve_all(missing).await.into_iter().map(|(reference, result)| (reference, result.map(|(image, _)| image))));
    Ok(images)
}

fn log_limits(Logs { max_size: Size(size), max_files }: Logs<Size>) -> HostConfigLogConfig {
    let labels = [Label::Project, Label::Name].map(|label| NAMESPACE.key(label)).join(",");
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", labels)];
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect()) }
}

pub(crate) async fn write_file(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), content: &[u8]) -> Result<(), DockerError> {
    docker.replace_file(&NAMESPACE, container, Upload { path: path.to_owned(), uid, gid, bytes: content.to_vec().into(), .. }).await
}
