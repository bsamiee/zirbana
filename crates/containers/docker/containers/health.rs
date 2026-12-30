use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{num::NonZero, pin::pin, time::Duration};
use std::{collections::BTreeSet, error::Report, io};

use bollard::models::{ExecConfig, HealthConfig, HealthStatusEnum, HealthcheckResult, ImageConfig, PortSummaryTypeEnum};
use futures::{FutureExt, StreamExt, future, future::OptionFuture};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout};
use zirbana_service_manager::grpc_health;
use zirbana_terminal::process::line;

use super::attachment::Attached;
use super::connections::{dial, seconds};
use super::specification::ContainerSpec;
use super::{Container, Exit, State, exec::Limits, exit_code, temporary};
use crate::client::{Docker, Host, pauses};
use crate::errors::{DockerError, NotReady, decode};
use crate::output::capture_trimmed;
use crate::ownership::{Label, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub check: Option<Check> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<NonZero<u16>> = None,
    pub within: Duration = Duration::from_mins(1),
    #[serde(default, skip_serializing_if = "Duration::is_zero")]
    pub min_ready: Duration = Duration::ZERO,
}

impl Probe {
    const RETRY: Duration = Duration::from_millis(250);

    pub(crate) fn recorded(project: &Project, container: &Container) -> Result<Self, DockerError> {
        let subject = format!("recorded probe of {}", container.name);
        let recorded = project.namespace.value(container.labels(), Label::Readiness).ok_or_else(|| DockerError::missing(&subject))?;
        decode(&subject, recorded.as_bytes())
    }

    pub(super) fn health(&self, stated: Option<&HealthConfig>) -> HealthConfig {
        let stated = stated.cloned().unwrap_or_default();
        let nanoseconds = |duration: Duration| i64::try_from(duration.max(Duration::from_millis(1)).as_nanos()).unwrap_or(i64::MAX);
        let test = match &self.check {
            Some(Check::Command(command)) => Some(iter::once("CMD".to_owned()).chain(command.iter().cloned()).collect()),
            Some(Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_)) if stated.test.is_none() => return unchecked(),
            Some(Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_)) | None => stated.test,
        };
        let start_period = Some(stated.start_period.unwrap_or_else(|| nanoseconds(self.within)));
        let start_interval = Some(stated.start_interval.unwrap_or_else(|| nanoseconds(Self::RETRY)));
        HealthConfig { test, start_period, start_interval, ..stated }
    }

    pub(super) fn selected_check<'stated>(&self, health: impl IntoIterator<Item = &'stated HealthConfig>, shell: Option<&[String]>) -> Option<Check> {
        let repeated = || {
            let test = health.into_iter().find_map(|health| health.test.as_deref().filter(|test| !test.is_empty()))?;
            repeated_check(test, shell).map(Check::Command)
        };
        self.check.clone().or_else(repeated).or_else(|| self.port.map(Check::Tcp))
    }

    fn longest_pause(&self) -> Duration { (self.within / 16).clamp(Duration::from_millis(50), Duration::from_secs(1)) }

    fn longest_answer(&self) -> Duration { (self.within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5)) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readiness {
    pub started: Option<Timestamp>,
    pub refusal: Option<NotReady>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Returned {
    pub container: Container,
    pub refusal: Option<NotReady>,
}

enum Evidence {
    Ready,
    Pending(Option<NotReady>),
    Failed(NotReady),
    Final(NotReady),
}

impl Evidence {
    fn refusal(self) -> Option<NotReady> {
        match self {
            Self::Ready => None,
            Self::Pending(reason) => Some(reason.unwrap_or(NotReady::Unprobed)),
            Self::Failed(reason) | Self::Final(reason) => Some(reason),
        }
    }
}

enum Recorded {
    Ignored,
    After(Option<String>),
    Current,
}

pub(crate) struct Prober<'probe> {
    docker: &'probe Docker,
    project: &'probe Project,
    probe: &'probe Probe,
    check: Option<Check>,
    recorded: Recorded,
    helper: Option<temporary::Container>,
    seen: Option<(Option<Timestamp>, Instant)>,
}

