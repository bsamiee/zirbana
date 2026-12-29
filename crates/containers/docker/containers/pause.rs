use std::collections::BTreeSet;
use std::error::Report;

use bollard::errors::Error;
use bollard::models::ContainerInspectResponse;
use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::runtime::Handle;

use crate::client::Docker;
use crate::errors::{DockerError, combine_failures};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Paused {
    docker: Docker,
    runtime: Handle,
    containers: BTreeSet<String>,
}

impl Paused {
    pub async fn resume(mut self) -> Result<(), NEVec<DockerError>> { self.docker.resume(&self.containers).await.inspect(|()| self.containers.clear()) }
}

impl Drop for Paused {
    fn drop(&mut self) {
        let (docker, containers) = (self.docker.clone(), core::mem::take(&mut self.containers));
        self.docker.release_later(&self.runtime, async move {
            let resumed = docker.resume(&containers).await;
            resumed.unwrap_or_else(
                |failures| tracing::warn!(error = %Report::new(failures.first()), containers = containers.iter().join(" "), "containers stay paused until `docker unpause` wakes them"),
            );
        });
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn pause(&self, containers: BTreeSet<String>) -> Result<Paused, NEVec<DockerError>> {
        let docker = self.clone();
        let pausing = async move {
            let pausing = containers.into_iter().map(async |id| match docker.api().pause_container(&id).await {
                Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => Ok(None),
                paused => docker.recover_request("pause container", &id, paused, |held| is_paused(held).then_some(())).await.map(|()| Some(id)),
            });
            let (ids, refused): (BTreeSet<_>, Vec<_>) = join_all(pausing).await.into_iter().filter_map(Result::transpose).partition_result();
            let paused = Paused { docker: docker.unfenced(), runtime: Handle::current(), containers: ids };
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

    pub async fn resume(&self, containers: &BTreeSet<String>) -> Result<(), NEVec<DockerError>> {
        let resuming = containers.iter().map(async |id| match self.api().unpause_container(id).await {
            Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(()),
            resumed => self.recover_request("resume container", id, resumed, |held| (!is_paused(held)).then_some(())).await,
        });
        combine_failures(join_all(resuming).await.into_iter().filter_map(Result::err).collect())
    }
}

fn is_paused(held: &ContainerInspectResponse) -> bool { held.state.as_ref().is_some_and(|state| state.paused == Some(true)) }
