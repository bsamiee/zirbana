//! Whether a container Docker started is ready (decisions 221, 223, and 410).
//!
//! Its `{ exec }` is waited on as Docker's `healthy`, and the helper the planner states for its `{ http }` or `{ tcp }` runs in its network
//! namespace.

use core::pin::pin;
use core::time::Duration;

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerState, Health, HealthStatusEnum};
use bollard::query_parameters::{CreateImageOptions, RemoveContainerOptions, WaitContainerOptions};
use futures::future::{self, Either};
use futures::{StreamExt as _, TryFutureExt as _, TryStreamExt as _};
use tokio::time;
use tokio::time::error::Elapsed;
use zirbana_planner::docker::Wanted;

use super::DriverError;

/// Why a started container is not ready, which leaves it as it is (decision 411).
#[derive(Debug, thiserror::Error)]
pub enum Unready {
    /// Its helper exited with this code: curl's own for `{ http }`, and 1 for `{ tcp }`.
    #[error("its probe exited with {code}")]
    Failed { code: i64 },
    /// It exited before its helper did.
    #[error("it exited before its probe passed")]
    Exited,
    /// Docker reported it no `healthy` within the start period of its health check.
    #[error("Docker reported it no `healthy` within its `within`")]
    Unhealthy(#[from] Elapsed),
    #[error(transparent)]
    Driver(#[from] DriverError),
}

impl From<Error> for Unready {
    fn from(value: Error) -> Self { Self::Driver(value.into()) }
}

/// Waits until a started container is ready: through `helper` where the planner states one, through its health check where its body holds
/// one, and at once otherwise.
///
/// A health check is read each second until it is `healthy` or its start period, which is `within`, ends (decision 221). A helper is created,
/// its image pulled where Docker holds none, and waited on with `next-exit` sent beside its start and polled first (decision 410). Docker wakes a
/// wait registered after the helper exits at its removal, so a wait misses the exit only where it reaches Docker once an `AutoRemove` helper is
/// gone, and then fails as no such container. The probed container is watched through its own wait, and the helper is removed once it exits
/// first. A helper whose start fails is left to `tend`, which removes each left helper by its label.
pub async fn ready(docker: &Docker, wanted: &Wanted, helper: Option<ContainerCreateBody>) -> Result<(), Unready> {
    match (helper, wanted.body.healthcheck.as_ref().and_then(|check| check.start_period)) {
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
            let mut passed = docker.wait_container(&id, Some(WaitContainerOptions { condition: "next-exit".to_owned() }));
            let mut exited = docker.wait_container(&wanted.name, None);
            // A start that fails leaves a helper that never exits, whose wait goes with it.
            #[expect(clippy::disallowed_methods, reason = "The wait that a failed start drops would never end")]
            let gate = future::try_join(passed.try_next().map_ok(drop), docker.start_container(&id, None));
            match future::select(pin!(gate), exited.next()).await {
                Either::Left((Ok(((), ())), _)) => Ok(()),
                Either::Left((Err(Error::DockerContainerWaitError { error: _, code }), _)) => Err(Unready::Failed { code }),
                Either::Left((Err(error), _)) => Err(error.into()),
                // A helper its own exit is removing answers 409, and one it removed 404.
                Either::Right(_) => match docker.remove_container(&id, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await {
                    Ok(()) | Err(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) => Err(Unready::Exited),
                    Err(error) => Err(error.into()),
                },
            }
        }
        (None, Some(within)) => {
            let healthy = async {
                while !matches!(docker.inspect_container(&wanted.name, None).await?.state, Some(ContainerState { health: Some(Health { status: Some(HealthStatusEnum::HEALTHY), .. }), .. })) {
                    time::sleep(Duration::from_secs(1)).await;
                }
                Ok::<_, Unready>(())
            };
            time::timeout(Duration::from_nanos(within.unsigned_abs()), healthy).await?
        }
        (None, None) => Ok(()),
    }
}