impl<'probe> Prober<'probe> {
    pub(crate) async fn new(docker: &'probe Docker, project: &'probe Project, probe: &'probe Probe, container: &Container) -> Result<Self, DockerError> {
        let config = container.inspection.config.as_ref();
        let check = probe.selected_check(config.and_then(|config| config.healthcheck.as_ref()), config.and_then(|config| config.shell.as_deref()));
        docker.acquire_probe(check.as_ref()).await?;
        Ok(Self { docker, project, probe, check, recorded: Recorded::Ignored, helper: None, seen: None })
    }

    pub(crate) async fn wait(&mut self, name: &str, container: Container) -> Result<(), DockerError> {
        let (id, mut last) = (container.id.clone(), NotReady::Unprobed);
        self.recorded = Recorded::After(last_check(&container).and_then(|check| check.start.clone()));
        let waited = timeout(self.probe.within, self.until_ready(name, container, &mut last, Duration::MAX).boxed()).await;
        match waited.map_or(Ok(false), |waited| waited.map(|(_, is_ready)| is_ready)) {
            Ok(true) => Ok(()),
            Ok(false) => Err(DockerError::NotReady { name: name.to_owned(), reason: self.docker.with_output(&id, self.probe, last).await }),
            Err(refused) => Err(self.explained(&id, refused).await),
        }
    }

    async fn wait_within(&mut self, container: Container, patience: Duration) -> Result<Returned, DockerError> {
        let (id, name, mut last) = (container.id.clone(), container.name.clone(), NotReady::Unprobed);
        self.recorded = Recorded::Current;
        match self.until_ready(&name, container, &mut last, patience).boxed().await {
            Ok((container, true)) => Ok(Returned { container, refusal: None }),
            Ok((container, false)) => Ok(Returned { container, refusal: Some(self.docker.with_output(&id, self.probe, last).await) }),
            Err(refused) => Err(self.explained(&id, refused).await),
        }
    }

    async fn explained(&self, id: &str, error: DockerError) -> DockerError {
        match error {
            DockerError::NotReady { name, reason } => DockerError::NotReady { name, reason: self.docker.with_output(id, self.probe, reason).await },
            error => error,
        }
    }

    async fn until_ready(&mut self, name: &str, mut container: Container, last: &mut NotReady, patience: Duration) -> Result<(Container, bool), DockerError> {
        let (refused, begun) = (|reason| DockerError::NotReady { name: name.to_owned(), reason }, Instant::now());
        let mut pauses = pin!(pauses(self.probe.longest_pause()));
        loop {
            let pause = match self.look(&container).await? {
                Evidence::Ready => break Ok((container, true)),
                Evidence::Final(reason) => break Err(refused(reason)),
                Evidence::Pending(reason) => {
                    reason.into_iter().for_each(|reason| *last = reason);
                    Some(Probe::RETRY)
                }
                Evidence::Failed(reason) => {
                    *last = reason;
                    None
                }
            };
            if begun.elapsed() >= patience {
                break Ok((container, false));
            }
            match pause {
                Some(pause) => sleep(pause).await,
                None => pauses.next().await.unwrap_or_default(),
            }
            let current = self.docker.container(&container.id).await?.ok_or_else(|| refused(NotReady::Exited { exit: None, output: None }))?;
            if current.started != container.started {
                self.close().await;
            }
            container = current;
        }
    }

