use core::{convert::identity, mem::DropGuard, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use tokio::runtime::Handle;

use super::{Container, State, attachment::Attached};
use crate::client::{Docker, ProjectClient, within};
use crate::errors::{DockerError, NotReady};
use crate::ownership::Project;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Paused {
    halt: DropGuard<Halt, fn(Halt)>,
    missed: BTreeSet<String>,
}

impl Paused {
    pub const fn missed(&self) -> &BTreeSet<String> { &self.missed }

    pub async fn resume(self) -> Result<BTreeSet<String>, DockerError> {
        let Self { halt, missed } = self;
        let ran = halt.end(&halt.docker).await?;
        drop(DropGuard::dismiss(halt));
        Ok(&ran | &missed)
    }
}

#[derive(Debug)]
struct Halt {
    docker: Docker,
    runtime: Handle,
    containers: BTreeMap<String, Option<Timestamp>>,
    waker: Option<String>,
}

impl Halt {
    async fn end(&self, docker: &Docker) -> Result<BTreeSet<String>, DockerError> {
        let limited = OptionFuture::from(self.waker.as_ref().map(|waker| docker.end_waker(waker))).await.unwrap_or(Ok(false));
        let resuming = self.containers.iter().map(async |(id, started)| match docker.container(id).await? {
            Some(current) if is_paused(&current) && current.started == *started => docker.wake(id).await.map(|was_paused| (!was_paused).then(|| id.clone())),
            Some(_) | None => Ok(Some(id.clone())),
        });
        let (ran, failures): (Vec<_>, Vec<_>) = join_all(resuming).await.into_iter().partition_result();
        let has_passed = limited.as_ref().is_ok_and(|has_passed| *has_passed);
        DockerError::all(limited.err().into_iter().chain(failures))?;
        Ok(if has_passed { self.containers.keys().cloned().collect() } else { ran.into_iter().flatten().collect() })
    }

    fn release(self) {
        let (docker, runtime) = (self.docker.clone(), self.runtime.clone());
        docker.release_later(&runtime, async move |docker: Docker| {
            let resumed = self.end(&docker).await;
            resumed.map_or_else(
                |failure| {
                    let containers = self.containers.keys().join(" ");
                    tracing::warn!(error = %Report::new(failure), containers, "containers can stay paused until `docker unpause` wakes them");
                },
                drop,
            );
        });
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub async fn pause(&self, containers: BTreeSet<String>, limit: Option<Duration>) -> Result<Paused, DockerError> {
        let docker = self.clone();
        let pausing = async move {
            let limit = limit.filter(|_| !containers.is_empty());
            let waker = OptionFuture::from(limit.map(|limit| docker.wake_after(&containers, limit))).await.transpose()?;
            let pausing = containers.into_iter().map(async |id| {
                let Some(Container { started, .. }) = docker.container(&id).await?.filter(Container::is_running) else {
                    return Ok(docker.can_run(&id).await?.then_some(Either::Right(id)));
                };
                match docker.api().pause_container(&id).await {
                    Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => Ok(docker.can_run(&id).await?.then_some(Either::Right(id))),
                    paused => docker.recover_request("pause container", &id, paused, |container| is_paused(container).then_some(())).await.map(|()| Some(Either::Left((id, started)))),
                }
            });
            let (found, refused): (Vec<_>, Vec<_>) = join_all(pausing).await.into_iter().filter_map(Result::transpose).partition_result();
            let (containers, missed) = found.into_iter().partition_map(identity);
            let halt = Halt { docker: docker.docker.unfenced(), runtime: Handle::current(), containers, waker };
            let paused = Paused { halt: DropGuard::new(halt, Halt::release), missed };
            match DockerError::all(refused) {
                Ok(()) => Ok(paused),
                Err(refused) => Err(refused.beside(paused.resume().await.err())),
            }
        };
        self.finishing(Box::pin(pausing)).await
    }

    async fn wake_after(&self, containers: &BTreeSet<String>, limit: Duration) -> Result<String, DockerError> {
        const WAKE: &str = r#"engine_request() { curl --silent --fail --output /dev/null --unix-socket /var/run/docker.sock "$@"; }
engine_request http://engine/_ping
echo $?
sleep "$1"
shift
for container do engine_request --request POST "http://engine/containers/$container/unpause" & done
wait"#;
        let seconds = format!("{:.3}", limit.as_secs_f64());
        let words = ["sh", "-c", WAKE, "sh", &seconds].into_iter().chain(containers.iter().map(String::as_str)).map(str::to_owned);
        let program = ContainerCreateBody { entrypoint: Some(words.collect()), labels: Some(Project::helper(self.project.namespace.clone()).labels()), ..ContainerCreateBody::default() };
        let answered = async |Attached { id, mut output, .. }: Attached| {
            let printed = within(self.response_limit(), &id, output.try_next()).await?.map(|frame| String::from_utf8_lossy(frame.as_ref()).trim().to_owned());
            let reason = match printed.as_deref().map(str::parse::<u32>) {
                Some(Ok(0)) => return Ok(()),
                Some(Ok(status)) => NotReady::Failed { command: "curl".to_owned(), status, output: None },
                Some(Err(_)) | None => NotReady::Exited { exit: None, output: printed },
            };
            Err(DockerError::NotReady { name: id, reason })
        };
        self.start_with_engine(CreateContainerOptions::default(), program, answered).await.map(|(id, ())| id)
    }
}

impl Docker {
    async fn can_run(&self, id: &str) -> Result<bool, DockerError> { Ok(self.container(id).await?.as_ref().is_some_and(Container::is_active)) }

    async fn end_waker(&self, waker: &str) -> Result<bool, DockerError> {
        let is_waiting = self.container(waker).await?.as_ref().is_some_and(Container::is_running);
        self.remove_by_force(waker).await.map(|()| !is_waiting)
    }

    pub async fn resume(&self, containers: &BTreeSet<String>) -> Result<(), DockerError> {
        let resuming = containers.iter().map(async |id| self.wake(id).await.map(drop));
        DockerError::all(join_all(resuming).await.into_iter().filter_map(Result::err))
    }

    async fn wake(&self, id: &str) -> Result<bool, DockerError> {
        match self.api().unpause_container(id).await {
            Ok(()) => Ok(true),
            Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(false),
            refused => self.recover_request("resume container", id, refused, |container| (!is_paused(container)).then_some(())).await.map(|()| false),
        }
    }
}

const fn is_paused(container: &Container) -> bool { matches!(container.state, State::Paused) }
