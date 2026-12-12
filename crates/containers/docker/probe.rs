use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::process::Stdio;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::StartExecResults;
use bollard::models::{ContainerCreateResponse, ExecConfig};
use bollard::query_parameters::EventsOptions;
use futures::future::Either;
use futures::{TryStreamExt as _, future};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::Instant;
use tokio::time::error::Elapsed;
use validated::Validated;
use zirbana_document::{Http, Probe};
use zirbana_plan::GUEST;

use crate::container::{Gate, Wanted, helper};
use crate::convergence::{discarded, inspect_container, warned};
use crate::endpoint::{Docker, Reach};
use crate::{DockerError, Unready};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PIN: &str = "quay.io/curl/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

pub const DIGEST: &str = zirbana_document::digest(PIN).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn tried(probe: &Probe<NonZero<u16>>, left: Duration) -> NEVec<String> {
    let seconds = seconds(left);
    let worded = |program: &str, arguments: &[&str]| NEVec::from((program.to_owned(), arguments.iter().copied().map(str::to_owned).collect()));
    match probe {
        Probe::Exec(exec) => exec.clone(),
        Probe::Http(Http { port, path }) => worded("curl", &["--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", &seconds, &format!("http://127.0.0.1:{port}{}", path.as_ref())]),
        Probe::Tcp(port) => worded("nc", &["-z", "-w", &seconds, "127.0.0.1", &port.to_string()]),
    }
}

pub(crate) fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> {
    async fn helped(docker: &Docker, probed: &str, kept: Option<(String, String)>, run: String, left: Duration) -> Result<(Option<(String, String)>, Option<String>), DockerError> {
        let stale = match kept {
            Some((held, id)) if held == run => return Ok((Some((held, id.clone())), Some(id))),
            stale => stale,
        };
        if let Some((_, id)) = stale {
            discarded(docker, &id).await?;
        }
        let ContainerCreateResponse { id, warnings } = docker.create_container(None, helper(probed, left)).await?;
        warned(&id, warnings);
        let started = match docker.start_container(&id, None).await {
            Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => None,
            started => started.map(|()| Some(id.clone()))?,
        };
        Ok((Some((run, id)), started))
    }
    async fn ran(docker: &Docker, container: &str, words: &NEVec<String>) -> Result<Option<(i64, String)>, DockerError> {
        let config = ExecConfig { attach_stdout: Some(true), attach_stderr: Some(true), cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() };
        let made = match docker.create_exec(container, config).await {
            Err(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) => return Ok(None),
            made => made?,
        };
        let StartExecResults::Attached { output, input: _ } = docker.start_exec(&made.id, None).await? else { return Err(DockerError::Unanswered { subject: container.to_owned() }) };
        let said = output.map_ok(|said| LogOutput::into_bytes(said).to_vec()).try_concat().await?;
        let status = docker.inspect_exec(&made.id).await?.exit_code.ok_or_else(|| DockerError::Unanswered { subject: container.to_owned() })?;
        Ok(Some((status, String::from_utf8_lossy(&said).trim_end().to_owned())))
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
    let name = wanted.name.as_str();
    let begun = Instant::now();
    let ends = begun + Duration::from(*within);
    let unanswered = || DockerError::Unanswered { subject: name.to_owned() };
    let state = async || Ok::<_, DockerError>(inspect_container(docker, name).await?.and_then(|held| held.state).unwrap_or_default());
    let recorded = state().await?.started_at;
    let started = recorded.as_deref().map(str::parse::<Timestamp>).transpose().map_err(|source| DockerError::Started { container: name.to_owned(), source })?;
    let since = started.map(|at| format!("{}.{:09}", at.as_second(), at.subsec_nanosecond()));
    let filters = Some(HashMap::from([("container".to_owned(), vec![name.to_owned()]), ("event".to_owned(), ["start", "die"].map(str::to_owned).to_vec())]));
    let mut events = pin!(docker.events(Some(EventsOptions { since, filters, ..EventsOptions::default() })));
    let (mut kept, mut last, mut next) = (None, None, begun);
    let gated = loop {
        let held = state().await?;
        let run = match (held.running, held.restarting) {
            (Some(true), Some(true)) => None,
            (Some(true), Some(false) | None) => Some(held.started_at.ok_or_else(|| NEVec::new(unanswered()))?),
            (Some(false) | None, _) => break Err(Unready::Exited),
        };
        let trying = Instant::now();
        let due = run.clone().filter(|_| trying >= next);
        let words = tried(probe, ends.saturating_duration_since(trying));
        let at = match (due.clone(), probe) {
            (None, Probe::Exec(_) | Probe::Http(_) | Probe::Tcp(_)) => None,
            (Some(_), Probe::Exec(_)) => Some(name.to_owned()),
            (Some(current), Probe::Http(_) | Probe::Tcp(_)) => {
                let (helping, at) = helped(docker, name, kept.take(), current, ends.saturating_duration_since(trying)).await?;
                kept = helping;
                at
            }
        };
        let outcome = match (due, at) {
            (Some(_), Some(at)) => Some(tokio::time::timeout_at(ends, ran(docker, &at, &words)).await),
            (Some(_), None) => Some(Ok(Ok(None))),
            (None, _) => None,
        };
        let now = Instant::now();
        let fits = ends.checked_sub(now.duration_since(trying)).map(|latest| (now + begun.elapsed()).min(latest)).filter(|fits| *fits > now);
        let failed = |status, said| Unready::Failed { command: words.iter().join(" "), status, said: Some(said) };
        match (outcome, fits) {
            (None, _) => (),
            (Some(Err(Elapsed { .. })), _) => break Err(last.unwrap_or(Unready::Unprobed)),
            (Some(Ok(Err(failure))), _) => return Err(NEVec::new(failure)),
            (Some(Ok(Ok(None))), _) => next = ends,
            (Some(Ok(Ok(Some((0, _))))), _) => break Ok(()),
            (Some(Ok(Ok(Some((status, said))))), Some(fits)) => (next, last) = (fits, Some(failed(status, said))),
            (Some(Ok(Ok(Some((status, said))))), None) => break Err(failed(status, said)),
        }
        let alarm = run.map_or(ends, |_| next);
        match tokio::time::timeout_at(ends, future::select(events.try_next(), pin!(tokio::time::sleep_until(alarm)))).await {
            Err(Elapsed { .. }) => break Err(last.unwrap_or(Unready::Unprobed)),
            Ok(Either::Left((Ok(Some(_)), _))) => next = Instant::now(),
            Ok(Either::Right(((), _))) => (),
            Ok(Either::Left((Ok(None), _))) => return Err(NEVec::new(unanswered())),
            Ok(Either::Left((Err(failure), _))) => return Err(NEVec::new(failure.into())),
        }
    };
    let removed = match kept {
        Some((_, helper)) => discarded(docker, &helper).await,
        None => Ok(()),
    };
    Validated::from(gated.map_err(|reason| DockerError::Unready { name: name.to_owned(), reason })).map2(Validated::from(removed), |(), ()| ()).ok()?;
    let forwarding = tokio::time::timeout_at(ends, forwarded(docker, name)).await;
    Ok(forwarding.map_err(|Elapsed { .. }| DockerError::Unready { name: name.to_owned(), reason: Unready::Unforwarded }).flatten()?)
}