    async fn look(&mut self, container: &Container) -> Result<Evidence, DockerError> {
        match container.state {
            State::Running => (),
            State::Paused => return Ok(Evidence::Final(NotReady::Paused)),
            State::Restarting(_) => return Ok(Evidence::Failed(container.ended())),
            State::Created | State::Refused(_) | State::Exited(_) | State::Removing(_) | State::Dead(_) => return Ok(Evidence::Final(container.ended())),
        }
        match self.ask(container).await {
            Ok(Evidence::Ready) if (self.check.is_some() || !self.probe.min_ready.is_zero()) && self.has_ended(container).await? => Ok(Evidence::Pending(None)),
            Ok(Evidence::Ready) if matches!(self.docker.host(), Host::VirtualMachine(_)) => published(container, self.probe.longest_answer()).await,
            Err(error) if matches!(error.status(), Some(404 | 409)) || matches!(error, DockerError::TimedOut { .. }) || self.has_ended(container).await? => {
                tracing::debug!(container = container.name, error = %Report::new(&error), "a probe got no answer");
                self.close().await;
                Ok(Evidence::Pending(None))
            }
            asked => asked,
        }
    }

    async fn has_ended(&self, container: &Container) -> Result<bool, DockerError> {
        Ok(self.docker.container(&container.id).await?.filter(Container::is_running).is_none_or(|current| current.started != container.started))
    }

    fn has_lasted(&mut self, container: &Container) -> bool {
        let since = match self.seen {
            Some((started, since)) if started == container.started => since,
            Some(_) | None => self.seen.insert((container.started, Instant::now())).1,
        };
        let min_ready = self.probe.min_ready;
        since.elapsed() >= min_ready || container.has_run_for(min_ready, Timestamp::now())
    }

    async fn ask(&mut self, container: &Container) -> Result<Evidence, DockerError> {
        let (docker, project, limit) = (self.docker, self.project, self.probe.longest_answer());
        let server = async |port: &NonZero<u16>| docker.probe_address(project, container).await.map(|address| SocketAddr::new(address, port.get()));
        let command = match &self.check {
            None => return Ok(if self.has_lasted(container) { Evidence::Ready } else { Evidence::Pending(None) }),
            Some(Check::Command(words)) => return self.ask_docker(container, words).await,
            Some(Check::Grpc { port, service }) => {
                let (server, service) = (server(port).await?, service.clone());
                return docker.probe_grpc(self.helper(container).await?.id(), server, service.as_deref(), limit).await;
            }
            Some(Check::Http { port, path }) => fetch(server(port).await?, path, limit),
            Some(Check::Tcp(port)) => dial(server(port).await?, limit),
        };
        docker.run_probe_command(self.helper(container).await?.id(), command).await
    }

    async fn ask_docker(&self, container: &Container, words: &NEVec<String>) -> Result<Evidence, DockerError> {
        let health = container.inspection.state.as_ref().and_then(|state| state.health.as_ref()?.status);
        let failure = |check: &HealthcheckResult| {
            let output = check.output.as_deref().map(|output| output.trim_end().to_owned());
            Some(NotReady::Failed { command: line(words), status: exit_code(check.exit_code?), output })
        };
        let asking = async || self.docker.run_probe_command(&container.id, words.iter().cloned().collect()).await;
        match (&self.recorded, health, last_check(container)) {
            (Recorded::After(_) | Recorded::Current, Some(HealthStatusEnum::STARTING), last) => Ok(Evidence::Pending(last.and_then(failure))),
            (Recorded::After(earlier), _, Some(last)) if last.exit_code == Some(0) && last.start != *earlier => Ok(Evidence::Ready),
            (Recorded::Current, _, Some(last)) if last.exit_code == Some(0) => Ok(Evidence::Ready),
            (Recorded::Current, _, Some(last)) => Ok(failure(last).map_or(Evidence::Pending(None), Evidence::Failed)),
            (Recorded::Current, _, None) => timeout(self.probe.longest_answer(), asking()).await.unwrap_or(Ok(Evidence::Pending(None))),
            (Recorded::Ignored | Recorded::After(_), ..) => asking().await,
        }
    }

    async fn helper(&mut self, container: &Container) -> Result<&temporary::Container, DockerError> {
        match &mut self.helper {
            Some(helper) => Ok(helper),
            slot => Ok(slot.insert(temporary::Container::in_network(self.docker, &self.project.namespace, format!("container:{}", container.id)).await?)),
        }
    }

