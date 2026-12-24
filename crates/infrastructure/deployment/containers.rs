use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, HostConfigLogConfig, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use validated::Validated;
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Start, Stop, Supervision};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Container, Lifetime, Logs};
use zirbana::quantities::Size;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::Check;
use zirbana_docker::containers::name_of;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Gateway, Host, Label, Project};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_registry::{Client, PinnedImage};
use zirbana_ssh::forwarding::Forward;

use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::ingress::ContainerScope;
use crate::ownership::NAMESPACE;
use crate::services::containers::ServiceLifetime;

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
    let identity = container.id.to_string();
    let name = project.container_name(container.id.name());
    let labels = expiry(container.lifetime)?
        .map(|lifetime| lifetime.deadline(project, (&name, &identity), observed, deadlines, now).map(|deadline| lifetime.labels(project, &identity, deadline)))
        .transpose()?;
    spec(project, container, ContainerCreateBody { labels, ..ContainerCreateBody::default() }, gateway, image, &nev![format!("{NAMESPACE}.{project}")])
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
    let policy = match restart {
        Restart::Never => RestartPolicyNameEnum::NO,
        Restart::OnFailure => RestartPolicyNameEnum::ON_FAILURE,
        Restart::Always => RestartPolicyNameEnum::UNLESS_STOPPED,
    };
    let retries = match (restart, attempts) {
        (Restart::OnFailure, Attempts::Count(count)) => i64::from(count.get()),
        _ => 0,
    };
    let endpoint = |network: &String| (network.clone(), EndpointSettings { aliases: Some(vec![id.name().to_string()]), ..EndpointSettings::default() });
    let body = ContainerCreateBody {
        env: (!env.is_empty()).then_some(env),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()).or(base.cmd),
        stop_signal: signal.map(|signal| format!("SIG{signal}")).or(base.stop_signal),
        stop_timeout: Some(stop.seconds()),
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
        Lifetime::Expiring { time, renew } => zirbana_docker::expiry::Lifetime::new(*time.as_ref(), renew.is_some()).map(Some),
        Lifetime::Ephemeral | Lifetime::Stable => Ok(None),
    }
}

