use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::PathBuf;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, HostConfigLogConfig, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Start, Stop, Supervision};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Container, Lifetime, Logs};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::Check;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::containers::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::expiry::{Deadline, ended_lifetime};
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Gateway, Host, Label, Project};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_registry::{Client, PinnedImage, RegistryError};

use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::network::connectivity::Publications;
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};
use crate::services::containers::ServiceLifetime;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ContainerHost<'run> {
    pub files: &'run crate::host::Host,
    pub docker: &'run Docker,
    pub daemon: &'run Daemon,
    pub declared: &'run [Container<Supervision<Start, Restart, NonZero<u16>>>],
    pub ingress: Option<Routed<'run>>,
    pub private: Option<&'run Publications>,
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
    container: &Container<Supervision<Start, Restart, NonZero<u16>>>,
    gateway: Gateway,
    image: &PinnedImage,
    now: Timestamp,
    (observed, deadlines): (&[ContainerInspectResponse], &BTreeMap<String, Deadline>),
) -> Result<ContainerSpec, DeploymentError> {
    let name = project.container_name(container.id.name());
    let labels = expiry(container.lifetime)?.map(|lifetime| lifetime.labels(&project.namespace, lifetime.deadline(project, &name, observed, deadlines, now)));
    let former = container.options.aliases.iter().filter_map(|former| if let [Segment::Container(former)] = former.segments() { Some(project.container_name(former)) } else { None });
    let replaces = former.max_by_key(|former| observed.iter().any(|held| name_of(held) == Some(former)));
    Ok(ContainerSpec { replaces, ..spec(project, container, ContainerCreateBody { labels, ..ContainerCreateBody::default() }, gateway, image, &nev![format!("{NAMESPACE}.{project}")])? })
}

pub(crate) fn spec<I>(
    project: &Project,
    container: &Container<Supervision<Start, Restart, NonZero<u16>>, (), I>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &PinnedImage,
    networks: &NEVec<String>,
) -> Result<ContainerSpec, DeploymentError> {
    let Container { id, image: _, command, env, lifetime, keep, port: _, logs, on: (), origin: _, options: _ } = container;
    let Supervision { start, restart, attempts, ready, stop: Stop { signal, within: stop } } = keep;
    let name = project.container_name(id.name());
    let probe = match ready {
        None => zirbana_docker::containers::health::Probe::default(),
        Some(Ready::Probe { probe, within }) => zirbana_docker::containers::health::Probe { check: Some(check(probe)), within: (*within).into() },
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
    let (policy, retries) = match (restart, attempts) {
        (Restart::Always, _) => (RestartPolicyNameEnum::UNLESS_STOPPED, 0),
        (Restart::OnFailure, Attempts::Unlimited) => (RestartPolicyNameEnum::ON_FAILURE, 0),
        (Restart::OnFailure, Attempts::Count(starts)) if starts.get() > 1 => (RestartPolicyNameEnum::ON_FAILURE, i64::from(starts.get()) - 1),
        (Restart::OnFailure | Restart::Never, _) => (RestartPolicyNameEnum::NO, 0),
    };
    let endpoint = |network: &String| (network.clone(), EndpointSettings { aliases: Some(vec![id.name().to_string()]), ..EndpointSettings::default() });
    let body = ContainerCreateBody {
        env: (!env.is_empty()).then_some(env),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()).or(base.cmd),
        stop_signal: signal.map(|signal| format!("SIG{signal}")).or(base.stop_signal),
        stop_timeout: base.stop_timeout.or(Some(stop.seconds())),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(networks.iter().map(endpoint).collect()) }),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(policy), maximum_retry_count: Some(retries) }),
            auto_remove: matches!(lifetime, Lifetime::Ephemeral).then_some(true).or(host.auto_remove),
            log_config: Some(log_limits(*logs)),
            network_mode: Some(networks.first().clone()),
            extra_hosts: (!hosts.is_empty()).then_some(hosts),
            ..host
        }),
        ..base
    };
    Ok(ContainerSpec { project: project.clone(), name, identity: id.to_string(), image: image.clone(), body, started: matches!(start, Start::Boot), probe, drain: (*stop).into(), .. })
}

