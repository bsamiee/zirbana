use core::pin::{Pin, pin};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::{error::Report, io};

use bollard::container::{AttachContainerResults, LogOutput};
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, Network};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions, ListNetworksOptions};
use futures::{Stream, StreamExt, future};
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, Lines};
use tokio::time::sleep;
use tokio_util::{io::StreamReader, task::AbortOnDropHandle};
use validated::Validated;
use zirbana_registry::sha256;

use crate::client::{Docker, filters, joined, pauses, run_bounded, within};
use crate::containers::{Container, attachment::Attached, summary_id};
use crate::errors::{DockerError, NotReady, combine_failures};
use crate::ownership::{Conflict, ConflictOwner, Label, Namespace, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'scope> {
    pub namespace: &'scope Namespace,
    pub home: &'scope str,
    pub engine: &'scope str,
    pub session: Option<&'scope str>,
}

impl Scope<'_> {
    fn labels(&self) -> impl Iterator<Item = (Label, &str)> {
        [(Label::Home, Some(self.home)), (Label::Engine, Some(self.engine)), (Label::Session, self.session)].into_iter().filter_map(|(label, value)| Some((label, value?)))
    }

    fn dependents_first(&self) -> [HashMap<String, Vec<String>>; 2] {
        let stated = self.labels().map(|(label, value)| format!("{}={value}", self.namespace.key(label)));
        let every = stated.chain([self.namespace.key(Label::Session)]).collect::<Vec<_>>();
        let managed = every.iter().cloned().chain([self.namespace.key(Label::Manager)]).collect();
        [managed, every].map(|labels| filters("label", labels))
    }

    fn reaper_name(&self) -> Result<String, DockerError> {
        let [_, every] = self.dependents_first();
        Ok(format!("{}.reaper.{}", self.namespace, sha256(&serde_json::to_vec(&every)?).digest()))
    }
}

#[derive(Debug)]
#[must_use]
pub struct Reaper {
    heartbeat: AbortOnDropHandle<Result<!, DockerError>>,
    loss: Option<DockerError>,
}

impl Reaper {
    pub async fn lost(&mut self) -> &DockerError {
        match &mut self.loss {
            Some(loss) => loss,
            unknown => {
                let Err(loss) = joined((&mut self.heartbeat).await).flatten();
                unknown.insert(loss)
            }
        }
    }
}

struct Heartbeat {
    docker: Docker,
    container: String,
    interval: Duration,
}

impl Heartbeat {
    async fn keep(self, mut connection: Connection) -> Result<!, DockerError> {
        loop {
            sleep(self.interval).await;
            connection = match within(self.interval, &self.container, connection.renew()).await {
                Err(failure) if failure.is_disconnected() => {
                    tracing::debug!(error = %Report::new(failure), "lost the connection to a reaper, connecting again");
                    self.reconnect().await?
                }
                renewed => renewed?,
            };
        }
    }

    async fn reconnect(&self) -> Result<Connection, DockerError> {
        let mut retry = pin!(pauses(self.interval));
        loop {
            let connecting = async {
                self.docker.container(&self.container).await?.filter(Container::is_active).ok_or_else(|| DockerError::missing(&self.container))?;
                let AttachContainerResults { input, output } = self.docker.attach(&self.container, AttachContainerOptions { stdin: true, ..AttachContainerOptions::default() }).await?;
                Connection::new(input, output).renew().await
            };
            match within(self.interval, &self.container, connecting).await {
                Err(failure) if failure.is_disconnected() => tracing::debug!(error = %Report::new(failure), "could not connect to a reaper again yet"),
                connected => break connected,
            }
            retry.next().await;
        }
    }
}

struct Connection {
    input: Pin<Box<dyn AsyncWrite + Send>>,
    answers: Lines<Pin<Box<dyn AsyncBufRead + Send>>>,
}

impl Connection {
    fn new(input: Pin<Box<dyn AsyncWrite + Send>>, output: impl Stream<Item = Result<LogOutput, Error>> + Send + 'static) -> Self {
        let frames = output.map(|frame| frame.map(LogOutput::into_bytes).map_err(io::Error::other));
        let answers: Pin<Box<dyn AsyncBufRead + Send>> = Box::pin(StreamReader::new(frames));
        Self { input, answers: answers.lines() }
    }

    async fn send(&mut self, line: &str) -> Result<Option<u32>, DockerError> {
        self.input.write_all(format!("{line}\n").as_bytes()).await?;
        self.input.flush().await?;
        let answer = self.answers.next_line().await?;
        answer.map(|status| status.parse()).transpose().map_err(|source| DockerError::malformed("answer of a reaper", source))
    }

    async fn register(mut self, name: &str, filters: [HashMap<String, Vec<String>>; 2]) -> Result<Self, DockerError> {
        for filter in filters {
            let reason = match self.send(&serde_json::to_string(&filter)?).await? {
                Some(0) => continue,
                Some(status) => NotReady::Failed { command: "curl".to_owned(), status, output: None },
                None => NotReady::Exited { exit: None, output: None },
            };
            return Err(DockerError::NotReady { name: name.to_owned(), reason });
        }
        Ok(self)
    }

