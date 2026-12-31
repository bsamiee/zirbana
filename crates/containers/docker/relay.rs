use core::net::SocketAddr;
use core::num::NonZero;
use core::{future::ready, time::Duration};
use std::collections::BTreeMap;
use std::{error::Report, io, sync::Arc};

use backon::Retryable;
use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig};
use bollard::query_parameters::CreateContainerOptions;
use futures::{FutureExt, StreamExt, TryStreamExt, future::BoxFuture};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use russh::keys::{Algorithm, PrivateKey};
use tokio::{io::join, sync::Mutex, task::JoinHandle};
use tokio_util::io::StreamReader;
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;
use zirbana_machine::MachineError;
use zirbana_ssh::{Client, ClientConfig, Endpoint, SshError};
use zirbana_ssh::{forwarding::Forward, host_keys::HostKeys};

use crate::client::{ProjectClient, RESPONSE_LIMIT, joined, repeats};
use crate::containers::attachment::Attached;
use crate::containers::files::{FileOwner, Upload};
use crate::containers::{Container, temporary::IMAGES};
use crate::errors::DockerError;
use crate::networks::aliased;
use crate::ownership::Label;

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
        let network = self.route.client.project.network().name;
        let naming = |names: &mut BTreeMap<String, EndpointSettings>| {
            let aliases = names.entry(network).or_default().aliases.get_or_insert_default();
            aliases.extend((!aliases.iter().any(|known| known == alias)).then(|| alias.to_owned()));
        };
        self.route.take(naming).await
    }

    pub async fn stand_in(&self, container: &str) -> Result<(), DockerError> {
        let client = &self.route.client;
        let current = client.rejoined(container).await?;
        self.route.take(|names| names.extend(aliased(&current))).await?;
        client.drain_and_stop(container, Duration::MAX).await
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
    async fn attach(&self, client: &ProjectClient) -> Result<(), DockerError> {
        let Some(container) = &self.container else { return Ok(()) };
        let Some(current) = client.container(container).await? else { return Ok(()) };
        let names = self.names.iter().map(|(network, EndpointSettings { aliases, network_id, .. })| {
            (network.clone(), EndpointSettings { aliases: aliases.clone(), network_id: network_id.clone(), ..EndpointSettings::default() })
        });
        client.attach_aliases(&current, &names.collect()).await
    }
}

#[derive(Debug)]
struct Route {
    client: ProjectClient,
    port: NonZero<u16>,
    target: SocketAddr,
    answering: Mutex<Answering>,
}

struct Connection {
    container: String,
    forward: Forward,
}

impl Route {
    // --- [NAMES]

    async fn take(&self, naming: impl FnOnce(&mut BTreeMap<String, EndpointSettings>)) -> Result<(), DockerError> {
        let mut answering = self.answering.lock().await;
        naming(&mut answering.names);
        answering.attach(&self.client).await
    }

    async fn publish(&self, container: &str) -> Result<(), DockerError> {
        let mut answering = self.answering.lock().await;
        answering.container = Some(container.to_owned());
        answering.attach(&self.client).await
    }

    async fn give_back(&self, container: &str) -> Result<Container, DockerError> {
        let Self { client, answering, .. } = self;
        let names = answering.lock().await.names.clone();
        let former = client.returning(container).await?;
        let unnamed = names.iter().filter(|_| !former.is_running()).map(|(network, stated)| (network.clone(), EndpointSettings { aliases: None, ..stated.clone() })).collect();
        client.attach_aliases(&former, &unnamed).await?;
        let started = client.launch_or_renew(&former).await?;
        let ready = client.wait_ready_as_recorded(&started).await;
        let current = client.container(&started.id).await?.ok_or_else(|| DockerError::missing(container))?;
        DockerError::cleaned(ready.map(|()| started), client.attach_aliases(&current, &names).await)
    }

    // --- [CONNECTION]

    async fn open(&self) -> Result<Connection, DockerError> {
        const SERVER: [&str; 8] = ["/usr/sbin/sshd", "-i", "-o", "PermitRootLogin=yes", "-o", "AllowTcpForwarding=remote", "-o", "GatewayPorts=yes"];
        let ProjectClient { docker, project, .. } = &self.client;
        let image = docker.acquire(&IMAGES.sshd, None).await?;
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
            let forward = self.connect(key, attached).await.map_err(MachineError::from)?;
            self.publish(&container).await.map(|()| forward)
        };
        let forward = DockerError::undone(connecting.await, self.remove(&container)).await?;
        Ok(Connection { container, forward })
    }

    async fn remove(&self, container: &str) -> Result<(), DockerError> {
        self.answering.lock().await.container = None;
        self.client.unfenced().remove(container).await
    }

    async fn connect(&self, key: PrivateKey, Attached { id, input, output }: Attached) -> Result<Forward, SshError> {
        let options = ClientConfig { host: id.clone().into(), user: "root".into(), auth: key.into(), trust: HostKeys { accept_new: true, .. }, timeout: RESPONSE_LIMIT, .. };
        let received = output.map_err(io::Error::other).try_filter_map(move |frame| {
            ready(Ok(match frame {
                LogOutput::StdErr { message } => {
                    tracing::debug!(id, message = %String::from_utf8_lossy(&message), "the server of a relay reports");
                    None
                }
                frame => Some(frame.into_bytes()),
            }))
        });
        let client = Client::connect_stream(options, join(StreamReader::new(received.boxed()), input)).await?;
        let every_address = Endpoint::Tcp { host: "".into(), port: self.port.get() };
        Ok(client.listen(every_address).await?.forward(self.target.into()))
    }

    fn reopen(&self) -> BoxFuture<'_, Result<Connection, DockerError>> {
        let unopened = move |error: &DockerError, _| tracing::debug!(address = %self.target, error = %Report::new(error), "a relay could not start again yet");
        (move || self.open().boxed()).retry(repeats(Duration::from_secs(10))).notify(unopened).boxed()
    }

    async fn serve(self: Arc<Self>, first: Connection, stop: CancellationToken) -> Result<(), DockerError> {
        let mut serving = first;
        loop {
            let Connection { container, forward } = serving;
            let lost = stop.run_until_cancelled(forward.ended()).await;
            let closed = forward.close().await.map_err(|error| DockerError::from(MachineError::from(error)));
            let ended = DockerError::cleaned(closed, self.remove(&container).await);
            let Some(()) = lost else { break ended };
            tracing::warn!(address = %self.target, error = ended.err().map(|error| Report::new(error).to_string()), "a relay lost its connection and starts again");
            let Some(next) = stop.run_until_cancelled(self.reopen()).await.transpose()? else { break Ok(()) };
            serving = next;
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub async fn relay(&self, port: NonZero<u16>, target: SocketAddr) -> Result<Relay, DockerError> {
        let route = Arc::new(Route { client: self.clone(), port, target, answering: Mutex::default() });
        let stop = CancellationToken::new();
        let first = Box::pin(route.open()).await?;
        let serving = tokio::spawn(Arc::clone(&route).serve(first, stop.clone()));
        Ok(Relay { route, stop: stop.drop_guard(), serving })
    }
}
