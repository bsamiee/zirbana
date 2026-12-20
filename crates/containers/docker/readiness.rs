use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::{ContainerCreateResponse, ContainerInspectResponse, ContainerState, ExecConfig};
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::io::StreamReader;
use validated::Validated;
use zirbana_document::process::{Http, Probe, Ready};

use crate::container::{Gate, Wanted, helper};
use crate::rollout::{Change, container_labels, discarded, inspect_container, named, physical, warned};
use crate::endpoint::{Docker, Reach};
use crate::project::{Label, labelled};
use crate::error::{DockerError, Unready};

static_toml::static_toml! {
    #[static_toml(auto_doc = false)]
    pub(crate) const IMAGES = include_toml!("images.toml");
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PIN: &str = IMAGES.curl;

pub const DIGEST: &str = zirbana_document::catalog::digest(PIN).unwrap();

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
        Probe::Tcp(port) => tcp_at(SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())), left),
    }
}

fn tcp_at(address: SocketAddr, left: Duration) -> NEVec<String> {
    NEVec::from(("nc".to_owned(), ["-z".to_owned(), "-w".to_owned(), seconds(left), address.ip().to_string(), address.port().to_string()].into()))
}

impl Docker {
    pub async fn reachable(
        &self,
        network: &str,
        endpoints: &BTreeSet<SocketAddr>,
        bound: NonZero<usize>,
        window: Duration,
    ) -> Result<BTreeMap<SocketAddr, Result<(), DockerError>>, NEVec<DockerError>> {
        if endpoints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let body = helper(network, window.saturating_mul(2));
        let ContainerCreateResponse { id, warnings } = self.create_container(None, body).await.map_err(DockerError::from)?;
        warned(&id, warnings);
        let outcome = async {
            self.start_container(&id, None).await?;
            let deadline = Instant::now() + window;
            Ok::<_, DockerError>(
                stream::iter(endpoints.iter().copied())
                    .map(async |end| {
                        let config = ExecConfig { cmd: Some(tcp_at(end, deadline.saturating_duration_since(Instant::now())).into_iter().collect()), ..ExecConfig::default() };
                        let result = timeout_at(deadline, self.output(&id, config))
                            .await
                            .map_err(|source| DockerError::Io(io::Error::new(io::ErrorKind::TimedOut, source)))
                            .and_then(core::convert::identity)
                            .map(drop);
                        (end, result)
                    })
                    .buffer_unordered(bound.get())
                    .collect()
                    .await,
            )
        }
        .await;
        Validated::from(outcome).map2(Validated::from(discarded(self, &id).await), |outcome, ()| outcome).ok()
    }
}

pub(crate) fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> { ready_at(docker, wanted, &wanted.name).await }

pub async fn ready_at(docker: &Docker, wanted: &Wanted, container: &str) -> Result<(), NEVec<DockerError>> {
    match &wanted.gate {
        Some(gate) => ready_for(docker, &wanted.name, container, gate).await,
        None => wait_ready(docker, &wanted.name, container, None).await,
    }
}

pub(crate) async fn ready_for(docker: &Docker, name: &str, container: &str, gate: &Gate) -> Result<(), NEVec<DockerError>> { wait_ready(docker, name, container, Some(gate)).await }

pub async fn ready_existing(docker: &Docker, observed: &ContainerInspectResponse) -> Result<(), NEVec<DockerError>> {
    let name = named(observed).or(observed.id.as_deref()).unwrap_or("container");
    let id = physical(observed, name)?;
    let labels = container_labels(observed);
    let gate = recorded_gate(name, labels)?;
    if gate.is_none() && labelled(labels, Label::Readiness).is_some() {
        return Err(DockerError::Unready { name: name.to_owned(), reason: Unready::Unprobed }.into());
    }
    wait_ready(docker, name, id, gate.as_ref()).await
}

pub(crate) fn recorded_gate(name: &str, labels: Option<&HashMap<String, String>>) -> Result<Option<Gate>, DockerError> {
    let stored = labelled(labels, Label::Probe)
        .map(str::parse::<Ready<NonZero<u16>>>)
        .transpose()
        .map_err(|source| DockerError::Io(io::Error::new(io::ErrorKind::InvalidData, format!("stored readiness of {name}: {source}"))))?;
    Ok(match stored {
        Some(Ready::Probe { within, probe }) => Some(Gate { within, probe }),
        Some(Ready::Notify) | None => None,
    })
}

pub(crate) async fn wait_ready(docker: &Docker, name: &str, container: &str, gate: Option<&Gate>) -> Result<(), NEVec<DockerError>> {
    let window = Duration::from(gate.map_or_else(Ready::within, |gate| gate.within));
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
                    restart = None;
                    let Some(Gate { probe, .. }) = gate else {
                        if !forwards {
                            return Ok(());
                        }
                        let current = inspect_container(docker, &id).await?.ok_or_else(|| not_ready(Unready::Exited))?;
                        let same_run = current
                            .state
                            .as_ref()
                            .is_some_and(|active| active.running == Some(true) && active.restarting != Some(true) && active.paused != Some(true) && active.started_at == started_at);
                        if same_run && forwarded(&id, &current).await? {
                            return Ok(());
                        }
                        if same_run {
                            last_failure = Unready::Unforwarded;
                        }
                        inspected = current.state;
                        sleep(retry).await;
                        continue;
                    };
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
        let ContainerCreateResponse { id, warnings } = docker.create_container(None, helper(format!("container:{target}"), left)).await?;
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
    let config = ExecConfig { cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() };
    match docker.captured(container, config, Vec::new(), |said, frame| said.extend(frame.into_bytes())).await {
        Err(DockerError::Docker(Error::DockerResponseServerError { status_code: 404 | 409, message: _ })) => Ok(None),
        other => other.map(|(said, status, _)| Some((status, String::from_utf8_lossy(&said).trim_end().to_owned()))),
    }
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
        let ip = match ip.parse::<IpAddr>().map_err(|source| DockerError::ForwardAddress { container: id.to_owned(), source })? {
            IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            ip => ip,
        };
        let port = port.parse::<u16>().map_err(|source| DockerError::Ported { container: id.to_owned(), source })?;
        match TcpStream::connect((ip, port)).await {
            Ok(_) => Ok(true),
            Err(refused) if refused.kind() == io::ErrorKind::ConnectionRefused => Ok(false),
            Err(source) => Err(DockerError::Io(source)),
        }
    }))
    .await;
    let reached = reached.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(reached.into_iter().all(core::convert::identity))
}