    pub(crate) async fn close(&mut self) {
        if let Some(Err(error)) = OptionFuture::from(self.helper.take().map(temporary::Container::close)).await {
            tracing::warn!(error = %Report::new(&error), "could not remove a probe's helper container, which ends with its connection");
        }
    }
}

impl Container {
    pub(crate) fn has_run_for(&self, time: Duration, now: Timestamp) -> bool {
        self.started.is_some_and(|started| Duration::try_from(now.duration_since(started)).is_ok_and(|running| running >= time))
    }

    pub(crate) fn ended(&self) -> NotReady { NotReady::Exited { exit: self.inspection.state.as_ref().map(Exit::from), output: None } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn wait_ready(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> {
        let current = self.container(container).await?.ok_or_else(|| DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Exited { exit: None, output: None } })?;
        self.wait_probe(&spec.project, &spec.name, current, &spec.probe).boxed().await
    }

    pub async fn wait_ready_as_recorded(&self, project: &Project, container: &Container) -> Result<(), DockerError> {
        self.wait_probe(project, &container.name, container.clone(), &Probe::recorded(project, container)?).boxed().await
    }

    pub(crate) async fn ready_within(&self, project: &Project, probe: &Probe, container: Container, patience: Duration) -> Result<Returned, DockerError> {
        let mut prober = Prober::new(self, project, probe, &container).await?;
        let waited = prober.wait_within(container, patience.min(probe.within)).await;
        prober.close().await;
        waited
    }

    pub async fn readiness(&self, project: &Project, container: &Container) -> Result<Readiness, DockerError> {
        let probe = Probe::recorded(project, container)?;
        let mut prober = Prober::new(self, project, &probe, container).await?;
        let looked = timeout(probe.within, prober.look(container).boxed()).await;
        prober.close().await;
        let refusal = looked.map_or(Ok(Some(NotReady::Unprobed)), |evidence| evidence.map(Evidence::refusal))?;
        Ok(Readiness { started: container.started, refusal: OptionFuture::from(refusal.map(|refusal| self.with_output(&container.id, &probe, refusal))).await })
    }

    pub(super) async fn acquire_probe(&self, check: Option<&Check>) -> Result<(), DockerError> {
        match check {
            Some(Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_)) => self.acquire(&temporary::IMAGES.curl, None).await.map(drop),
            Some(Check::Command(_)) | None => Ok(()),
        }
    }

    async fn wait_probe(&self, project: &Project, name: &str, container: Container, probe: &Probe) -> Result<(), DockerError> {
        let mut prober = Prober::new(self, project, probe, &container).await?;
        let waited = prober.wait(name, container).await;
        prober.close().await;
        waited
    }

    pub(crate) async fn with_output(&self, container: &str, probe: &Probe, refusal: NotReady) -> NotReady {
        let reading = async || self.tail_logs(container, 8, Limits { within: probe.longest_answer(), bytes: 8192, .. }).await.ok();
        match refusal {
            NotReady::Exited { exit, output: None } => NotReady::Exited { exit, output: reading().await },
            NotReady::Failed { command, status, output: None } => NotReady::Failed { command, status, output: reading().await },
            refusal => refusal,
        }
    }

    async fn run_probe_command(&self, container: &str, words: Vec<String>) -> Result<Evidence, DockerError> {
        let command = line(&words);
        let Attached { id, output, .. } = self.attach_exec(container, ExecConfig { cmd: Some(words), ..ExecConfig::default() }).await?;
        let output = capture_trimmed(output, 4096).await?;
        Ok(match self.exit_status(&id).await? {
            0 => Evidence::Ready,
            status => Evidence::Failed(NotReady::Failed { command, status, output: Some(output) }),
        })
    }

