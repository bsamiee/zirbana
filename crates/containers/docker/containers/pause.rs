use core::{convert::identity, mem::DropGuard, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;

use super::{Container, State, attachment::Attached, supervision::Outcome, temporary::reached};
use crate::client::{Docker, ProjectClient, hosts::SYSTEM_SOCKET, within};
use crate::errors::DockerError;
use crate::ownership::Project;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Paused {
    docker: Docker,
    halt: DropGuard<Halt, Box<dyn FnOnce(Halt) + Send + Sync>>,
    missed: BTreeSet<String>,
}

impl Paused {
    pub const fn missed(&self) -> &BTreeSet<String> { &self.missed }

    pub async fn resume(self) -> Result<BTreeSet<String>, DockerError> {
        let Self { docker, halt, missed } = self;
        let ran = halt.end(&docker).await?;
        drop(DropGuard::dismiss(halt));
        Ok(&ran | &missed)
    }
}

#[derive(Debug)]
struct Halt {
    containers: BTreeMap<String, Option<Timestamp>>,
    waker: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Limit {
    Ahead,
    Kept,
    Broken,
}

impl Halt {
    async fn end(&self, docker: &Docker) -> Result<BTreeSet<String>, DockerError> {
        let limit = OptionFuture::from(self.waker.as_ref().map(|waker| docker.end_waker(waker))).await.unwrap_or(Ok(Limit::Ahead));
        let (is_woken, has_passed) = (matches!(limit, Ok(Limit::Kept)), matches!(limit, Ok(Limit::Kept | Limit::Broken)));
        let resuming = self.containers.iter().filter(|_| !is_woken).map(async |(id, started)| match docker.container(id).await? {
            Some(current) if is_paused(&current) && current.started == *started => docker.wake(id).await.map(|was_paused| (!was_paused).then(|| id.clone())),
            Some(_) | None => Ok(Some(id.clone())),
        });
        let (ran, failures): (Vec<_>, Vec<_>) = join_all(resuming).await.into_iter().partition_result();
        DockerError::all(limit.err().into_iter().chain(failures))?;
        Ok(if has_passed { self.containers.keys().cloned().collect() } else { ran.into_iter().flatten().collect() })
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
            let left = "containers can stay paused until `docker unpause` wakes them";
            let halt = docker.guard(Halt { containers, waker }, left, async move |docker: Docker, halt: Halt| halt.end(&docker).await.map(drop));
            let paused = Paused { docker: docker.docker.unfenced(), halt, missed };
            match DockerError::all(refused) {
                Ok(()) => Ok(paused),
                Err(refused) => Err(refused.beside(paused.resume().await.err())),
            }
        };
        self.finishing(Box::pin(pausing)).await
    }

    async fn wake_after(&self, containers: &BTreeSet<String>, limit: Duration) -> Result<String, DockerError> {
        const WAKE: &str = r#"engine_request() { curl --silent --fail --output /dev/null --unix-socket "$socket" "$@"; }
wake() {
    engine_request --request POST "http://engine/containers/$1/unpause" ||
        curl --silent --unix-socket "$socket" "http://engine/containers/$1/json" | grep -E '"Paused":false|"No such container' >/dev/null
}
socket=$1 limit=$2
shift 2
engine_request http://engine/_ping
echo $?
sleep "$limit"
for container do wake "$container" & requests="$requests $!"; done
for request in $requests; do wait "$request" || failed=1; done
exit "${failed:-0}""#;
        let seconds = format!("{:.3}", limit.as_secs_f64());
        let words = ["sh", "-c", WAKE, "sh", SYSTEM_SOCKET, &seconds].into_iter().chain(containers.iter().map(String::as_str)).map(str::to_owned);
        let program = ContainerCreateBody { entrypoint: Some(words.collect()), labels: Some(Project::helper(self.project.namespace.clone()).labels()), ..ContainerCreateBody::default() };
        let answered = async |Attached { id, mut output, .. }: Attached| {
            let printed = within(self.response_limit(), &id, output.try_next()).await?.map(|frame| String::from_utf8_lossy(frame.as_ref()).trim().to_owned());
            reached(&id, printed.as_deref())
        };
        self.start_with_engine(CreateContainerOptions::default(), program, answered).await.map(|(id, ())| id)
    }
}

impl Docker {
    async fn can_run(&self, id: &str) -> Result<bool, DockerError> { Ok(self.container(id).await?.as_ref().is_some_and(Container::is_active)) }

    async fn end_waker(&self, waker: &str) -> Result<Limit, DockerError> {
        let is_waiting = self.container(waker).await?.as_ref().is_some_and(Container::is_running);
        self.remove(waker).await?;
        Ok(match self.vanished(waker).await? {
            Outcome::Exited { exit, .. } if exit.is_success() => Limit::Kept,
            _ if is_waiting => Limit::Ahead,
            _ => Limit::Broken,
        })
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
