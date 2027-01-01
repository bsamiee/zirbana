use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{num::NonZero, ops::ControlFlow, pin::pin, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::{error::Report, io};

use bollard::models::{HealthConfig, HealthStatusEnum, HealthcheckResult, ImageConfig, PortSummaryTypeEnum};
use futures::future::{self, OptionFuture};
use futures::{FutureExt, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncWriteExt, copy};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use zirbana_service_manager::grpc_health;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandError, ExitStatus, line};

use super::commands::Commands;
use super::connections::{dial, seconds};
use super::specification::ContainerSpec;
use super::{Container, State, exit_code, recorded_exit, temporary};
use crate::client::{Docker, ProjectClient, pauses};
use crate::errors::{DockerError, NotReady, decode};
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
    pub(crate) fn recorded(project: &Project, container: &Container) -> Result<Self, DockerError> {
        let subject = format!("recorded probe of {}", container.name);
        let recorded = project.namespace.value(container.labels(), Label::Readiness).ok_or_else(|| DockerError::missing(&subject))?;
        decode(&subject, recorded.as_bytes())
    }

    pub(super) fn health(&self, stated: Option<&HealthConfig>) -> HealthConfig {
        const START_INTERVAL: Duration = Duration::from_millis(250);
        let stated = stated.cloned().unwrap_or_default();
        let nanoseconds = |duration: Duration| i64::try_from(duration.max(Duration::from_millis(1)).as_nanos()).unwrap_or(i64::MAX);
        let test = match &self.check {
            Some(Check::Command(command)) => Some(iter::once("CMD".to_owned()).chain(command.iter().cloned()).collect()),
            Some(Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_)) if stated.test.is_none() => return unchecked(),
            Some(Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_)) | None => stated.test,
        };
        let start_period = Some(stated.start_period.unwrap_or_else(|| nanoseconds(self.within)));
        let start_interval = Some(stated.start_interval.unwrap_or_else(|| nanoseconds(START_INTERVAL)));
        HealthConfig { test, start_period, start_interval, ..stated }
    }

    pub(super) fn selected_check<'stated>(&self, health: impl IntoIterator<Item = &'stated HealthConfig>, shell: Option<&[String]>) -> Option<Check> {
        let repeated = || {
            let test = health.into_iter().find_map(|health| health.test.as_deref().filter(|test| !test.is_empty()))?;
            repeated_check(test, shell).map(Check::Command)
        };
        self.check.clone().or_else(repeated).or_else(|| self.port.map(Check::Tcp))
    }

    fn longest_answer(&self) -> Duration { (self.within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5)) }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Returned {
    pub container: Container,
    pub refusal: Option<NotReady>,
}

impl Returned {
    fn require_ready(self, name: &str) -> Result<(), DockerError> { self.refusal.map_or(Ok(()), |reason| Err(DockerError::NotReady { name: name.to_owned(), reason })) }
}

pub(crate) struct Prober<'probe> {
    client: &'probe ProjectClient,
    probe: &'probe Probe,
    check: Option<Check>,
    helper: Option<temporary::Container>,
    seen: Option<(Option<Timestamp>, Instant)>,
}

impl<'probe> Prober<'probe> {
    pub(crate) async fn new(client: &'probe ProjectClient, probe: &'probe Probe, container: &Container) -> Result<Self, DockerError> {
        let config = container.inspection.config.as_ref();
        let check = probe.selected_check(config.and_then(|config| config.healthcheck.as_ref()), config.and_then(|config| config.shell.as_deref()));
        client.acquire_probe(check.as_ref()).await?;
        Ok(Self { client, probe, check, helper: None, seen: None })
    }

    pub(crate) async fn wait(&mut self, name: &str, container: Container) -> Result<(), DockerError> { self.until_ready(container, Duration::MAX).await?.require_ready(name) }

    pub(crate) async fn close(&mut self) {
        if let Some(Err(error)) = OptionFuture::from(self.helper.take().map(temporary::Container::close)).await {
            tracing::warn!(error = %Report::new(&error), "could not remove a probe's helper container, which ends with its connection");
        }
    }

    async fn until_ready(&mut self, mut container: Container, patience: Duration) -> Result<Returned, DockerError> {
        let (begun, within, mut last) = (Instant::now(), self.probe.within, NotReady::Unprobed);
        let asking = async {
            let mut pauses = pin!(pauses((within / 16).clamp(Duration::from_millis(50), Duration::from_secs(1))));
            loop {
                match self.look(&container, patience).await? {
                    ControlFlow::Break(ended) => break Ok(Some(ended)),
                    ControlFlow::Continue(NotReady::Unprobed) => (),
                    ControlFlow::Continue(reason) => last = reason,
                }
                if begun.elapsed() >= patience {
                    break Ok::<_, DockerError>(None);
                }
                pauses.next().await;
                let gone = || DockerError::NotReady { name: container.name.clone(), reason: NotReady::Exited { exit: None, output: None } };
                let current = self.client.container(&container.id).await?.ok_or_else(gone)?;
                if current.started != container.started {
                    self.close().await;
                }
                container = current;
            }
        };
        let ended = timeout(within, asking.boxed()).await.unwrap_or(Ok(None))?;
        let refusal = ended.unwrap_or(Err(last)).err().map(|reason| self.client.with_output(&container.id, reason));
        let refusal = OptionFuture::from(refusal).await;
        Ok(Returned { container, refusal })
    }

