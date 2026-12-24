use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, EndpointSettings, HostConfig, HostConfigLogConfig, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use futures::future::OptionFuture;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Start, Stop, Supervision};
use zirbana::app::source::ImageDigest;
use zirbana::container::{Container, Lifetime, Logs};
use zirbana::quantities::Size;
use zirbana_docker::containers::files::File;
use zirbana_docker::containers::health::{Check, unchecked};
use zirbana_docker::expiry::Deadline;
use zirbana_docker::images::ImageReference;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Gateway, Host, Label, Project};
use zirbana_registry::PinnedImage;
use zirbana_ssh::forwarding::Forward;

use crate::DeploymentError;
use crate::ownership::NAMESPACE;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn pinned(image: &ImageDigest) -> PinnedImage { PinnedImage::new(&image.reference, image.digest.clone(), None) }

pub fn declared(
    project: &Project,
    container: &Container<Supervision<Start, Restart, NonZero<u16>>>,
    gateway: Gateway,
    image: &ImageReference,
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
    image: &ImageReference,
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
        healthcheck: base.healthcheck.or_else(|| Some(unchecked())),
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
    Ok(ContainerSpec { project: project.clone(), name, identity: id.to_string(), image: image.clone(), body, started: matches!(start, Start::Boot), probe, .. })
}

pub fn expiry(lifetime: Lifetime) -> Result<Option<zirbana_docker::expiry::Lifetime>, DockerError> {
    match lifetime {
        Lifetime::Expiring { time, renew } => zirbana_docker::expiry::Lifetime::new(*time.as_ref(), renew.is_some()).map(Some),
        Lifetime::Ephemeral | Lifetime::Stable => Ok(None),
    }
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
    docker.replace_file(container, File { path, uid, gid, content, .. }).await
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
