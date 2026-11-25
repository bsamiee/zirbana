//! Whether a container Docker started is ready (decisions 221, 223, and 410).
//!
//! Its `{ exec }` is waited on as Docker's `healthy`, and the helper the planner states for its `{ http }` or `{ tcp }` runs in its network
//! namespace.

use core::time::Duration;

use bollard::errors::Error;
use bollard::models::{ContainerCreateResponse, ContainerWaitResponse, HealthStatusEnum};
use bollard::query_parameters::RemoveContainerOptions;
use futures::TryStreamExt as _;
use futures::future::{self, Either};
use nonempty_collections::{IntoIteratorExt as _, NEVec, NonEmptyIterator as _};
use tokio::time;
use tokio::time::error::Elapsed;
use zirbana_planner::docker::Wanted;

use super::{Docker, DriverError, gone, warned};

/// Why a started container is not ready (decision 411).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unready {
    /// Its helper exited with this code: curl's own for `{ http }`, and 1 for `{ tcp }`.
    #[error("its probe exited with {code}")]
    Failed { code: i64 },
    /// It exited before its helper started, before its helper exited, or before Docker reported it `healthy`.
    #[error("it exited before its probe passed")]
    Exited,
    /// Docker reported it no `healthy` within the start period of its health check.
    #[error("Docker reported it no `healthy` within its `within`")]
    Unhealthy,
}

/// Waits until a started container is ready: through its helper where the planner states one, through its health check where its body holds
/// one, and at once otherwise.
///
/// A health check is read each second until it is `healthy`, the container exits with no restart under way, or its start period, which is
/// `within`, ends (decision 221). A helper, whose image the plan pulled, is created, started, and waited on with `not-running`, which answers its
/// exit code however late the wait arrives, since nothing removes it but the driver (decision 410). The probed container is watched through its
/// own wait, and the helper is removed by one call on every path out of its create, a failed start and a probed container that exits first among
/// them, the removal's failure joining the probe's.
pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DriverError>> {
    let unready = |reason| DriverError::Unready { name: wanted.name.clone(), reason };
    match (wanted.helper.as_ref(), wanted.body.healthcheck.as_ref().and_then(|check| check.start_period)) {
        (Some(helper), _) => {
            let ContainerCreateResponse { id, warnings } = docker.create_container(None, helper.clone()).await.map_err(DriverError::from)?;
            // A wait answers an exit code above 0 as bollard's error, and its own code otherwise.
            let outcome = async {
                warned(&id, warnings);
                // Docker refuses a helper the namespace of a container that is no longer running, which exited before its probe passed (moby
                // `daemon/container_operations.go:991-993`, decision 411).
                match docker.start_container(&id, None).await {
                    Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => return Err(unready(Unready::Exited)),
                    started => started?,
                }
                let (mut exits, mut probed) = (docker.wait_container(&id, None), docker.wait_container(&wanted.name, None));
                match future::select(exits.try_next(), probed.try_next()).await {
                    Either::Left((Ok(Some(ContainerWaitResponse { status_code: 0, .. })), _)) => Ok(()),
                    Either::Left((Ok(Some(ContainerWaitResponse { status_code: code, .. })) | Err(Error::DockerContainerWaitError { code, .. }), _)) => Err(unready(Unready::Failed { code })),
                    Either::Right((Ok(Some(_)) | Err(Error::DockerContainerWaitError { .. }), _)) => Err(unready(Unready::Exited)),
                    Either::Left((Ok(None), _)) => Err(DriverError::Unanswered { subject: id.clone() }),
                    Either::Right((Ok(None), _)) => Err(DriverError::Unanswered { subject: wanted.name.clone() }),
                    Either::Left((Err(error), _)) | Either::Right((Err(error), _)) => Err(error.into()),
                }
            }
            .await;
            let forced = RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() };
            let removed = gone(docker.remove_container(&id, Some(forced)).await).map(drop).map_err(DriverError::from);
            [outcome, removed].into_iter().filter_map(Result::err).try_into_nonempty_iter().map_or(Ok(()), |failures| Err(failures.collect()))
        }
        (None, Some(within)) => {
            let healthy = async {
                loop {
                    let state = docker.inspect_container(&wanted.name, None).await?.state.unwrap_or_default();
                    // A container its restart policy brings back is still starting.
                    match (state.health.and_then(|health| health.status), state.running, state.restarting) {
                        (Some(HealthStatusEnum::HEALTHY), _, _) => break Ok(()),
                        (_, Some(false), Some(false) | None) => break Err(unready(Unready::Exited)),
                        (_, _, _) => time::sleep(Duration::from_secs(1)).await,
                    }
                }
            };
            Ok(time::timeout(Duration::from_nanos(within.unsigned_abs()), healthy).await.map_err(|Elapsed { .. }| unready(Unready::Unhealthy))??)
        }
        (None, None) => Ok(()),
    }
}
