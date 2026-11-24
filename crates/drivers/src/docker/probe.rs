//! Whether a container Docker started is ready (decisions 221, 223, and 410).
//!
//! Its `{ exec }` is waited on as Docker's `healthy`, and the helper the planner states for its `{ http }` or `{ tcp }` runs in its network
//! namespace.

use core::time::Duration;

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerState, Health, HealthStatusEnum};
use bollard::query_parameters::{CreateImageOptions, RemoveContainerOptions};
use futures::future::{self, Either};
use futures::{StreamExt as _, TryStreamExt as _};
use tokio::time;
use tokio::time::error::Elapsed;
use zirbana_planner::docker::Wanted;

use super::DriverError;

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
    match (wanted.helper.clone(), wanted.body.healthcheck.as_ref().and_then(|check| check.start_period)) {
        (Some(helper), _) => {
            let id = match docker.create_container(None, helper.clone()).await {
                Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {
                    docker
                        .create_image(Some(CreateImageOptions { from_image: helper.image.clone(), ..CreateImageOptions::default() }), None, None)
                        .try_for_each(|_| core::future::ready(Ok(())))
                        .await?;
                    docker.create_container(None, helper).await
                }
                created => created,
            }?
            .id;
            let outcome = async {
                docker.start_container(&id, None).await?;
                match future::select(docker.wait_container(&id, None).try_next(), docker.wait_container(&wanted.name, None).next()).await {
                    Either::Left((Ok(_), _)) => Ok(()),
                    Either::Left((Err(Error::DockerContainerWaitError { error: _, code }), _)) => Err(unready(Unready::Failed { code })),
                    Either::Left((Err(error), _)) => Err(error.into()),
                    Either::Right(_) => Err(unready(Unready::Exited)),
                }
            }
            .await;
            outcome.and(docker.remove_container(&id, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await.map_err(DriverError::from))
        }
        (None, Some(within)) => {
            let healthy = async {
                while !matches!(docker.inspect_container(&wanted.name, None).await?.state, Some(ContainerState { health: Some(Health { status: Some(HealthStatusEnum::HEALTHY), .. }), .. })) {
                    time::sleep(Duration::from_secs(1)).await;
                }
                Ok::<_, DriverError>(())
            };
            time::timeout(Duration::from_nanos(within.unsigned_abs()), healthy).await.map_err(|Elapsed { .. }| unready(Unready::Unhealthy))?
        }
        (None, None) => Ok(()),
    }
}
