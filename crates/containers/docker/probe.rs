use core::iter;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ContainerState, ContainerWaitResponse, HealthStatusEnum};
use bollard::query_parameters::EventsOptions;
use bollard_stubs::models::HealthConfig;
use futures::future::Either;
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::time::Instant;
use tokio::time::error::Elapsed;
use validated::Validated;
use zirbana_document::{Probe, Ready};

use crate::container::{Gate, Wanted, helper};
use crate::convergence::{discarded, warned};
use crate::endpoint::Docker;
use crate::{At, DockerError, Unready};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PIN: &str = "quay.io/curl/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

pub const DIGEST: &str = zirbana_document::digest(PIN).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn gated(ready: Option<&Ready<NonZero<u16>>>) -> (Option<HealthConfig>, Option<Gate>) {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A length past the 2^63 - 1 nanoseconds a health check counts is held at that count"))]
    let nanoseconds = |length: Duration| i64::try_from(length.as_nanos()).unwrap_or(i64::MAX);
    let worded = |program: &str, arguments: &[&str]| Some(NEVec::from((program.to_owned(), arguments.iter().copied().map(str::to_owned).collect())));
    let Some(Ready::Probe { probe, within }) = ready else { return (None, None) };
    let (check, words) = match probe {
        Probe::Exec(exec) => {
            let check = HealthConfig {
                test: Some(iter::chain(["CMD"], exec.iter().map(String::as_str)).map(str::to_owned).collect()),
                interval: Some(nanoseconds(Duration::from_secs(30))),
                timeout: Some(nanoseconds(Duration::from_secs(5))),
                retries: Some(3),
                start_period: Some(nanoseconds((*within).into())),
                start_interval: Some(nanoseconds(Duration::from_secs(1))),
            };
            (Some(check), None)
        }
        Probe::Http(http) => (None, worded("curl", &["--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", &format!("http://127.0.0.1:{}{}", http.port, http.path.as_ref())])),
        Probe::Tcp(tcp) => (None, worded("nc", &["-z", "-w", "1", "127.0.0.1", &tcp.to_string()])),
    };
    (check, Some(Gate { within: *within, probe: words }))
}

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> {
    let unready = |reason: Unready| DockerError::Unready { name: wanted.name.clone(), reason };
    let unanswered = || DockerError::Unanswered { subject: wanted.name.clone() };
    let current = async || Ok::<_, DockerError>(crate::convergence::inspect_container(docker, &wanted.name).await?.map(|held| held.state.unwrap_or_default()));
    let judged = |passed: fn(&ContainerState) -> bool, held: Option<ContainerState>| match held {
        Some(held) if passed(&held) => Some(Ok(())),
        Some(held) if held.running == Some(true) => None,
        Some(_) | None => Some(Err(unready(Unready::Exited))),
    };
    let awaited = async |passed: fn(&ContainerState) -> bool| -> Result<(), DockerError> {
        let first = current().await?;
        let recorded = first.as_ref().and_then(|held| held.started_at.as_deref());
        let started = recorded.map(str::parse::<Timestamp>).transpose().map_err(|jiff::Error { .. }| unanswered())?;
        let since = started.map(|at| format!("{}.{:09}", at.as_second(), at.subsec_nanosecond()));
        let events = ["start", "die", "health_status"].map(str::to_owned).to_vec();
        let filters = Some(HashMap::from([("container".to_owned(), vec![wanted.name.clone()]), ("event".to_owned(), events)]));
        let options = EventsOptions { since, filters, ..EventsOptions::default() };
        let woken = docker.events(Some(options)).map_err(DockerError::from).and_then(async |_| current().await);
        let decided = stream::once(core::future::ready(Ok(first))).chain(woken).try_filter_map(async |held| Ok(judged(passed, held)));
        pin!(decided).try_next().await?.ok_or_else(unanswered).flatten()
    };
    let Some(Gate { within, probe }) = &wanted.gate else { return Ok(()) };
    let deadline = Instant::now() + Duration::from(*within);
    let Some(words) = probe else {
        let healthy = tokio::time::timeout_at(deadline, awaited(|state| state.health.as_ref().and_then(|health| health.status) == Some(HealthStatusEnum::HEALTHY))).await;
        return healthy.map_err(|Elapsed { .. }| unready(Unready::Unhealthy)).flatten().map_err(NEVec::new);
    };
    let exited =
        |helped: &ContainerCreateBody, status: i64| DockerError::Exited { at: At::Container(helped.image.clone().unwrap_or_default()), command: format!("{words:?}"), status, said: String::new() };
    let probed = async |id: &str, helped: &ContainerCreateBody| -> Result<ControlFlow<()>, DockerError> {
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
            Either::Left((Ok(None), _)) => Err(DockerError::Unanswered { subject: id.to_owned() }),
            Either::Right((Ok(None), _)) => Err(unanswered()),
            Either::Left((Err(error), _)) | Either::Right((Err(error), _)) => Err(error.into()),
        }
    };
    loop {
        let running = tokio::time::timeout_at(deadline, awaited(|state| state.running == Some(true) && state.restarting != Some(true))).await;
        running.map_err(|Elapsed { .. }| unready(Unready::Exited)).flatten()?;
        let body = helper(&wanted.name, *within, words, deadline.saturating_duration_since(Instant::now()));
        let ContainerCreateResponse { id, warnings } = docker.create_container(None, body.clone()).await.map_err(DockerError::from)?;
        warned(&id, warnings);
        let flow = Validated::from(probed(&id, &body).await).map2(Validated::from(discarded(docker, &id).await), |ran, ()| ran).ok()?;
        match flow {
            ControlFlow::Break(()) => break Ok(()),
            ControlFlow::Continue(()) if Instant::now() < deadline => (),
            ControlFlow::Continue(()) => break Err(NEVec::new(unready(Unready::Exited))),
        }
    }
}