    async fn look(&mut self, container: &Container, patience: Duration) -> Result<ControlFlow<Result<(), NotReady>, NotReady>, DockerError> {
        match container.state {
            State::Running => (),
            State::Restarting(_) => return Ok(ControlFlow::Continue(container.ended())),
            State::Paused => return Ok(ControlFlow::Break(Err(NotReady::Paused))),
            State::Created | State::Refused(_) | State::Exited(_) | State::Removing(_) | State::Dead(_) => return Ok(ControlFlow::Break(Err(container.ended()))),
        }
        let answer = match self.ask(container, patience).await {
            Ok(Ok(())) if (self.check.is_some() || !self.probe.min_ready.is_zero()) && self.has_ended(container).await? => Err(NotReady::Unprobed),
            Ok(Ok(())) if self.client.host().is_virtual => published(container, self.probe.longest_answer()).await?,
            Err(error) if matches!(error.status(), Some(404 | 409)) || matches!(error, DockerError::TimedOut { .. }) || self.has_ended(container).await? => {
                tracing::debug!(container = container.name, error = %Report::new(&error), "a probe got no answer");
                self.close().await;
                Err(NotReady::Unprobed)
            }
            answer => answer?,
        };
        Ok(answer.map_or_else(ControlFlow::Continue, |()| ControlFlow::Break(Ok(()))))
    }

    async fn has_ended(&self, container: &Container) -> Result<bool, DockerError> {
        Ok(self.client.container(&container.id).await?.filter(Container::is_running).is_none_or(|current| current.started != container.started))
    }

    fn has_lasted(&mut self, container: &Container, patience: Duration) -> bool {
        let since = match self.seen {
            Some((started, since)) if started == container.started => since,
            Some(_) | None => self.seen.insert((container.started, Instant::now())).1,
        };
        let min_ready = self.probe.min_ready;
        since.elapsed() >= min_ready || patience < self.probe.within && container.has_run_for(min_ready, Timestamp::now())
    }

    async fn ask(&mut self, container: &Container, patience: Duration) -> Result<Result<(), NotReady>, DockerError> {
        let (client, limit) = (self.client, self.probe.longest_answer());
        let server = async |port: &NonZero<u16>| client.probe_address(container).await.map(|address| SocketAddr::new(address, port.get()));
        let command = match &self.check {
            None => return Ok(self.has_lasted(container, patience).ok_or(NotReady::Unprobed)),
            Some(Check::Command(words)) => {
                let health = container.inspection.state.as_ref().and_then(|state| state.health.as_ref());
                return match health.filter(|health| health.status == Some(HealthStatusEnum::STARTING)) {
                    Some(starting) => Ok(Err(starting.log.as_ref().and_then(|log| failure(container, words, log.last()?)).unwrap_or(NotReady::Unprobed))),
                    None => ask_command(client.commands(&container.id), words).await,
                };
            }
            Some(Check::Grpc { port, service }) => {
                let (server, service) = (server(port).await?, service.clone());
                return ask_grpc(self.helper(container).await?.commands(), server, service.as_deref(), limit).await;
            }
            Some(Check::Http { port, path }) => fetch(server(port).await?, path, limit),
            Some(Check::Tcp(port)) => dial(server(port).await?, limit),
        };
        ask_command(self.helper(container).await?.commands(), &command).await
    }

