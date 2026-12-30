use core::{mem::DropGuard, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::runtime::Handle;

use super::{Container, State, attachment::Attached};
use crate::client::{Docker, within};
use crate::errors::{DockerError, NotReady, combine_failures};
use crate::ownership::{Namespace, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Paused(DropGuard<Halt, fn(Halt)>);

impl Paused {
    pub async fn resume(self) -> Result<BTreeSet<String>, NEVec<DockerError>> {
        let Self(halt) = self;
        let ran = halt.end(&halt.docker).await?;
        drop(DropGuard::dismiss(halt));
        Ok(ran)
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
    async fn end(&self, docker: &Docker) -> Result<BTreeSet<String>, NEVec<DockerError>> {
        let limited = OptionFuture::from(self.waker.as_ref().map(|waker| docker.end_waker(waker))).await.unwrap_or(Ok(false));
        let resuming = self.containers.iter().map(async |(id, started)| match docker.container(id).await? {
            Some(current) if is_paused(&current) && current.started == *started => docker.wake(id).await.map(|was_paused| (!was_paused).then(|| id.clone())),
            Some(_) | None => Ok(Some(id.clone())),
        });
        let (ran, failures): (Vec<_>, Vec<_>) = join_all(resuming).await.into_iter().partition_result();
        let has_passed = limited.as_ref().is_ok_and(|has_passed| *has_passed);
        combine_failures(limited.err().into_iter().chain(failures).collect())?;
        Ok(if has_passed { self.containers.keys().cloned().collect() } else { ran.into_iter().flatten().collect() })
    }

    fn release(self) {
        let (docker, runtime) = (self.docker.clone(), self.runtime.clone());
        docker.release_later(&runtime, async move |docker: Docker| {
            let resumed = self.end(&docker).await;
            resumed.map_or_else(
                |failures| {
                    let containers = self.containers.keys().join(" ");
                    tracing::warn!(error = %Report::new(failures.first()), containers, "containers can stay paused until `docker unpause` wakes them");
                },
                drop,
            );
        });
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn pause(&self, namespace: &Namespace, containers: BTreeSet<String>, limit: Option<Duration>) -> Result<Paused, NEVec<DockerError>> {
        let (docker, namespace) = (self.clone(), namespace.clone());
        let pausing = async move {
            let limit = limit.filter(|_| !containers.is_empty());
            let waker = OptionFuture::from(limit.map(|limit| docker.wake_after(&namespace, &containers, limit))).await.transpose()?;
            let pausing = containers.into_iter().map(async |id| {
                let Some(Container { started, .. }) = docker.container(&id).await?.filter(Container::is_running) else { return Ok(None) };
                match docker.api().pause_container(&id).await {
                    Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => Ok(None),
                    paused => docker.recover_request("pause container", &id, paused, |container| is_paused(container).then_some(())).await.map(|()| Some((id, started))),
                }
            });
            let (paused, refused): (Vec<_>, Vec<_>) = join_all(pausing).await.into_iter().filter_map(Result::transpose).partition_result();
            let halt = Halt { docker: docker.unfenced(), runtime: Handle::current(), containers: paused.into_iter().collect(), waker };
            let paused = Paused(DropGuard::new(halt, Halt::release));
            match NEVec::try_from_vec(refused) {
                None => Ok(paused),
                Some(mut refused) => {
                    refused.extend(paused.resume().await.err().into_iter().flatten());
                    Err(refused)
                }
            }
        };
        self.finishing(Box::pin(pausing)).await
    }

    async fn wake_after(&self, namespace: &Namespace, containers: &BTreeSet<String>, limit: Duration) -> Result<String, DockerError> {
        const WAKE: &str = r#"engine_request() { curl --silent --fail --output /dev/null --unix-socket /var/run/docker.sock "$@"; }
engine_request http://engine/_ping
echo $?
sleep "$1"
shift
for container do engine_request --request POST "http://engine/containers/$container/unpause" & done
wait"#;
        let seconds = format!("{:.3}", limit.as_secs_f64());
        let words = ["sh", "-c", WAKE, "sh", &seconds].into_iter().chain(containers.iter().map(String::as_str)).map(str::to_owned);
        let program = ContainerCreateBody { entrypoint: Some(words.collect()), labels: Some(Project::helper(namespace.clone()).labels()), ..ContainerCreateBody::default() };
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

    async fn end_waker(&self, waker: &str) -> Result<bool, DockerError> {
        let is_waiting = self.container(waker).await?.as_ref().is_some_and(Container::is_running);
        self.remove_by_force(waker).await.map(|()| !is_waiting)
    }

    pub async fn resume(&self, containers: &BTreeSet<String>) -> Result<(), NEVec<DockerError>> {
        let resuming = containers.iter().map(async |id| self.wake(id).await.map(drop));
        combine_failures(join_all(resuming).await.into_iter().filter_map(Result::err).collect())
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
