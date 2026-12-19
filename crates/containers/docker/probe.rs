use core::num::NonZero;
use core::time::Duration;
use std::io;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::models::{ContainerCreateResponse, ContainerInspectResponse, ContainerState, ExecConfig};
use bollard::query_parameters::LogsOptions;
use futures::{TryStreamExt, future};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::io::StreamReader;
use validated::Validated;
use zirbana_document::{Http, Probe, Ready};

use crate::container::{Gate, Wanted, helper};
use crate::convergence::{Change, discarded, inspect_container, warned};
use crate::endpoint::{Docker, Reach};
use crate::{DockerError, Unready};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PIN: &str = "quay.io/curl/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

pub const DIGEST: &str = zirbana_document::digest(PIN).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Change {
    #[must_use]
    pub fn needs_helper(&self) -> bool {
        let gate = match self {
            Self::Create(row) | Self::Recreate { wanted: row, .. } | Self::Start { wanted: row, .. } if row.started => row.gate.as_ref(),
            Self::Probe { gate, .. } => Some(gate.as_ref()),
            _ => None,
        };
        gate.is_some_and(|gate| matches!(gate.probe, Probe::Http(_) | Probe::Tcp(_)))
    }
}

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

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> { ready_at(docker, wanted, &wanted.name).await }

pub async fn ready_at(docker: &Docker, wanted: &Wanted, container: &str) -> Result<(), NEVec<DockerError>> {
    match &wanted.gate {
        Some(gate) => ready_for(docker, &wanted.name, container, gate).await,
        None => Ok(()),
    }
}

pub(crate) async fn ready_for(docker: &Docker, name: &str, container: &str, Gate { within, probe }: &Gate) -> Result<(), NEVec<DockerError>> {
    let window = Duration::from(*within);
    let ends = Instant::now() + window;
    let retry = window.min(Duration::from(Ready::within())) / 16;
    let forwards = matches!(docker.reach(), Reach::Guest { .. });
    let not_ready = |reason| DockerError::Unready { name: name.to_owned(), reason };
    let unanswered = || DockerError::Unanswered { subject: name.to_owned() };

    let mut probe_container: Option<String> = None;
    let mut last_failure = Unready::Unprobed;
    let mut restart = None;
    let gated = timeout_at(ends, async {
        let initial = inspect_container(docker, container).await?.ok_or_else(|| not_ready(Unready::Exited))?;
        let id = initial.id.ok_or_else(unanswered)?;
        let mut inspected = Some(initial.state.unwrap_or_default());
        let mut run = None;
        loop {
            let state = match inspected.take() {
                Some(state) => state,
                None => inspect_container(docker, &id).await?.and_then(|held| held.state).ok_or_else(|| not_ready(Unready::Exited))?,
            };
            match state {
                ContainerState { paused: Some(true), .. } => return Err(not_ready(Unready::Paused)),
                ContainerState { restarting: Some(true), exit_code, .. } => {
                    restart = initial.path.as_ref().zip(exit_code).map(|(command, status)| (command.clone(), status));
                }
                ContainerState { running: Some(true), started_at, .. } => {
                    let started = started_at.ok_or_else(unanswered)?;
                    if run.as_ref() != Some(&started) {
                        last_failure = Unready::Unprobed;
                        if let Some(helper) = &probe_container {
                            discarded(docker, helper).await?;
                            probe_container = None;
                        }
                        run = Some(started);
                    }
                    let left = ends.saturating_duration_since(Instant::now());
                    let words = tried(probe, left);
                    let at = match probe {
                        Probe::Exec(_) => Some(id.as_str()),
                        Probe::Http(_) | Probe::Tcp(_) => prepared(docker, &id, left, &mut probe_container).await?,
                    };
                    let attempt = match at {
                        Some(at) => ran(docker, at, &words).await?,
                        None => None,
                    };
                    match attempt {
                        Some((0, _)) => {
                            let current = inspect_container(docker, &id).await?.ok_or_else(|| not_ready(Unready::Exited))?;
                            let same_run =
                                current.state.as_ref().is_some_and(|active| active.running == Some(true) && active.restarting != Some(true) && active.paused != Some(true) && active.started_at == run);
                            if same_run {
                                if !forwards || forwarded(&id, &current).await? {
                                    return Ok(());
                                }
                                last_failure = Unready::Unforwarded;
                            }
                            inspected = current.state;
                        }
                        Some((status, said)) => {
                            restart = None;
                            last_failure = Unready::Failed { command: words.iter().join(" "), status, said: Some(said) };
                        }
                        None => {}
                    }
                }
                _ => return Err(not_ready(Unready::Exited)),
            }
            sleep(retry).await;
        }
    })
    .await;
    let gated = match (gated, restart) {
        (Ok(outcome), _) => outcome,
        (Err(_), None) => Err(not_ready(last_failure)),
        (Err(_), Some((command, status))) => {
            let options = LogsOptions { stderr: true, tail: "8".to_owned(), ..LogsOptions::default() };
            let output = docker.logs(container, Some(options)).map_ok(LogOutput::into_bytes).map_err(io::Error::other);
            let mut bytes = Vec::new();
            let mut reader = StreamReader::new(output).take(8192);
            let said = timeout(retry, reader.read_to_end(&mut bytes)).await.ok().and_then(Result::ok).filter(|&size| size > 0).map(|_| String::from_utf8_lossy(&bytes).trim_end().to_owned());
            Err(not_ready(Unready::Failed { command, status, said }))
        }
    };
    let removed = match probe_container {
        Some(id) => discarded(docker, &id).await,
        None => Ok(()),
    };
    Validated::from(gated).map2(Validated::from(removed), |(), ()| ()).ok()
}