    async fn probe_grpc(&self, helper: &str, server: SocketAddr, service: Option<&str>, limit: Duration) -> Result<Evidence, DockerError> {
        let command = vec!["nc".to_owned(), server.ip().to_string(), server.port().to_string()];
        let attached = self.attach_exec(helper, ExecConfig { attach_stdin: Some(true), cmd: Some(command), ..ExecConfig::default() }).await?;
        let reason = match timeout(limit, grpc_health(attached.into_stream(), service)).await {
            Ok(Ok(())) => return Ok(Evidence::Ready),
            Ok(Err(refused)) => Report::new(refused).to_string(),
            Err(_) => format!("it gave no answer within {}s", seconds(limit)),
        };
        Ok(Evidence::Failed(NotReady::Unhealthy { server, reason }))
    }

    async fn probe_address(&self, project: &Project, container: &Container) -> Result<IpAddr, DockerError> {
        let owner = container.inspection.host_config.as_ref().and_then(|host| host.network_mode.as_deref()?.strip_prefix("container:"));
        if let Some(owner) = owner
            && let Some(owner) = self.container(owner).await?
        {
            return Box::pin(self.probe_address(project, &owner)).await;
        }
        let networks = container.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
        let endpoint = networks.and_then(|networks| networks.get(&project.network().name).or_else(|| networks.iter().min_by_key(|(name, _)| *name).map(|(_, endpoint)| endpoint)));
        let stated = endpoint.and_then(|endpoint| [&endpoint.ip_address, &endpoint.global_ipv6_address].into_iter().flatten().find(|text| !text.is_empty()));
        let malformed = |source| DockerError::malformed(format!("address of container {}", container.name), source);
        stated.map_or(Ok(Ipv4Addr::LOCALHOST.into()), |text| text.parse::<IpAddr>().map_err(malformed))
    }
}

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn fetch(server: SocketAddr, path: &str, limit: Duration) -> Vec<String> {
    let url = format!("http://{server}{path}");
    ["curl", "--globoff", "--fail-with-body", "--silent", "--show-error", "--max-time", &seconds(limit), &url].map(str::to_owned).into()
}

async fn published(container: &Container, limit: Duration) -> Result<Evidence, DockerError> {
    let ports = container.served().filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP);
    let dialed = ports.filter_map(|published| Some((published.container, published.socket()?))).map(async |(container, socket)| {
        let is_accepted = accepts(socket, limit).await?;
        Ok::<_, DockerError>((!is_accepted).then_some(container))
    });
    let silent = future::join_all(dialed).await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeSet<_>, _>>()?;
    Ok(if silent.is_empty() { Evidence::Ready } else { Evidence::Failed(NotReady::Unpublished(silent)) })
}

async fn accepts(published: SocketAddr, limit: Duration) -> Result<bool, DockerError> {
    let address = match published.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    match timeout(limit, TcpStream::connect((address, published.port()))).await {
        Ok(Ok(_)) => Ok(true),
        Ok(Err(refused)) if refused.kind() == io::ErrorKind::AddrNotAvailable => Ok(!address.is_loopback()),
        Ok(Err(refused)) if refused.kind() != io::ErrorKind::ConnectionRefused => Err(refused.into()),
        Ok(Err(_)) | Err(_) => Ok(false),
    }
}

#[must_use]
pub fn check(image: &ImageConfig) -> Option<Check> { repeated_check(image.healthcheck.as_ref()?.test.as_deref()?, image.shell.as_deref()).map(Check::Command) }

fn repeated_check(test: &[String], shell: Option<&[String]>) -> Option<NEVec<String>> {
    match test {
        [kind, command @ ..] if kind == "CMD" => NEVec::try_from_slice(command),
        [kind, script @ ..] if kind == "CMD-SHELL" => {
            let shell = shell.filter(|shell| !shell.is_empty()).map_or_else(|| ["/bin/sh", "-c"].map(str::to_owned).into(), <[String]>::to_vec);
            NEVec::try_from_vec(shell.into_iter().chain(script.iter().cloned()).collect())
        }
        _ => None,
    }
}

fn last_check(container: &Container) -> Option<&HealthcheckResult> {
    let last = container.inspection.state.as_ref()?.health.as_ref()?.log.as_ref()?.last()?;
    (last.start.as_deref()?.parse::<Timestamp>().ok()? >= container.started?).then_some(last)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::supervision::Check;