    async fn renew(mut self) -> Result<Self, DockerError> {
        match self.send("").await? {
            Some(0) => Ok(self),
            Some(_) => Err(DockerError::OwnerTimeout),
            None => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REAPER]

impl Docker {
    pub async fn reaper(&self, scope: Scope<'_>, reconnection_timeout: Duration) -> Result<Reaper, DockerError> {
        let (name, reconnection_timeout) = (scope.reaper_name()?, reconnection_timeout.max(Duration::from_secs(1)));
        let labels = scope.namespace.keyed(Scope { session: scope.session.or(Some(&name)), ..scope }.labels()).collect();
        let program = ContainerCreateBody {
            entrypoint: Some(["sh", "-c", include_str!("reaper.sh")].map(str::to_owned).into()),
            env: Some(vec![format!("RECONNECTION_TIMEOUT={:.3}", reconnection_timeout.as_secs_f64())]),
            labels: Some(labels),
            ..ContainerCreateBody::default()
        };
        let registered = |Attached { input, output, .. }: Attached| Connection::new(input, output).register(&name, scope.dependents_first());
        let options = CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() };
        let (container, connection) = self.start_with_engine(options, program, registered).await?;
        let heartbeat = Heartbeat { docker: self.unfenced(), container, interval: reconnection_timeout / 5 };
        Ok(Reaper { heartbeat: AbortOnDropHandle::new(tokio::spawn(heartbeat.keep(connection))), loss: None })
    }
}

// --- [SCOPES]

impl Docker {
    async fn networks(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<Network>, DockerError> { Ok(self.api().list_networks(Some(ListNetworksOptions { filters: Some(filters) })).await?) }

    pub async fn engines(&self, namespace: &Namespace, home: &str) -> Result<BTreeSet<String>, NEVec<DockerError>> {
        let held = filters("label", vec![format!("{}={home}", namespace.key(Label::Home)), namespace.key(Label::Engine), namespace.key(Label::Session)]);
        let (containers, networks, volumes) = future::join3(self.containers(held.clone()), self.networks(held.clone()), self.volumes(held)).await;
        let listed = Validated::from(containers).map3(Validated::from(networks), Validated::from(volumes), |containers, networks, volumes| {
            let labels =
                containers.iter().map(|container| container.labels.as_ref()).chain(networks.iter().map(|network| network.labels.as_ref())).chain(volumes.iter().map(|volume| Some(&volume.labels)));
            labels.filter_map(|labels| namespace.value(labels, Label::Engine)).map(str::to_owned).collect()
        });
        listed.ok()
    }

    pub async fn remove_scope(&self, scope: Scope<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let name = scope.reaper_name()?;
        if let Some(reaper) = self.container(&name).await?
            && scope.labels().all(|(label, value)| scope.namespace.value(reaper.labels(), label) == Some(value))
            && scope.namespace.value(reaper.labels(), Label::Session) == Some(scope.session.unwrap_or(&name))
        {
            self.stop_and_remove(&reaper.id).await?;
        }
        let [managed, every] = scope.dependents_first();
        self.remove_containers(managed, bound).await.unwrap_or_else(|failures| {
            tracing::warn!(error = %Report::new(failures.first()), "a dependent container did not end first, so it ends with the others");
        });
        let containers = self.remove_containers(every.clone(), bound).await;
        let (networks, volumes) = future::join(self.remove_networks(every.clone(), bound), self.remove_volumes(every, bound)).await;
        combine_failures([containers, networks, volumes].into_iter().filter_map(Result::err).flatten().collect())
    }

    async fn remove_containers(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let listed = self.containers(filter).await?;
        run_bounded(listed.iter().map(async |held| self.stop_and_remove(summary_id(held)?).await).collect(), bound).await.map(drop)
    }

    async fn remove_networks(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let listed = self.networks(filter).await?;
        let named = listed.iter().filter_map(|held| held.name.as_deref().zip(held.id.as_deref()));
        run_bounded(named.map(async |(name, id)| unless_used(name, self.remove_network(name, id).await)).collect(), bound).await.map(drop)
    }

    async fn remove_volumes(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let listed = self.volumes(filter).await?;
        run_bounded(listed.iter().map(async |held| unless_used(&held.name, self.remove_observed_volume(held).await)).collect(), bound).await.map(drop)
    }
}

fn unless_used(name: &str, removed: Result<(), DockerError>) -> Result<(), DockerError> {
    match removed {
        Err(used) if matches!(used, DockerError::Conflict(_)) || used.status() == Some(409) => {
            tracing::warn!(name, used = %Report::new(used), "a network or volume of an ended scope stays while other containers use it");
            Ok(())
        }
        removed => removed,
    }
}

// --- [PROJECTS]

impl Docker {
    pub async fn remove_owned(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        match self.container(id).await? {
            None => Ok(()),
            Some(container) if is_durable(project, container.labels()) => self.stop_and_remove(&container.id).await,
            Some(foreign) => Err(Conflict { name: id.to_owned(), owner: ConflictOwner::Container(Some(foreign.id)) }.into()),
        }
    }

    pub async fn remove_owned_network(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        match self.network(id).await? {
            None => Ok(()),
            Some(held) if is_durable(project, held.labels.as_ref()) => self.remove_network(held.name.as_deref().unwrap_or(id), held.id.as_deref().ok_or_else(|| DockerError::missing(id))?).await,
            Some(held) => Err(Conflict { name: id.to_owned(), owner: ConflictOwner::Network(held.id) }.into()),
        }
    }

    pub async fn remove_each(&self, project: &Project, ids: impl IntoIterator<Item = &str>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        run_bounded(ids.into_iter().map(|id| self.remove_owned(project, id)).collect(), bound).await.map(drop)
    }
}

fn is_durable(project: &Project, labels: Option<&HashMap<String, String>>) -> bool { project.owner.is_none() && project.matches(labels) }
