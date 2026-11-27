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

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unready {
    #[error("its probe exited with {code}")]
    Failed { code: i64 },
    #[error("it exited before its probe passed")]
    Exited,
    #[error("Docker reported it no `healthy` within its `within`")]
    Unhealthy,
}

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DriverError>> {
    let unready = |reason| DriverError::Unready { name: wanted.name.clone(), reason };
    match (wanted.helper.as_ref(), wanted.body.healthcheck.as_ref().and_then(|check| check.start_period)) {
        (Some(helper), _) => {
            let ContainerCreateResponse { id, warnings } = docker.create_container(None, helper.clone()).await.map_err(DriverError::from)?;
            let outcome = async {
                warned(&id, warnings);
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
