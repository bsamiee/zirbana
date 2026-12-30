use core::net::SocketAddr;
use core::num::NonZero;
use core::{pin::pin, time::Duration};
use std::collections::BTreeMap;
use std::{error::Report, io, sync::Arc};

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig};
use bollard::query_parameters::CreateContainerOptions;
use futures::{FutureExt, StreamExt};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use russh::keys::{Algorithm, PrivateKey};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;
use zirbana_ssh::{ClientConfig, Endpoint, SshError};
use zirbana_ssh::{forwarding::Forward, host_keys::HostKeys};

use crate::client::{Docker, joined, pauses};
use crate::containers::attachment::Attached;
use crate::containers::files::{FileOwner, Upload};
use crate::containers::{Container, exec::Limits, temporary::IMAGES};
use crate::errors::{ConnectionError, DockerError};
use crate::networks::aliased;
use crate::ownership::{Label, Namespace, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Relay {
    route: Arc<Route>,
    stop: DropGuard,
    serving: JoinHandle<Result<(), DockerError>>,
}

impl Relay {
    pub async fn answer_to(&self, alias: &str) -> Result<(), DockerError> {
        let network = self.route.project.network().name;
        let naming = |names: &mut BTreeMap<String, EndpointSettings>| {
            let aliases = names.entry(network).or_default().aliases.get_or_insert_default();
            aliases.extend((!aliases.iter().any(|known| known == alias)).then(|| alias.to_owned()));
        };
        self.route.take(naming).await
    }

    pub async fn stand_in(&self, container: &str) -> Result<(), DockerError> {
        let Route { docker, project, .. } = &*self.route;
        let current = docker.rejoined(&project.namespace, container).await?.ok_or_else(|| DockerError::missing(container))?;
        self.route.take(|names| names.extend(aliased(&current))).await?;
        docker.drain_and_stop(project, container, Duration::MAX).await
    }

    pub async fn step_back(self, container: &str) -> Result<Container, DockerError> {
        let returned = Box::pin(self.route.give_back(container)).await;
        DockerError::cleaned(returned, self.close().await)
    }

    pub async fn close(self) -> Result<(), DockerError> {
        drop(self.stop);
        joined(self.serving.await)?
    }
}

#[derive(Debug, Default)]
struct Answering {
    names: BTreeMap<String, EndpointSettings>,
    container: Option<String>,
}

impl Answering {
    async fn attach(&self, docker: &Docker, namespace: &Namespace) -> Result<(), DockerError> {
        let Some(container) = &self.container else { return Ok(()) };
        let Some(current) = docker.container(container).await? else { return Ok(()) };
        let names = self.names.iter().map(|(network, EndpointSettings { aliases, network_id, .. })| {
            (network.clone(), EndpointSettings { aliases: aliases.clone(), network_id: network_id.clone(), ..EndpointSettings::default() })
        });
        docker.attach_aliases(namespace, &current, &names.collect()).await
    }
}

#[derive(Debug)]
struct Route {
    docker: Docker,
    project: Project,
    port: NonZero<u16>,
    target: SocketAddr,
    answering: Mutex<Answering>,
}

struct Connection {
    container: String,
    forward: Forward<Endpoint>,
}

impl Route {
    // --- [NAMES]

    async fn take(&self, naming: impl FnOnce(&mut BTreeMap<String, EndpointSettings>)) -> Result<(), DockerError> {
        let mut answering = self.answering.lock().await;
        naming(&mut answering.names);
        answering.attach(&self.docker, &self.project.namespace).await
    }

    async fn publish(&self, container: &str) -> Result<(), DockerError> {
        let mut answering = self.answering.lock().await;
        answering.container = Some(container.to_owned());
        answering.attach(&self.docker, &self.project.namespace).await
    }

    async fn give_back(&self, container: &str) -> Result<Container, DockerError> {
        let Self { docker, project, answering, .. } = self;
        let names = answering.lock().await.names.clone();
        let former = docker.returning(project, container).await?;
        docker.release_addresses(&project.namespace, &former, &names).await?;
        let started = docker.launch_or_renew(project, &former, &former.name).await?;
        let ready = docker.wait_ready_as_recorded(project, &started).await;
        let current = docker.container(&started.id).await?.ok_or_else(|| DockerError::missing(container))?;
        DockerError::cleaned(ready.map(|()| started), docker.attach_aliases(&project.namespace, &current, &names).await)
    }

    // --- [CONNECTION]

    async fn open(&self, stop: &CancellationToken) -> Result<Option<Connection>, DockerError> {
        const SERVER: [&str; 8] = ["/usr/sbin/sshd", "-i", "-o", "PermitRootLogin=yes", "-o", "AllowTcpForwarding=remote", "-o", "GatewayPorts=yes"];
        let Self { docker, project, .. } = self;
        let Some(image) = stop.run_until_cancelled(docker.acquire(&IMAGES.sshd, None)).await.transpose()? else { return Ok(None) };
        let key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).map_err(io::Error::other)?;
        let authorized = Upload { path: "/root/.ssh/authorized_keys".to_owned(), owner: FileOwner::Ids(0, 0), bytes: key.public_key().to_openssh().map_err(io::Error::other)?.into_bytes().into(), .. };
        let (name, network) = (project.container_name(format_args!("relay.{}", Uuid::new_v4().simple())), project.network().name);
        let labels = project.labels().into_iter().chain([(project.namespace.key(Label::Invocation), name.clone())]);
        let body = ContainerCreateBody {
            image: Some(image.id.to_string()),
            entrypoint: Some(SERVER.map(str::to_owned).into()),
            cmd: Some(Vec::new()),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { network_mode: Some(network), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let attached = docker.start_attached(CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() }, body, vec![authorized]).await?;
        let container = attached.id.clone();
        let connecting = async {
            let forward = self.connect(key, attached).await.map_err(ConnectionError::from)?;
            self.publish(&container).await?;
            Ok::<_, DockerError>(forward)
        };
        match stop.run_until_cancelled(connecting).await.transpose() {
            Ok(Some(forward)) => Ok(Some(Connection { container, forward })),
            unconnected => DockerError::cleaned(unconnected.map(|_| None), self.remove(&container).await),
        }
    }

    async fn remove(&self, container: &str) -> Result<(), DockerError> {
        self.answering.lock().await.container = None;
        self.docker.unfenced().remove_by_force(container).await
    }

    async fn connect(&self, key: PrivateKey, attached: Attached) -> Result<Forward<Endpoint>, SshError> {
        let options = ClientConfig { host: attached.id.clone().into(), user: "root".into(), auth: key.into(), trust: HostKeys::default().or_first_use(), timeout: Limits { .. }.within, .. };
        let connection = zirbana_ssh::Connection::open(options, attached.into_stream()).await?;
        let every_address = Endpoint::Tcp { host: "".into(), port: self.port.get() };
        Ok(connection.listen(every_address).await?.forward(self.target.into()))
    }

    async fn reopen(&self, stop: &CancellationToken) -> Result<Option<Connection>, DockerError> {
        let mut retry = pin!(pauses(Duration::from_secs(10)));
        loop {
            match self.open(stop).boxed().await {
                Err(error) if !stop.is_cancelled() => tracing::debug!(address = %self.target, error = %Report::new(error), "a relay could not start again yet"),
                opened => break opened,
            }
            stop.run_until_cancelled(retry.next()).await;
        }
    }

    async fn serve(self: Arc<Self>, first: Option<Connection>, stop: CancellationToken) -> Result<(), DockerError> {
        let mut serving = first;
        while let Some(Connection { container, forward }) = serving {
            let lost = stop.run_until_cancelled(forward.ended()).await;
            let closed = forward.close().await.map_err(|error| DockerError::from(ConnectionError::from(error)));
            let ended = DockerError::cleaned(closed, self.remove(&container).await);
            let Some(()) = lost else { return ended };
            tracing::warn!(address = %self.target, error = ended.err().map(|error| Report::new(error).to_string()), "a relay lost its connection and starts again");
            serving = self.reopen(&stop).await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn relay(&self, project: &Project, port: NonZero<u16>, target: SocketAddr) -> Result<Relay, DockerError> {
        let route = Arc::new(Route { docker: self.clone(), project: project.clone(), port, target, answering: Mutex::default() });
        let stop = CancellationToken::new();
        let first = Box::pin(route.open(&stop)).await?;
        let serving = tokio::spawn(Arc::clone(&route).serve(first, stop.clone()));
        Ok(Relay { route, stop: stop.drop_guard(), serving })
    }
}
