use core::iter;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::process::Stdio;

use bollard::errors::Error;
use bollard::models::{ContainerCreateResponse, ContainerState, HealthStatusEnum, HealthcheckResult};
use bollard::query_parameters::EventsOptions;
use bollard_stubs::models::HealthConfig;
use futures::future::Either;
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::Instant;
use tokio::time::error::Elapsed;
use validated::Validated;
use zirbana_document::{Probe, Ready};
use zirbana_plan::GUEST;

use crate::container::{Gate, Wanted, helper};
use crate::convergence::{discarded, inspect_container, warned};
use crate::endpoint::{Docker, Reach};
use crate::{DockerError, Unready};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PIN: &str = "quay.io/curl/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

pub const DIGEST: &str = zirbana_document::digest(PIN).unwrap();

// --- [MODELS] --------------------------------------------------------------------------

enum Checked {
    Passed,
    Ended(Option<HealthcheckResult>),
    Late(Option<HealthcheckResult>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn gated(ready: Option<&Ready<NonZero<u16>>>) -> (Option<HealthConfig>, Option<Gate>) {
    let Some(Ready::Probe { probe, within }) = ready else { return (None, None) };
    let worded = |program: &str, arguments: &[&str], target: String| NEVec::from((program.to_owned(), iter::chain(arguments.iter().copied().map(str::to_owned), [target]).collect()));
    let words = match probe {
        Probe::Exec(exec) => return (Some(checked(exec.iter().cloned(), (*within).into())), Some(Gate { within: *within, probe: None })),
        Probe::Http(http) => worded("curl", &["--globoff", "--fail", "--silent", "--output", "/dev/null"], format!("http://127.0.0.1:{}{}", http.port, http.path.as_ref())),
        Probe::Tcp(tcp) => worded("nc", &["-z", "127.0.0.1"], tcp.to_string()),
    };
    (None, Some(Gate { within: *within, probe: Some(words) }))
}

pub(crate) fn checked(test: impl IntoIterator<Item = String>, period: Duration) -> HealthConfig {
    let nanoseconds = i64::try_from(period.as_nanos()).unwrap_or(i64::MAX);
    HealthConfig { test: Some(iter::chain(["CMD".to_owned()], test).collect()), start_period: Some(nanoseconds), ..HealthConfig::default() }
}

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> {
    async fn helped(docker: &Docker, wanted: &Wanted, words: &NEVec<String>, deadline: Instant) -> Result<Checked, NEVec<DockerError>> {
        let probed = async |id: &str| -> Result<ControlFlow<Checked>, DockerError> {
            match docker.start_container(id, None).await {
                Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => return Ok(ControlFlow::Continue(())),
                started => started?,
            }
            let checks = awaited(docker, id, deadline, healthy);
            let mut stops = docker.wait_container(&wanted.name, None);
            match future::select(pin!(checks), stops.try_next()).await {
                Either::Left((checked, _)) => Ok(ControlFlow::Break(match checked? {
                    Checked::Ended(last) | Checked::Late(last) => Checked::Late(last),
                    Checked::Passed => Checked::Passed,
                })),
                Either::Right((Ok(Some(_)) | Err(Error::DockerContainerWaitError { error: _, code: _ } | Error::DockerResponseServerError { status_code: 404, message: _ }), _)) =>
                    Ok(ControlFlow::Continue(())),
                Either::Right((Ok(None), _)) => Err(DockerError::Unanswered { subject: wanted.name.clone() }),
                Either::Right((Err(error), _)) => Err(error.into()),
            }
        };
        loop {
            match awaited(docker, &wanted.name, deadline, |state| state.running == Some(true) && state.restarting != Some(true)).await? {
                Checked::Passed => (),
                Checked::Ended(_) | Checked::Late(_) => break Ok(Checked::Ended(None)),
            }
            let body = helper(&wanted.name, words, deadline.saturating_duration_since(Instant::now()));
            let ContainerCreateResponse { id, warnings } = docker.create_container(None, body).await.map_err(DockerError::from)?;
            warned(&id, warnings);
            let flow = Validated::from(probed(&id).await).map2(Validated::from(discarded(docker, &id).await), |ran, ()| ran).ok()?;
            if let ControlFlow::Break(checked) = flow {
                break Ok(checked);
            }
        }
    }
    async fn forwarded(docker: &Docker, container: &str) -> Result<(), DockerError> {
        async fn answered(published: &[(String, u16)]) -> Result<bool, DockerError> {
            let reached = future::join_all(published.iter().map(|(address, port)| TcpStream::connect((address.as_str(), *port)))).await;
            reached.into_iter().try_fold(true, |all, reached| match reached {
                Ok(_) => Ok(all),
                Err(refused) if refused.kind() == io::ErrorKind::ConnectionRefused => Ok(false),
                Err(source) => Err(DockerError::Io(source)),
            })
        }
        let Reach::Guest { socket: _, lima, limactl } = docker.reach() else { return Ok(()) };
        let held = inspect_container(docker, container).await?.and_then(|held| held.network_settings?.ports).unwrap_or_default();
        let bindings = held.into_values().flatten().flatten().filter_map(|binding| Some((binding.host_ip?, binding.host_port?)));
        let ported = |(address, port): (String, String)| port.parse::<u16>().map(|port| (address, port)).map_err(|source| DockerError::Ported { container: container.to_owned(), source });
        let published = bindings.map(ported).collect::<Result<Vec<_>, _>>()?;
        if published.is_empty() {
            return Ok(());
        }
        let mut command = Command::new(&**limactl);
        command.env("LIMA_HOME", &**lima).args(["watch", "--json", GUEST]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let line = format!("{:?}", command.as_std());
        let mut watch = command.spawn().map_err(|source| DockerError::Unrun { command: line.clone(), source })?;
        let mut events = BufReader::new(watch.stdout.take().ok_or_else(|| DockerError::Unanswered { subject: container.to_owned() })?).lines();
        while !answered(&published).await? {
            if events.next_line().await?.is_none() {
                return Err(DockerError::ended(line, watch.wait().await?, &[]));
            }
        }
        Ok(())
    }
    let Some(Gate { within, probe }) = &wanted.gate else { return Ok(()) };
    let deadline = Instant::now() + Duration::from(*within);
    let unready = |reason: Unready| DockerError::Unready { name: wanted.name.clone(), reason };
    let (test, checked) = match probe {
        None => {
            let test = wanted.body.healthcheck.as_ref().and_then(|check| check.test.as_deref()).and_then(|test| test.get(1..)).unwrap_or_default();
            (test.to_vec(), awaited(docker, &wanted.name, deadline, healthy).await?)
        }
        Some(words) => (words.iter().cloned().collect(), helped(docker, wanted, words, deadline).await?),
    };
    let reason = match checked {
        Checked::Passed => None,
        Checked::Ended(_) => Some(Unready::Exited),
        Checked::Late(Some(HealthcheckResult { start: _, end: _, exit_code: Some(status), output })) => Some(Unready::Failed { command: test.join(" "), status, said: output }),
        Checked::Late(Some(HealthcheckResult { start: _, end: _, exit_code: None, output: _ }) | None) => Some(Unready::Unprobed),
    };
    reason.map_or(Ok(()), |reason| Err(unready(reason)))?;
    let forwarding = tokio::time::timeout_at(deadline, forwarded(docker, &wanted.name)).await;
    Ok(forwarding.map_err(|Elapsed { .. }| unready(Unready::Unforwarded)).flatten()?)
}

fn healthy(state: &ContainerState) -> bool { state.health.as_ref().and_then(|health| health.status) == Some(HealthStatusEnum::HEALTHY) }

async fn awaited(docker: &Docker, container: &str, deadline: Instant, passed: fn(&ContainerState) -> bool) -> Result<Checked, DockerError> {
    let unanswered = || DockerError::Unanswered { subject: container.to_owned() };
    let current = async || Ok::<_, DockerError>(inspect_container(docker, container).await?.map(|held| held.state.unwrap_or_default()));
    let last = |state: Option<ContainerState>| state.and_then(|held| held.health?.log?.pop());
    let judged = |state: Option<ContainerState>| match state {
        Some(held) if passed(&held) => Some(Checked::Passed),
        Some(held) if held.running == Some(true) => None,
        held @ (Some(_) | None) => Some(Checked::Ended(last(held))),
    };
    let first = current().await?;
    let recorded = first.as_ref().and_then(|held| held.started_at.as_deref());
    let started = recorded.map(str::parse::<Timestamp>).transpose().map_err(|source| DockerError::Started { container: container.to_owned(), source })?;
    let since = started.map(|at| format!("{}.{:09}", at.as_second(), at.subsec_nanosecond()));
    let events = ["start", "die", "health_status"].map(str::to_owned).to_vec();
    let filters = Some(HashMap::from([("container".to_owned(), vec![container.to_owned()]), ("event".to_owned(), events)]));
    let woken = docker.events(Some(EventsOptions { since, filters, ..EventsOptions::default() })).map_err(DockerError::from).and_then(async |_| current().await);
    let decided = stream::once(core::future::ready(Ok(first))).chain(woken).try_filter_map(async |held| Ok(judged(held)));
    match tokio::time::timeout_at(deadline, pin!(decided).try_next()).await {
        Ok(decided) => decided?.ok_or_else(unanswered),
        Err(Elapsed { .. }) => Ok(Checked::Late(last(current().await?))),
    }
}