pub(crate) async fn planned(
    project: &Project,
    (containers, ingress): (&[Container<Supervision<Start, Restart, NonZero<u16>>>], Option<ContainerScope<'_>>),
    parts: &[NEVec<ContainerSpec>],
    observed: &Observation,
    (host, docker, daemon): (&crate::host::Host, &Docker, &Daemon),
    lifetime: ServiceLifetime<'_>,
    (resolved, bound): (Option<&HashMap<Reference, PinnedImage>>, NonZero<usize>),
) -> Result<Plan, DeploymentError> {
    let (machine, home, privilege) = match docker.host() {
        Host::Ssh(connection) => (Machine::from(connection.clone()), EngineHome::System, Privilege::Root),
        _ => (Machine::Local, EngineHome::User(&host.home), Privilege::User),
    };
    let folder = home.path(Location::Directory(Directory::Deadlines));
    let expiring = containers.iter().filter_map(|container| {
        let record = |expiring: zirbana_docker::expiry::Lifetime| (project.container_name(container.id.name()), expiring.record(project, &container.id.to_string(), &folder));
        expiry(container.lifetime).map(|expiring| expiring.map(record)).transpose()
    });
    let expired = expiring.collect::<Result<BTreeMap<_, _>, _>>()?;
    let held = observed.containers.iter().filter(|container| name_of(container).is_some_and(|name| expired.contains_key(name))).filter_map(|container| container.id.as_deref());
    let current = held.map(|id| (home.path(Location::Deadline { id }), id)).collect::<BTreeMap<_, _>>();
    let read = machine.read_all(current.keys().chain(expired.values()).map(PathBuf::as_path), privilege).await?;
    let read = read.into_iter().map(|(file, bytes)| Deadline::decode(&file, &bytes).map(|deadline| (file, deadline))).collect::<Validated<BTreeMap<_, _>, _>>().ok()?;
    let deadlines = current.into_iter().filter_map(|(file, id)| Some((id.to_owned(), read.get(&file)?.clone()))).collect::<BTreeMap<_, _>>();
    let has_expired = |container: &Container<_>| expired.get(&project.container_name(container.id.name())).is_some_and(|file| read.contains_key(file));
    let pending = containers.iter().filter(|container| !has_expired(container)).collect::<Vec<_>>();
    let unresolved = pending.iter().map(|container| &container.image).filter(|_| resolved.is_none());
    let found = resolve_images((docker, &daemon.platform), unresolved, host, bound).await?;
    let protected = observed.containers.iter().filter(|container| ingress.is_some_and(|scope| scope.protects(container)));
    let handed = protected.filter_map(|container| ContainerScope::declared(project, container)).collect::<BTreeSet<_>>();
    let now = Timestamp::now();
    let wanted = pending.into_iter().map(|container| {
        let image = resolved.and_then(|images| images.get(&container.image)).or_else(|| found.get(&container.image)).ok_or_else(|| DockerError::Missing { subject: container.image.whole() })?;
        let mut row = declared(project, container, daemon.gateway, image, now, (&observed.containers, &deadlines))?;
        let routed = ingress.filter(|scope| scope.routed.contains(&container.id));
        if routed.is_some() || handed.contains(&container.id) {
            row.retention = Retention::KeepRunning;
        }
        if let (Some(address), Some(port)) = (routed.and_then(|scope| scope.origin), container.port) {
            let port = format!("{port}/tcp");
            let exposed = row.body.exposed_ports.get_or_insert_default();
            if !exposed.contains(&port) {
                exposed.push(port.clone());
            }
            let binding = PortBinding { host_ip: Some(address.to_string()), host_port: None };
            row.body.host_config.get_or_insert_default().port_bindings.get_or_insert_default().entry(port).or_default().get_or_insert_default().push(binding);
        }
        if let (ServiceLifetime::Session { owner, .. }, Lifetime::Ephemeral) = (lifetime, container.lifetime) {
            row.project = row.project.owned_by(owner.clone());
        }
        Ok::<_, DeploymentError>(row)
    });
    Ok(Plan::new(project, &wanted.collect::<Result<Vec<_>, _>>()?, parts, observed)?)
}

pub(crate) async fn resolve_images<'read>(
    (docker, platform): (&Docker, &Platform),
    references: impl IntoIterator<Item = &'read Reference>,
    host: &crate::host::Host,
    bound: NonZero<usize>,
) -> Result<HashMap<&'read Reference, PinnedImage>, DeploymentError> {
    let registry = Client::new(host.registries(None))?;
    let (mut images, missing): (HashMap<_, _>, Vec<_>) = stream::iter(references.into_iter().unique())
        .map(async |reference| {
            if reference.digest().is_some() {
                let pinned = PinnedImage::parse(&reference.whole())?;
                if docker.image(&pinned.reference, Some(platform)).await?.is_some_and(|image| image.has_digest(&pinned.digest)) {
                    return Ok(Either::Left((reference, pinned.with_credentials(registry.credentials()).await?)));
                }
            }
            Ok::<_, DeploymentError>(Either::Right(reference))
        })
        .buffer_unordered(bound.get())
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .partition_map(core::convert::identity);
    let (resolved, failures): (Vec<_>, Vec<_>) =
        registry.inspect_all(missing).await.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).partition_map(|(reference, result)| match result {
            Ok(found) => Either::Left((reference, found.image)),
            Err(error) => Either::Right(error),
        });
    images.extend(resolved);
    NEVec::try_from_vec(failures).map_or(Ok(images), |errors| Err(errors.into()))
}

fn check(probe: &Probe<NonZero<u16>>) -> Check {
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

pub(crate) async fn read_file(docker: &Docker, container: &str, path: &str) -> Result<Option<Vec<u8>>, DockerError> { docker.read_file(container, path, 16 * 1024 * 1024).await }

pub(crate) async fn write_file(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), content: &[u8]) -> Result<(), DockerError> {
    docker.replace_file(container, Upload { path: path.to_owned(), uid, gid, bytes: content.to_vec().into(), .. }).await
}

pub(crate) async fn with_loopback<T, E>(docker: &Docker, port: NonZero<u16>, run: impl AsyncFnOnce(NonZero<u16>) -> Result<T, E>) -> Result<T, E>
where E: From<DockerError> {
    let forward = match docker.host() {
        Host::Ssh(connection) => Some(connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())).into()).await.map_err(DockerError::from)?),
        _ => None,
    };
    let result = run(forward.as_ref().map_or(port, Forward::port)).await;
    let closed = OptionFuture::from(forward.map(Forward::close)).await.transpose().map_err(DockerError::from);
    match (result, closed) {
        (result, Ok(_)) => result,
        (Ok(_), Err(error)) => Err(error.into()),
        (Err(error), Err(close)) => {
            tracing::warn!(%close, "could not close the forwarded port");
            Err(error)
        }
    }
}
