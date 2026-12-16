use core::num::NonZero;
use core::ops::ControlFlow::{Break, Continue};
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
use futures::future::{Either, OptionFuture};
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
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
        match kept {
            Some((held, id)) if held == run => Ok((Some((held, id.clone())), Some(id))),
            stale => {
                OptionFuture::from(stale.as_ref().map(|(_, id)| discarded(docker, id))).await.transpose()?;
                let ContainerCreateResponse { id, warnings } = docker.create_container(None, helper(probed, left)).await?;
                warned(&id, warnings);
                let started = match docker.start_container(&id, None).await {
                    Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => None,
                    started => started.map(|()| Some(id.clone()))?,
                };
                Ok((Some((run, id)), started))
            }
        }
    }
    async fn ran(docker: &Docker, container: &str, words: &NEVec<String>) -> Result<Option<(i64, String)>, DockerError> {
        let config = ExecConfig { attach_stdout: Some(true), attach_stderr: Some(true), cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() };
        let unanswered = || DockerError::Unanswered { subject: container.to_owned() };
        match docker.create_exec(container, config).await {
            Err(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) => Ok(None),
            made => {
                let id = made?.id;
                let output = match docker.start_exec(&id, None).await? {
                    StartExecResults::Attached { output, input: _ } => Ok(output),
                    StartExecResults::Detached => Err(unanswered()),
                }?;
                let said = output.map_ok(|said| LogOutput::into_bytes(said).to_vec()).try_concat().await?;
                let status = docker.inspect_exec(&id).await?.exit_code.ok_or_else(unanswered)?;
                Ok(Some((status, String::from_utf8_lossy(&said).trim_end().to_owned())))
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
        let guest = match docker.reach() {
            Reach::Guest { socket: _, lima, limactl } => Some((lima, limactl)),
            Reach::Socket(_) | Reach::Machine(_) => None,
        };
        let held = OptionFuture::from(guest.map(|_| inspect_container(docker, container))).await.transpose()?.flatten().and_then(|held| held.network_settings?.ports).unwrap_or_default();
        let bindings = held.into_values().flatten().flatten().filter_map(|binding| Some((binding.host_ip?, binding.host_port?)));
        let ported = |(address, port): (String, String)| port.parse::<u16>().map(|port| (address, port)).map_err(|source| DockerError::Ported { container: container.to_owned(), source });
        let published = bindings.map(ported).collect::<Result<Vec<_>, _>>()?;
        if let Some((lima, limactl)) = guest.filter(|_| !published.is_empty()) {
            let mut command = Command::new(&**limactl);
            command.env("LIMA_HOME", &**lima).args(["watch", "--json", GUEST]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
            let command_line = format!("{:?}", command.as_std());
            let mut child = command.spawn().map_err(|source| DockerError::Unrun { command: command_line.clone(), source })?;
            let watch_lines = BufReader::new(child.stdout.take().ok_or_else(|| DockerError::Unanswered { subject: container.to_owned() })?).lines();
            let watching = stream::try_unfold((watch_lines, child, command_line), async |(mut events, mut watch, line)| {
                if answered(&published).await? {
                    Ok(None)
                } else if events.next_line().await?.is_some() {
                    Ok(Some(((), (events, watch, line))))
                } else {
                    Err(DockerError::ended(line, watch.wait().await?, &[]))
                }
            });
            watching.try_collect::<()>().await
        } else {
            Ok(())
        }
    }
    if let Some(Gate { within, probe }) = &wanted.gate {
        let name = wanted.name.as_str();
        let begun = Instant::now();
        let ends = begun + Duration::from(*within);
        let unanswered = || DockerError::Unanswered { subject: name.to_owned() };
        let state = async || Ok::<_, DockerError>(inspect_container(docker, name).await?.and_then(|held| held.state).unwrap_or_default());
        let recorded = state().await?.started_at;
        let started = recorded.as_deref().map(str::parse::<Timestamp>).transpose().map_err(|source| DockerError::Started { container: name.to_owned(), source })?;
        let since = started.map(|at| format!("{}.{:09}", at.as_second(), at.subsec_nanosecond()));
        let filters = Some(HashMap::from([("container".to_owned(), vec![name.to_owned()]), ("event".to_owned(), ["start", "die"].map(str::to_owned).to_vec())]));
        let container_events = pin!(docker.events(Some(EventsOptions { since, filters, ..EventsOptions::default() })));
        let initial = (container_events, None, None, begun);
        let attempts = stream::unfold(Some(initial), async |pending| {
            let (mut events, cached_helper, last_failure, retry_at) = pending?;
            let attempt: Result<_, DockerError> = try {
                let held = state().await?;
                let run = match (held.running, held.restarting) {
                    (Some(true), Some(false) | None) => Some(held.started_at.ok_or_else(unanswered)?),
                    (Some(true), Some(true)) | (Some(false) | None, _) => None,
                };
                let trying = Instant::now();
                let due = run.as_ref().filter(|_| trying >= retry_at);
                let left = ends.saturating_duration_since(trying);
                let words = tried(probe, left);
                let (kept, at) = match (due, probe) {
                    (None, Probe::Exec(_) | Probe::Http(_) | Probe::Tcp(_)) => (cached_helper, None),
                    (Some(_), Probe::Exec(_)) => (cached_helper, Some(name.to_owned())),
                    (Some(run_since), Probe::Http(_) | Probe::Tcp(_)) => helped(docker, name, cached_helper, run_since.clone(), left).await?,
                };
                let outcome = match (due, at) {
                    (Some(_), Some(at)) => Some(tokio::time::timeout_at(ends, ran(docker, &at, &words)).await),
                    (Some(_), None) => Some(Ok(Ok(None))),
                    (None, _) => None,
                };
                let now = Instant::now();
                let fits = ends.checked_sub(now.duration_since(trying)).map(|latest| (now + begun.elapsed()).min(latest)).filter(|&fits| fits > now);
                let failed = |status, said| Unready::Failed { command: words.iter().join(" "), status, said: Some(said) };
                let outcome = match outcome.transpose() {
                    Ok(answer) => Ok(answer.transpose()?),
                    Err(elapsed) => Err(elapsed),
                };
                let progress = match (held.running, outcome, fits) {
                    (None | Some(false), _, _) => Break(Err(Unready::Exited)),
                    (Some(true), Ok(None), _) => Continue((retry_at, last_failure)),
                    (Some(true), Err(Elapsed { .. }), _) => Break(Err(last_failure.unwrap_or(Unready::Unprobed))),
                    (Some(true), Ok(Some(None)), _) => Continue((ends, last_failure)),
                    (Some(true), Ok(Some(Some((0, _)))), _) => Break(Ok(())),
                    (Some(true), Ok(Some(Some((status, said)))), Some(fits)) => Continue((fits, Some(failed(status, said)))),
                    (Some(true), Ok(Some(Some((status, said)))), None) => Break(Err(failed(status, said))),
                };
                let alarm = match (&progress, run) {
                    (Continue((next, _)), Some(_)) => Some(*next),
                    (Continue(_), None) => Some(ends),
                    (Break(_), _) => None,
                };
                let sleep = pin!(alarm.map(tokio::time::sleep_until));
                let wake = OptionFuture::from(sleep.as_pin_mut().map(|sleep| tokio::time::timeout_at(ends, future::select(events.try_next(), sleep)))).await;
                let progress = match (progress, wake) {
                    (Break(done), _) => Break(done),
                    (Continue((_, last)), Some(Err(Elapsed { .. }))) => Break(Err(last.unwrap_or(Unready::Unprobed))),
                    (Continue((_, last)), Some(Ok(Either::Left((read, _))))) => {
                        read.map_err(DockerError::from)?.ok_or_else(unanswered)?;
                        Continue((Instant::now(), last))
                    }
                    (Continue(next), Some(Ok(Either::Right(((), _)))) | None) => Continue(next),
                };
                (kept, progress)
            };
            Some(match attempt {
                Err(error) => (Some(Err(error)), None),
                Ok((retained_helper, Break(done))) => (Some(Ok((retained_helper, done))), None),
                Ok((retained_helper, Continue((next, last)))) => (None, Some((events, retained_helper, last, next))),
            })
        })
        .filter_map(core::future::ready);
        let (kept, gated) = pin!(attempts).next().await.ok_or_else(unanswered)??;
        let removed = match kept {
            Some((_, helper)) => discarded(docker, &helper).await,
            None => Ok(()),
        };
        Validated::from(gated.map_err(|reason| DockerError::Unready { name: name.to_owned(), reason })).map2(Validated::from(removed), |(), ()| ()).ok()?;
        let forwarding = tokio::time::timeout_at(ends, forwarded(docker, name)).await;
        Ok(forwarding.map_err(|Elapsed { .. }| DockerError::Unready { name: name.to_owned(), reason: Unready::Unforwarded }).flatten()?)
    } else {
        Ok(())
    }
}