pub fn expiry(lifetime: Lifetime) -> Result<Option<zirbana_docker::expiry::Lifetime>, DockerError> {
    match lifetime {
        Lifetime::Expiring { time, renew } => zirbana_docker::expiry::Lifetime::new(*time.as_ref(), renew).map(Some),
        Lifetime::Ephemeral | Lifetime::Stable => Ok(None),
    }
}

pub(crate) async fn planned(
    project: &Project,
    ContainerHost { files, docker, daemon, declared: containers, ingress, private: _, lifetime }: &ContainerHost<'_>,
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
        let mut row = declared(project, container, daemon.gateway, &images(container.image.as_ref())?, now, (&observed.containers, &deadlines))?;
        let routed = ingress.filter(|routed| routed.containers.contains(&container.id));
        if routed.is_some() || handed.iter().any(|serving| *serving == container.id || container.options.aliases.contains(&serving.into())) {
            row.retention = Retention::KeepRunning;
        }
        if let (Some(address), Some(port)) = (routed.and_then(|routed| routed.origin), container.port) {
            row.body.exposed_ports = Some(vec![ContainerPort::tcp(port).to_string()]);
            row.body.host_config.get_or_insert_default().port_bindings = Some(publish([PublishedPort::tcp(port, address, None)]));
        }
        if let (ServiceLifetime::Session { owner, .. }, Lifetime::Ephemeral) = (lifetime, container.lifetime) {
            row.project = row.project.owned_by(Clone::clone(*owner));
        }
        Ok::<_, DeploymentError>(row)
    };
    let pending = containers.iter().filter(|container| !has_expired(container));
    let (wanted, refused): (Vec<_>, Vec<_>) = pending.map(|container| specified(container).map_err(|error| Box::new((Address::from(&container.id), error)))).partition_result();
    Ok((Plan::new(project, &wanted, parts, observed)?, refused.into_iter().map(|refused| *refused).collect()))
}

fn slot(project: &Project, container: &ContainerInspectResponse) -> Option<Id<{ Kind::Container }>> {
    let labels = labels(container);
    let is_other = labelled(labels, Label::Session).is_some() || [WorkloadLabel::Application, WorkloadLabel::Ingress].into_iter().any(|label| labelled(labels, label).is_some());
    labelled(labels, Label::Name).filter(|_| project.owns(labels) && !is_other)?.parse().ok()
}

pub(crate) async fn resolve_images<'read>(
    (docker, platform): (&Docker, &Platform),
    references: impl IntoIterator<Item = &'read Reference>,
    host: &crate::host::Host,
    bound: NonZero<usize>,
) -> Result<HashMap<&'read Reference, Result<PinnedImage, RegistryError>>, DeploymentError> {
    let registry = Client::new(host.registries(None));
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

pub(crate) fn check(probe: &Probe<NonZero<u16>>) -> Check {
    match probe {
        Probe::Tcp(port) => Check::Tcp(*port),
        Probe::Http(Http { port, path }) => Check::Http { port: *port, path: path.to_string() },
        Probe::Exec(command) => Check::Command(command.clone()),
    }
}

fn log_limits(Logs { max_size: Size(size), max_files }: Logs) -> HostConfigLogConfig {
    let labels = [Label::Project, Label::Name].map(|label| NAMESPACE.key(label)).join(",");
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", labels)];
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect()) }
}

pub(crate) async fn write_file(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), content: &[u8]) -> Result<(), DockerError> {
    docker.replace_file(&NAMESPACE, container, Upload { path: path.to_owned(), uid, gid, bytes: content.to_vec().into(), .. }).await
}