    async fn helper(&mut self, container: &Container) -> Result<&temporary::Container, DockerError> {
        match &mut self.helper {
            Some(helper) => Ok(helper),
            slot => Ok(slot.insert(temporary::Container::beside(self.client, &container.id).await?)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Container {
    pub(crate) fn has_run_for(&self, time: Duration, now: Timestamp) -> bool {
        self.started.is_some_and(|started| Duration::try_from(now.duration_since(started)).is_ok_and(|running| running >= time))
    }

    pub(crate) fn ended(&self) -> NotReady { NotReady::Exited { exit: self.inspection.state.as_ref().map(recorded_exit), output: None } }
}

impl ProjectClient {
    pub async fn wait_ready(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> {
        let current = self.container(container).await?.ok_or_else(|| DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Exited { exit: None, output: None } })?;
        self.ready_within(&spec.probe, current, Duration::MAX).await?.require_ready(&spec.name)
    }

    pub async fn wait_ready_as_recorded(&self, container: &Container) -> Result<(), DockerError> {
        self.ready_within(&Probe::recorded(&self.project, container)?, container.clone(), Duration::MAX).await?.require_ready(&container.name)
    }

    pub async fn readiness(&self, container: &Container) -> Result<Option<NotReady>, DockerError> {
        self.ready_within(&Probe::recorded(&self.project, container)?, container.clone(), Duration::ZERO).await.map(|asked| asked.refusal)
    }

    pub(crate) async fn ready_within(&self, probe: &Probe, container: Container, patience: Duration) -> Result<Returned, DockerError> {
        let mut prober = Prober::new(self, probe, &container).await?;
        let returned = prober.until_ready(container, patience).boxed().await;
        prober.close().await;
        returned
    }

    async fn probe_address(&self, container: &Container) -> Result<IpAddr, DockerError> {
        let owner = container.inspection.host_config.as_ref().and_then(|host| host.network_mode.as_deref()?.strip_prefix("container:"));
        if let Some(owner) = owner
            && let Some(owner) = self.container(owner).await?
        {
            return Box::pin(self.probe_address(&owner)).await;
        }
        let networks = container.inspection.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
        let names = iter::once(self.project.network().name).chain(networks.into_iter().flat_map(HashMap::keys).sorted().cloned());
        Ok(names.flat_map(|network| container.addresses(&network)).next().unwrap_or(Ipv4Addr::LOCALHOST.into()))
    }
}

impl Docker {
    pub(crate) async fn with_output(&self, container: &str, refusal: NotReady) -> NotReady {
        let reading = async || self.tail_logs(container, 8, Duration::from_secs(5)).await.ok();
        match refusal {
            NotReady::Exited { exit, output: None } => NotReady::Exited { exit, output: reading().await },
            NotReady::Failed(refused) if refused.diagnostic.is_empty() => NotReady::Failed(CommandError { diagnostic: reading().await.unwrap_or_default(), ..refused }),
            refusal => refusal,
        }
    }

    pub(super) async fn acquire_probe(&self, check: Option<&Check>) -> Result<(), DockerError> {
        match check {
            Some(Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_)) => self.acquire(&temporary::IMAGES.curl, None).await.map(drop),
            Some(Check::Command(_)) | None => Ok(()),
        }
    }
}

pub fn check(image: &ImageConfig) -> Option<Check> { repeated_check(image.healthcheck.as_ref()?.test.as_deref()?, image.shell.as_deref()).map(Check::Command) }

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn failure(container: &Container, words: &NEVec<String>, check: &HealthcheckResult) -> Option<NotReady> {
    let started = check.start.as_deref()?.parse::<Timestamp>().ok()?;
    let refused = CommandError { command: line(words), status: ExitStatus::Exited(exit_code(check.exit_code?)), diagnostic: check.output.as_deref().unwrap_or_default().trim_end().to_owned() };
    (started >= container.started?).then_some(NotReady::Failed(refused))
}

async fn ask_command(commands: Commands<'_>, words: impl IntoIterator<Item: AsRef<str>>) -> Result<Result<(), NotReady>, DockerError> {
    const EACH_END: NonZero<usize> = NonZero::new(1 << 11).unwrap();
    let (mut asked, mut printed) = (commands.open(words).await?, Capture::new(EACH_END));
    asked.shutdown().await?;
    match copy(&mut asked, &mut printed).await.map_err(DockerError::from) {
        Err(DockerError::Exited { source: CommandError { command, status, diagnostic }, .. }) => {
            printed.push(diagnostic.as_bytes());
            let diagnostic = String::from_utf8_lossy_owned(printed.finish().into()).trim_end().to_owned();
            Ok(Err(NotReady::Failed(CommandError { command, status, diagnostic })))
        }
        answered => answered.map(|_| Ok(())),
    }
}

async fn ask_grpc(commands: Commands<'_>, server: SocketAddr, service: Option<&str>, limit: Duration) -> Result<Result<(), NotReady>, DockerError> {
    let dialed = commands.open(["nc", &server.ip().to_string(), &server.port().to_string()]).await?;
    let answered = timeout(limit, grpc_health(dialed, service)).await.map_err(|_| format!("it gave no answer within {}s", seconds(limit)));
    let served = answered.and_then(|health| health.map_err(|refused| Report::new(refused).to_string()));
    Ok(served.map_err(|reason| NotReady::Unhealthy { server, reason }))
}

fn fetch(server: SocketAddr, path: &str, limit: Duration) -> Vec<String> {
    let url = format!("http://{server}{path}");
    ["curl", "--globoff", "--fail-with-body", "--silent", "--show-error", "--max-time", &seconds(limit), &url].map(str::to_owned).into()
}

async fn published(container: &Container, limit: Duration) -> Result<Result<(), NotReady>, DockerError> {
    let ports = container.served().filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP);
    let dialed = ports.filter_map(|published| Some((published.container, published.socket()?))).map(async |(container, socket)| {
        let is_accepted = accepts(socket, limit).await?;
        Ok::<_, DockerError>((!is_accepted).then_some(container))
    });
    let silent = future::join_all(dialed).await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeSet<_>, _>>()?;
    Ok(silent.is_empty().ok_or(NotReady::Unpublished(silent)))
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::supervision::Check;
