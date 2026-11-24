//! Whether a container Docker started is ready (decisions 221, 223, and 410).
//!
//! Its `{ exec }` is waited on as Docker's `healthy`, and the helper the planner states for its `{ http }` or `{ tcp }` runs in its network
//! namespace.

use core::time::Duration;

use bollard::errors::Error;
use bollard::models::{ContainerWaitResponse, HealthStatusEnum};
use bollard::query_parameters::RemoveContainerOptions;
use futures::TryStreamExt as _;
use futures::future::{self, Either};
use tokio::time;
use tokio::time::error::Elapsed;
use zirbana_planner::docker::Wanted;

use super::{Docker, DriverError, gone, pulled};

/// Why a started container is not ready (decision 411).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unready {
    /// Its helper exited with this code: curl's own for `{ http }`, and 1 for `{ tcp }`.
    #[error("its probe exited with {code}")]
    Failed { code: i64 },
    /// It exited before its helper did.
    #[error("it exited before its probe passed")]
    Exited,
    /// Docker reported it no `healthy` within the start period of its health check.
    #[error("Docker reported it no `healthy` within its `within`")]
    Unhealthy,
}

/// Waits until a started container is ready: through its helper where the planner states one, through its health check where its body holds
/// one, and at once otherwise.
///
/// A health check is read each second until it is `healthy` or its start period, which is `within`, ends (decision 221). A helper is created,
/// its image pulled where Docker holds none, started, and waited on with `not-running`, which answers its exit code however late the wait
/// arrives, since nothing removes it but the driver (decision 410). The probed container is watched through its own wait, and the helper is
/// removed by one call on every path out of its start, a failed start and a probed container that exits first among them.
pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), DriverError> {
    let unready = |reason| DriverError::Unready { name: wanted.name.clone(), reason };
    match (wanted.helper.as_ref(), wanted.body.healthcheck.as_ref().and_then(|check| check.start_period)) {
        (Some(helper), _) => {
            let id = match docker.create_container(None, helper.clone()).await {
                Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {
                    pulled(docker, helper.image.clone()).await?;
                    docker.create_container(None, helper.clone()).await
                }
                created => created,
            }?
            .id;
            // A wait answers an exit code above 0 as bollard's error, and its own code otherwise.
            let outcome = async {
                docker.start_container(&id, None).await?;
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
            let removed = gone(docker.remove_container(&id, Some(forced)).await);
            outcome.and_then(|()| removed.map_err(DriverError::from))
        }
        (None, Some(within)) => {
            let healthy = async {
                while docker.inspect_container(&wanted.name, None).await?.state.and_then(|state| state.health?.status) != Some(HealthStatusEnum::HEALTHY) {
                    time::sleep(Duration::from_secs(1)).await;
                }
                Ok::<_, DriverError>(())
            };
            time::timeout(Duration::from_nanos(within.unsigned_abs()), healthy).await.map_err(|Elapsed { .. }| unready(Unready::Unhealthy))?
        }
        (None, None) => Ok(()),
    }
}