async fn prepared<'held>(docker: &Docker, target: &str, left: Duration, held: &'held mut Option<String>) -> Result<Option<&'held str>, DockerError> {
    if held.is_none() {
        let ContainerCreateResponse { id, warnings } = docker.create_container(None, helper(target, left)).await?;
        warned(&id, warnings);
        *held = Some(id.clone());
        match docker.start_container(&id, None).await {
            Err(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) => {
                discarded(docker, &id).await?;
                *held = None;
            }
            started => drop(started?),
        }
    }
    Ok(held.as_deref())
}

async fn ran(docker: &Docker, container: &str, words: &NEVec<String>) -> Result<Option<(i64, String)>, DockerError> {
    let config = ExecConfig { attach_stdout: Some(true), attach_stderr: Some(true), cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() };
    let id = match docker.create_exec(container, config).await {
        Err(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) => return Ok(None),
        made => made?.id,
    };
    let unanswered = || DockerError::Unanswered { subject: container.to_owned() };
    let output = match docker.start_exec(&id, Some(StartExecOptions::default())).await {
        Err(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) => return Ok(None),
        Ok(StartExecResults::Attached { output, input: _ }) => output,
        Ok(StartExecResults::Detached) => return Err(unanswered()),
        Err(source) => return Err(source.into()),
    };
    let said = StreamBody::new(output.map_ok(|line| Frame::data(line.into_bytes()))).collect().await?.to_bytes();
    let status = docker.exit_status(&id).await?;
    Ok(Some((status, String::from_utf8_lossy(&said).trim_end().to_owned())))
}

async fn forwarded(id: &str, inspected: &ContainerInspectResponse) -> Result<bool, DockerError> {
    let expected = inspected.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
    let published = inspected.network_settings.as_ref().and_then(|network| network.ports.as_ref());
    let bindings = expected.into_iter().flatten().filter(|(port, _)| port.ends_with("/tcp")).flat_map(|(port, bindings)| {
        let configured = bindings.iter().flatten().count();
        let live = published.and_then(|published| published.get(port)).and_then(Option::as_ref).into_iter().flatten();
        live.map(Some).chain(core::iter::repeat_n(None, configured)).take(configured)
    });
    let reached = future::join_all(bindings.map(async |binding| {
        let Some((ip, port)) = binding.and_then(|binding| binding.host_ip.as_deref().zip(binding.host_port.as_deref())) else { return Ok(false) };
        let port = port.parse::<u16>().map_err(|source| DockerError::Ported { container: id.to_owned(), source })?;
        match TcpStream::connect((ip, port)).await {
            Ok(_) => Ok(true),
            Err(refused) if refused.kind() == io::ErrorKind::ConnectionRefused => Ok(false),
            Err(source) => Err(DockerError::Io(source)),
        }
    }))
    .await;
    reached.into_iter().try_fold(true, |all, result| Ok(all && result?))
}
