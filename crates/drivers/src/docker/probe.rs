use core::ops::ControlFlow;
use core::time::Duration;

use bollard::errors::Error;
use bollard::models::{ContainerCreateResponse, ContainerState, ContainerWaitResponse, HealthStatusEnum};
use futures::TryStreamExt as _;
use futures::future::{self, Either};
use nonempty_collections::NEVec;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use validated::Validated;
use zirbana_planner::docker::{Gate, Wanted};

use super::{Docker, discarded, inspected, warned};
use crate::{DriverError, Unready};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DriverError>> {
    let unready = |reason: Unready| DriverError::Unready { name: wanted.name.clone(), reason };
    let polled = async |passed: fn(&ContainerState) -> bool| loop {
        let state = inspected(docker, &wanted.name).await?.map(|held| held.state.unwrap_or_default());
        match state {
            Some(state) if passed(&state) => break Ok::<_, DriverError>(()),
            Some(ContainerState { running: Some(true), .. }) => time::sleep(Duration::from_secs(1)).await,
            Some(_) | None => break Err(unready(Unready::Exited)),
        }
    };
    let probed = async |id: &str| -> Result<ControlFlow<()>, DriverError> {
        match docker.start_container(id, None).await {
            Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => return Ok(ControlFlow::Continue(())),
            started => started?,
        }
        let (mut exits, mut stops) = (docker.wait_container(id, None), docker.wait_container(&wanted.name, None));
        match future::select(exits.try_next(), stops.try_next()).await {
            Either::Left((Ok(Some(ContainerWaitResponse { status_code: 0, error: _ })), _)) => Ok(ControlFlow::Break(())),
            Either::Left((Ok(Some(ContainerWaitResponse { status_code: code, error: _ })) | Err(Error::DockerContainerWaitError { error: _, code }), _)) =>
                Err(DriverError::Probed { name: wanted.name.clone(), code }),
            Either::Right((Ok(Some(_)) | Err(Error::DockerContainerWaitError { error: _, code: _ } | Error::DockerResponseServerError { status_code: 404, message: _ }), _)) =>
                Ok(ControlFlow::Continue(())),
            Either::Left((Ok(None), _)) => Err(DriverError::Unanswered { subject: id.to_owned() }),
            Either::Right((Ok(None), _)) => Err(DriverError::Unanswered { subject: wanted.name.clone() }),
            Either::Left((Err(error), _)) | Either::Right((Err(error), _)) => Err(error.into()),
        }
    };
    let Some(Gate { within, helper }) = &wanted.gate else { return Ok(()) };
    let deadline = Instant::now() + Duration::from(*within);
    let Some(helper) = helper else {
        let healthy = time::timeout_at(deadline, polled(|state| state.health.as_ref().and_then(|health| health.status) == Some(HealthStatusEnum::HEALTHY))).await;
        return healthy.map_err(|Elapsed { .. }| unready(Unready::Unhealthy)).flatten().map_err(NEVec::new);
    };
    loop {
        let running = time::timeout_at(deadline, polled(|state| state.running == Some(true) && state.restarting != Some(true))).await;
        running.map_err(|Elapsed { .. }| unready(Unready::Exited)).flatten()?;
        let ContainerCreateResponse { id, warnings } = docker.create_container(None, helper.clone()).await.map_err(DriverError::from)?;
        warned(&id, warnings);
        let flow = Validated::from(probed(&id).await).map2(Validated::from(discarded(docker, &id).await), |ran, ()| ran).ok()?;
        match flow {
            ControlFlow::Break(()) => break Ok(()),
            ControlFlow::Continue(()) if Instant::now() < deadline => (),
            ControlFlow::Continue(()) => break Err(NEVec::new(unready(Unready::Exited))),
        }
    }
}
