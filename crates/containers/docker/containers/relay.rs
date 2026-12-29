use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use core::{future::ready, pin::pin};
use std::collections::BTreeMap;
use std::{error::Report, io, sync::Arc};

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig};
use bollard::query_parameters::CreateContainerOptions;
use futures::{StreamExt, TryStreamExt};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use russh::keys::{Algorithm, PrivateKey};
use tokio::{io::join, sync::Mutex, task::JoinHandle};
use tokio_util::io::StreamReader;
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;
use zirbana_ssh::forwarding::{Forward, Target};
use zirbana_ssh::host_keys::Trust;
use zirbana_ssh::{Client, ClientConfig, SshError};

use crate::client::{Docker, joined, pauses};
use crate::containers::exec::{Attached, Limits};
use crate::containers::temporary::IMAGES;
use crate::errors::{ConnectionError, DockerError};
use crate::networks::aliased;
use crate::projects::{Label, Project};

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
            aliases.extend((!aliases.iter().any(|held| held == alias)).then(|| alias.to_owned()));
        };
        self.route.take(naming).await
    }

    pub async fn stand_in(&self, container: &str) -> Result<(), DockerError> {
        let Route { docker, project, .. } = &*self.route;
        let held = docker.container(container).await?.ok_or_else(|| DockerError::missing(container))?;
        self.route.take(|names| names.extend(aliased(&held))).await?;
        docker.drain_and_stop(project, container).await
    }

    pub async fn step_back(self, container: &str) -> Result<(), DockerError> {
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
    async fn attach(&self, docker: &Docker) -> Result<(), DockerError> {
        let Some(container) = &self.container else { return Ok(()) };
        let Some(held) = docker.container(container).await? else { return Ok(()) };
        let names = self.names.iter().map(|(network, EndpointSettings { aliases, network_id, .. })| {
            (network.clone(), EndpointSettings { aliases: aliases.clone(), network_id: network_id.clone(), ..EndpointSettings::default() })
        });
        docker.attach_aliases(&held, &names.collect()).await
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
    forward: Forward<Target>,
}

impl Route {
    // --- [NAMES]

    async fn take(&self, naming: impl FnOnce(&mut BTreeMap<String, EndpointSettings>)) -> Result<(), DockerError> {
        let mut answering = self.answering.lock().await;
        naming(&mut answering.names);
        answering.attach(&self.docker).await
    }

    async fn publish(&self, container: &str) -> Result<(), DockerError> {
        let mut answering = self.answering.lock().await;
        answering.container = Some(container.to_owned());
        answering.attach(&self.docker).await
    }

    async fn give_back(&self, container: &str) -> Result<(), DockerError> {
        let Self { docker, project, answering, .. } = self;
        let names = answering.lock().await.names.clone();
        let current = async || docker.container(container).await?.ok_or_else(|| DockerError::missing(container));
        docker.release_addresses(&current().await?, &names).await?;
        docker.launch(container).await?;
        let ready = docker.wait_ready_as_recorded(project, &current().await?).await;
        DockerError::cleaned(ready, docker.attach_aliases(&current().await?, &names).await)
    }

    // --- [CONNECTION]

    async fn open(&self, stop: &CancellationToken) -> Result<Option<Connection>, DockerError> {
        let Self { docker, project, .. } = self;
        let Some(image) = stop.run_until_cancelled(docker.acquire(&IMAGES.sshd, None)).await.transpose()? else { return Ok(None) };
        let key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).map_err(io::Error::other)?;
        let authorized = key.public_key().to_openssh().map_err(io::Error::other)?;
        let (name, network) = (project.container_name(format_args!("relay.{}", Uuid::new_v4().simple())), project.network().name);
        let labels = project.labels().into_iter().chain([(project.namespace.key(Label::Invocation), name.clone())]);
        let body = ContainerCreateBody {
            image: Some(image.id.to_string()),
            entrypoint: Some(["sh", "-ec", include_str!("relay.sh"), "sh", &authorized].map(str::to_owned).into()),
            cmd: Some(Vec::new()),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { network_mode: Some(network), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let attached = docker.start_attached(CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() }, body).await?;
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
        self.docker.unfenced().remove_with(container, true).await
    }

    async fn connect(&self, key: PrivateKey, Attached { id, input, output }: Attached) -> Result<Forward<Target>, SshError> {
        let received = output.map_err(io::Error::other).try_filter_map(|frame| {
            ready(Ok(match frame {
                LogOutput::StdErr { message } => {
                    tracing::debug!(message = %String::from_utf8_lossy(&message), "a relay reports");
                    None
                }
                frame => Some(frame.into_bytes()),
            }))
        });
        let options = ClientConfig { host: id.into(), user: "root".into(), auth: key.into(), trust: Trust::Created, timeout: Limits { .. }.within, .. };
        let client = Client::open_stream(options, join(StreamReader::new(received.boxed()), input)).await?;
        let every_address = Target::Tcp { host: "".into(), port: self.port.get() };
        client.forward_remote(every_address, Some(self.target.into())).await
    }

    async fn reopen(&self, stop: &CancellationToken) -> Result<Option<Connection>, DockerError> {
        let mut retry = pin!(pauses(Duration::from_secs(10)));
        loop {
            match Box::pin(self.open(stop)).await {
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
