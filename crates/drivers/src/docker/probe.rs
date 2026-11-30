use core::ops::ControlFlow;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::ffi::OsStr;

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ContainerState, ContainerWaitResponse, HealthStatusEnum};
use bollard::query_parameters::EventsOptions;
use futures::future::{self, Either};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use validated::Validated;
use zirbana_planner::docker::{Gate, Wanted, helper};

use super::{Docker, discarded, inspected, warned};
use crate::{At, DriverError, Unready};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DriverError>> {
    let unready = |reason: Unready| DriverError::Unready { name: wanted.name.clone(), reason };
    let unanswered = || DriverError::Unanswered { subject: wanted.name.clone() };
    let current = async || Ok::<_, DriverError>(inspected(docker, &wanted.name).await?.map(|held| held.state.unwrap_or_default()));
    let judged = |passed: fn(&ContainerState) -> bool, held: Option<ContainerState>| match held {
        Some(held) if passed(&held) => Some(Ok(())),
        Some(held) if held.running == Some(true) => None,
        Some(_) | None => Some(Err(unready(Unready::Exited))),
    };
    let awaited = async |passed: fn(&ContainerState) -> bool| -> Result<(), DriverError> {
        let first = current().await?;
        let recorded = first.as_ref().and_then(|held| held.started_at.as_deref());
        let started = recorded.map(str::parse::<Timestamp>).transpose().map_err(|jiff::Error { .. }| unanswered())?;
        let since = started.map(|at| format!("{}.{:09}", at.as_second(), at.subsec_nanosecond()));
        let events = ["start", "die", "health_status"].map(str::to_owned).to_vec();
        let filters = Some(HashMap::from([("container".to_owned(), vec![wanted.name.clone()]), ("event".to_owned(), events)]));
        let options = EventsOptions { since, filters, ..EventsOptions::default() };
        let woken = docker.events(Some(options)).map_err(DriverError::from).and_then(async |_| current().await);
        let decided = stream::once(core::future::ready(Ok(first))).chain(woken).try_filter_map(async |held| Ok(judged(passed, held)));
        pin!(decided).try_next().await?.ok_or_else(unanswered).flatten()
    };
    let Some(Gate { within, probe }) = &wanted.gate else { return Ok(()) };
    let deadline = Instant::now() + Duration::from(*within);
    let Some(words) = probe else {
        let healthy = time::timeout_at(deadline, awaited(|state| state.health.as_ref().and_then(|health| health.status) == Some(HealthStatusEnum::HEALTHY))).await;
        return healthy.map_err(|Elapsed { .. }| unready(Unready::Unhealthy)).flatten().map_err(NEVec::new);
    };
    let exited = |helped: &ContainerCreateBody, status: i64| DriverError::Exited {
        at: At::Container(helped.image.clone().unwrap_or_default()),
        command: zirbana_ssh::spoken(words.iter().map(OsStr::new)).display().to_string(),
        status,
        said: String::new(),
    };
    let probed = async |id: &str, helped: &ContainerCreateBody| -> Result<ControlFlow<()>, DriverError> {
        match docker.start_container(id, None).await {
            Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => return Ok(ControlFlow::Continue(())),
            started => started?,
        }
        let (mut exits, mut stops) = (docker.wait_container(id, None), docker.wait_container(&wanted.name, None));
        match future::select(exits.try_next(), stops.try_next()).await {
            Either::Left((Ok(Some(ContainerWaitResponse { status_code: 0, error: _ })), _)) => Ok(ControlFlow::Break(())),
            Either::Left((Ok(Some(ContainerWaitResponse { status_code: code, error: _ })) | Err(Error::DockerContainerWaitError { error: _, code }), _)) => Err(exited(helped, code)),
            Either::Right((Ok(Some(_)) | Err(Error::DockerContainerWaitError { error: _, code: _ } | Error::DockerResponseServerError { status_code: 404, message: _ }), _)) =>
                Ok(ControlFlow::Continue(())),
            Either::Left((Ok(None), _)) => Err(DriverError::Unanswered { subject: id.to_owned() }),
            Either::Right((Ok(None), _)) => Err(unanswered()),
            Either::Left((Err(error), _)) | Either::Right((Err(error), _)) => Err(error.into()),
        }
    };
    loop {
        let running = time::timeout_at(deadline, awaited(|state| state.running == Some(true) && state.restarting != Some(true))).await;
        running.map_err(|Elapsed { .. }| unready(Unready::Exited)).flatten()?;
        let body = helper(&wanted.name, *within, words, deadline.saturating_duration_since(Instant::now()));
        let ContainerCreateResponse { id, warnings } = docker.create_container(None, body.clone()).await.map_err(DriverError::from)?;
        warned(&id, warnings);
        let flow = Validated::from(probed(&id, &body).await).map2(Validated::from(discarded(docker, &id).await), |ran, ()| ran).ok()?;
        match flow {
            ControlFlow::Break(()) => break Ok(()),
            ControlFlow::Continue(()) if Instant::now() < deadline => (),
            ControlFlow::Continue(()) => break Err(NEVec::new(unready(Unready::Exited))),
        }
    }
}
