use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use bollard::errors::Error;
use bollard::models::{ContainerInspectResponse, ContainerState, ExecConfig, HealthStatusEnum};
use bollard::query_parameters::EventsOptions;
use futures::{StreamExt, future, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use validated::Validated;
use zirbana::process::{Http, Probe, Ready};

use crate::command::{ExecLimits, Temporary};
use crate::container::{Gate, Wanted, helper};
use crate::endpoint::{Docker, Reach};
use crate::errors::{DockerError, Unready};
use crate::project::{Label, labelled};
use crate::rollout::{Change, container_labels, inspect_container, named, physical};

static_toml::static_toml! {
    #[static_toml(auto_doc = false)]
    pub(crate) const IMAGES = include_toml!("images.toml");
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PIN: &str = IMAGES.curl;

pub const DIGEST: &str = zirbana::catalog::digest(PIN).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Change {
    #[must_use]
    pub fn needs_helper(&self) -> bool {
        let gate = match self {
            Self::Create(row) | Self::Recreate { wanted: row, .. } | Self::Start { wanted: row, .. } if row.started => row.gate.as_ref(),
            Self::Probe { gate, .. } => gate.as_ref(),
            _ => None,
        };
        gate.is_some_and(|gate| matches!(gate.probe, Probe::Http(_) | Probe::Tcp(_)))
    }
}

#[must_use]
pub fn tried(probe: &Probe<NonZero<u16>>, left: Duration) -> NEVec<String> {
    let whole_seconds = seconds(left);
    let worded = |program: &str, arguments: &[&str]| NEVec::from((program.to_owned(), arguments.iter().copied().map(str::to_owned).collect()));
    match probe {
        Probe::Exec(exec) => exec.clone(),
        Probe::Http(Http { port, path }) =>
            worded("curl", &["--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", &whole_seconds, &format!("http://localhost:{port}{}", path.as_ref())]),
        Probe::Tcp(port) => worded("sh", &["-c", r#"nc -z -w "$1" 127.0.0.1 "$2" || exec nc -z -w "$1" ::1 "$2""#, "probe", &seconds(left / 2), &port.to_string()]),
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
        let body = expiring_helper(network, window.saturating_mul(2))?;
        let helper = Temporary::create(self, body, None).await?;
        let outcome = async {
            self.start_container(helper.id(), None).await?;
            Ok::<_, DockerError>(self.reachable_from(helper.id(), endpoints, bound, window).await)
        }
        .await;
        Validated::from(outcome).map2(Validated::from(helper.close().await), |outcome, ()| outcome).ok()
    }

    pub async fn active_tcp_peers(&self, container: &str, port: Option<NonZero<u16>>) -> Result<BTreeSet<SocketAddr>, DockerError> {
        let argv = ["cat", "/proc/net/tcp", "/proc/net/tcp6"].map(str::to_owned).into();
        let output = self.output(container, ExecConfig { cmd: Some(argv), ..ExecConfig::default() }).await?;
        let invalid = || DockerError::SocketObservation { container: container.to_owned() };
        let table = core::str::from_utf8(&output).map_err(|_| invalid())?;
        table
            .lines()
            .filter(|line| !line.trim_start().starts_with("sl"))
            .filter_map(|line| {
                let fields = line.split_ascii_whitespace().next_chunk::<4>();
                match fields {
                    Ok([_, local, remote, "01"]) => Some((|| {
                        let (_, local) = local.split_once(':').ok_or_else(invalid)?;
                        let local = u16::from_str_radix(local, 16).map_err(|_| invalid())?;
                        let remote = parse_socket(remote).ok_or_else(invalid)?;
                        Ok(port.is_none_or(|port| port.get() == local).then_some(remote))
                    })()),
                    Ok(_) => None,
                    Err(_) => Some(Err(invalid())),
                }
            })
            .flatten_ok()
            .collect()
    }

    pub async fn reachable_from(&self, container: &str, endpoints: &BTreeSet<SocketAddr>, bound: NonZero<usize>, window: Duration) -> BTreeMap<SocketAddr, Result<(), DockerError>> {
        let deadline = Instant::now() + window;
        stream::iter(endpoints.iter().copied())
            .map(async |end| {
                let words = tcp_at(end, deadline.saturating_duration_since(Instant::now()));
                let config = ExecConfig { cmd: Some(words.into_iter().collect()), ..ExecConfig::default() };
                let result =
                    timeout_at(deadline, self.output(container, config)).await.map_err(|source| DockerError::TimedOut { subject: end.to_string(), source }).and_then(core::convert::identity).map(drop);
                (end, result)
            })
            .buffer_unordered(bound.get())
            .collect()
            .await
    }
}

fn expiring_helper(network: impl Into<String>, left: Duration) -> Result<bollard::models::ContainerCreateBody, DockerError> {
    let deadline = Timestamp::now().checked_add(SignedDuration::try_from(left)?)?;
    let mut body = helper(network, left);
    body.labels.get_or_insert_default().insert(Label::Deadline.to_string(), deadline.to_string());
    Ok(body)
}

fn parse_socket(value: &str) -> Option<SocketAddr> {
    let (address, port) = value.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let word = |hex: &[u8]| {
        let word = u32::from_str_radix(str::from_utf8(hex).ok()?, 16).ok()?;
        Some(cfg_select! {
            target_endian = "little" => word.to_le_bytes(),
            _ => word.to_be_bytes(),
        })
    };
    let address = match address.as_bytes() {
        bytes @ [_, _, _, _, _, _, _, _] => IpAddr::V4(Ipv4Addr::from(word(bytes)?)),
        bytes if bytes.len() == 32 => {
            let ([first, second, third, fourth], []) = bytes.as_chunks::<8>() else { return None };
            let words = [word(first)?, word(second)?, word(third)?, word(fourth)?];
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(words.as_flattened()).ok()?)).to_canonical()
        }
        _ => return None,
    };
    Some(SocketAddr::new(address, port))
}

pub(crate) fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

pub async fn ready(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> { ready_at(docker, wanted, &wanted.name).await }

pub async fn ready_at(docker: &Docker, wanted: &Wanted, container: &str) -> Result<(), NEVec<DockerError>> { wait_ready(docker, &wanted.name, container, wanted.gate.as_ref()).await }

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
    let stored = labelled(labels, Label::Probe).map(str::parse::<Ready<NonZero<u16>>>).transpose().map_err(|source| DockerError::ReadinessRecord { name: name.to_owned(), source })?;
    Ok(match stored {
        Some(Ready::Probe { within, probe }) => Some(Gate { within, probe }),
        Some(Ready::Notify) | None => None,
    })
}

pub(crate) async fn wait_ready(docker: &Docker, name: &str, container: &str, gate: Option<&Gate>) -> Result<(), NEVec<DockerError>> {
    let window = Duration::from(gate.map_or_else(Ready::within, |gate| gate.within));
    let ends = Instant::now() + window;
    let minimum = Duration::from_millis(50);
    let retry = (window.min(Duration::from(Ready::within())) / 16).max(minimum);
    let attempt = (window / 4).clamp(Duration::from_millis(250), Duration::from_secs(5));
    let since = Timestamp::now().to_string();
    let forwards = matches!(docker.reach(), Reach::Lima(_));
    let not_ready = |reason| DockerError::Unready { name: name.to_owned(), reason };
    let unanswered = || DockerError::Unanswered { subject: name.to_owned() };

    let mut probe_container: Option<Temporary> = None;
    let mut last_failure = Unready::Unprobed;
    let mut restart = None;
    let mut watched = None;
    let gated = timeout_at(ends, async {
        let inspect = async |address: &str| inspect_container(docker, address).await?.ok_or_else(|| not_ready(Unready::Exited));
        let mut observed = inspect(container).await?;
        let id = observed.id.clone().ok_or_else(unanswered)?;
        watched = Some(id.clone());
        let mut events = pin!(match docker.reach() {
            Reach::Machine(_) => None,
            Reach::Socket(_) | Reach::Lima(_) => {
                let options = EventsOptions {
                    since: Some(since),
                    filters: Some(HashMap::from([
                        ("container".to_owned(), vec![id.clone()]),
                        ("event".to_owned(), ["die", "destroy", "start", "stop", "restart", "pause", "unpause", "oom", "health_status"].map(str::to_owned).into()),
                    ])),
                    ..EventsOptions::default()
                };
                Some(docker.events(Some(options)).fuse())
            }
        });
        let mut delay = minimum;
        let mut wait = async || {
            let timer = pin!(sleep(delay));
            delay = delay.saturating_mul(2).min(retry);
            match events.as_mut().as_pin_mut() {
                None => timer.await,
                Some(mut stream) => match future::select(stream.next(), timer).await {
                    future::Either::Left((Some(Ok(_)), _)) | future::Either::Right(((), _)) => (),
                    future::Either::Left((None | Some(Err(_)), timer)) => timer.await,
                },
            }
        };
        let command = |inspected: &ContainerInspectResponse| inspected.path.as_deref().into_iter().chain(inspected.args.iter().flatten().map(String::as_str)).join(" ");
        let mut run = None;
        loop {
            match observed.state.as_ref() {
                Some(ContainerState { paused: Some(true), .. }) => return Err(not_ready(Unready::Paused)),
                Some(ContainerState { restarting: Some(true), exit_code, .. }) => {
                    restart = observed.path.as_ref().map(|_| command(&observed)).zip(*exit_code);
                }
                Some(ContainerState { running: Some(true), started_at, health, .. }) => {
                    restart = None;
                    if let Some(started) = started_at
                        && run.as_ref() != Some(started)
                    {
                        last_failure = Unready::Unprobed;
                        if let Some(helper) = probe_container.take() {
                            helper.close().await?;
                        }
                        run = Some(started.clone());
                    }
                    let passed = match gate {
                        None => {
                            let healthy =
                                health.as_ref().and_then(|report| report.status).is_none_or(|state| matches!(state, HealthStatusEnum::EMPTY | HealthStatusEnum::NONE | HealthStatusEnum::HEALTHY));
                            if !healthy
                                && let Some(last) = health.as_ref().and_then(|report| report.log.as_deref()).and_then(<[_]>::last)
                                && let Some(code) = last.exit_code.filter(|&exit| exit != 0)
                            {
                                let check = observed
                                    .config
                                    .as_ref()
                                    .and_then(|config| config.healthcheck.as_ref())
                                    .and_then(|config| config.test.as_deref())
                                    .map_or_else(|| "healthcheck".to_owned(), |test| test.join(" "));
                                let said = last.output.as_deref().map(|output| output.trim_end().to_owned()).filter(|text| !text.is_empty());
                                last_failure = Unready::Failed { command: check, status: code, said };
                            }
                            healthy
                        }
                        Some(Gate { probe, .. }) => {
                            if started_at.is_none() {
                                return Err(unanswered());
                            }
                            let left = ends.saturating_duration_since(Instant::now());
                            if left.is_zero() {
                                return Err(not_ready(core::mem::replace(&mut last_failure, Unready::Unprobed)));
                            }
                            let within = match probe {
                                Probe::Exec(_) => left,
                                Probe::Http(_) | Probe::Tcp(_) => left.min(attempt),
                            };
                            let words = tried(probe, within);
                            let at = match probe {
                                Probe::Exec(_) => Some(id.as_str()),
                                Probe::Http(_) | Probe::Tcp(_) => prepared(docker, &id, left, &mut probe_container).await?,
                            };
                            let result = future::OptionFuture::from(at.map(|at| ran(docker, at, &words, within))).await;
                            match result.transpose()?.flatten() {
                                Some((0, _)) => true,
                                Some((status, said)) => {
                                    last_failure = Unready::Failed { command: words.iter().join(" "), status, said: Some(said) };
                                    false
                                }
                                None => {
                                    if let Some(helper) = probe_container.take() {
                                        helper.close().await?;
                                    }
                                    false
                                }
                            }
                        }
                    };
                    if passed {
                        let refreshed = future::OptionFuture::from(gate.map(|_| inspect(&id))).await.transpose()?;
                        let current = refreshed.as_ref().unwrap_or(&observed);
                        let same_run = current
                            .state
                            .as_ref()
                            .is_some_and(|active| active.running == Some(true) && active.restarting != Some(true) && active.paused != Some(true) && active.started_at == *started_at);
                        if same_run {
                            if !forwards || forwarded(&id, current).await? {
                                return Ok(());
                            }
                            last_failure = Unready::Unforwarded;
                        } else if let Some(next) = refreshed {
                            observed = next;
                            continue;
                        }
                    }
                }
                Some(ContainerState { oom_killed: Some(true), .. }) => return Err(not_ready(Unready::OutOfMemory)),
                Some(ContainerState { exit_code: Some(status), .. }) => {
                    let said = docker.tail_logs(&id, 8, 8192, retry).await.ok().filter(|said| !said.is_empty());
                    return Err(not_ready(Unready::Failed { command: command(&observed), status: *status, said }));
                }
                _ => return Err(not_ready(Unready::Exited)),
            }
            wait().await;
            observed = inspect(&id).await?;
        }
    })
    .await;
    let gated = match (gated, restart.zip(watched)) {
        (Ok(outcome), _) => outcome,
        (Err(_), None) => Err(not_ready(last_failure)),
        (Err(_), Some(((command, status), id))) => {
            let said = docker.tail_logs(&id, 8, 8192, retry).await.ok().filter(|said| !said.is_empty());
            Err(not_ready(Unready::Failed { command, status, said }))
        }
    };
    let removed = match probe_container {
        Some(helper) => helper.close().await,
        None => Ok(()),
    };
    Validated::from(gated).map2(Validated::from(removed), |(), ()| ()).ok()
}

async fn prepared<'held>(docker: &Docker, target: &str, left: Duration, held: &'held mut Option<Temporary>) -> Result<Option<&'held str>, DockerError> {
    if held.is_none() {
        let created = held.insert(Temporary::create(docker, expiring_helper(format!("container:{target}"), left)?, None).await?);
        match docker.start_container(created.id(), None).await {
            Ok(_) => (),
            Err(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) => {
                if let Some(stale) = held.take() {
                    stale.close().await?;
                }
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(held.as_ref().map(Temporary::id))
}

async fn ran(docker: &Docker, container: &str, words: &NEVec<String>, within: Duration) -> Result<Option<(i64, String)>, DockerError> {
    let config = ExecConfig { cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() };
    match docker.capture(container, config, None, ExecLimits { within, bytes: 64 * 1024 }).await {
        Err(DockerError::Docker(Error::DockerResponseServerError { status_code: 404 | 409, message: _ }) | DockerError::TimedOut { .. }) => Ok(None),
        other => other.map(|result| {
            let said = [result.stderr.as_slice(), result.stdout.as_slice()].concat();
            Some((result.status, String::from_utf8_lossy(&said).trim_end().to_owned()))
        }),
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
        let Some(binding) = binding else { return Ok(false) };
        let Some(port) = binding.host_port.as_deref().filter(|port| !port.is_empty()) else { return Ok(false) };
        let ip = match binding.host_ip.as_deref().filter(|ip| !ip.is_empty()) {
            None => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Some(ip) => match ip.parse::<IpAddr>().map_err(|source| DockerError::ForwardAddress { container: id.to_owned(), source })? {
                IpAddr::V4(addr) if addr.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(addr) if addr.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                addr => addr,
            },
        };
        let port = port.parse::<u16>().map_err(|source| DockerError::Ported { container: id.to_owned(), source })?;
        if port == 0 {
            return Ok(false);
        }
        match timeout(Duration::from_millis(500), TcpStream::connect((ip, port))).await {
            Ok(Ok(_)) => Ok(true),
            Ok(Err(refused)) if refused.kind() == io::ErrorKind::AddrNotAvailable => Ok(!ip.is_loopback()),
            Ok(Err(refused)) if refused.kind() == io::ErrorKind::ConnectionRefused => Ok(false),
            Err(_) => Ok(false),
            Ok(Err(source)) => Err(DockerError::Io(source)),
        }
    }))
    .await;
    reached.into_iter().try_fold(true, |all, outcome| outcome.map(|ok| all && ok))
}
