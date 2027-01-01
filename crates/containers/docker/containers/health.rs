use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::{num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::{error::Report, io::ErrorKind};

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
use zirbana_service_manager::CheckError;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandError, ExitStatus, line};

use super::commands::Commands;
use super::connections::dial;
use super::{Container, State, exit_code, recorded_exit, temporary};
use crate::client::{Docker, ProjectClient, pauses};
use crate::errors::{DockerError, NotReady};
use crate::ownership::Label;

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

pub(crate) struct Prober<'client> {
    client: &'client ProjectClient,
    probe: Probe,
    check: Option<Check>,
    helper: Option<temporary::Container>,
    since: Instant,
}

impl<'client> Prober<'client> {
    pub(crate) async fn new(client: &'client ProjectClient, container: &Container) -> Result<Self, DockerError> {
        let recorded = container.recorded::<Probe>(&client.project.namespace, Label::Readiness)?;
        let (probe, config) = (recorded.ok_or_else(|| DockerError::missing(format!("recorded probe of {}", container.name)))?, container.inspection.config.as_ref());
        let check = probe.selected_check(config.and_then(|config| config.healthcheck.as_ref()), config.and_then(|config| config.shell.as_deref()));
        client.acquire_probe(check.as_ref()).await?;
        Ok(Self { client, probe, check, helper: None, since: Instant::now() })
    }

    pub(crate) async fn wait(&mut self, container: &Container) -> Result<(), DockerError> { self.client.ready(self.until_ready(container.clone(), Duration::MAX).await?) }

    pub(crate) async fn close(&mut self) {
        if let Some(Err(error)) = OptionFuture::from(self.helper.take().map(temporary::Container::close)).await {
            tracing::warn!(error = %Report::new(&error), "could not remove a probe's helper container, which ends with its connection");
        }
    }

    async fn until_ready(&mut self, mut container: Container, patience: Duration) -> Result<(Container, Option<NotReady>), DockerError> {
        let (begun, within, mut answer) = (Instant::now(), self.probe.within, Err(NotReady::Unprobed));
        let asking = async {
            let mut pauses = pin!(pauses((within / 16).clamp(Duration::from_millis(50), Duration::from_secs(1))));
            loop {
                match self.look(&container, patience).await? {
                    Err(NotReady::Unprobed) => (),
                    told => answer = told,
                }
                let can_change = answer.is_err() && matches!(container.state, State::Running | State::Restarting(_));
                if !can_change || begun.elapsed() >= patience {
                    break Ok::<_, DockerError>(());
                }
                pauses.next().await;
                let current = self.client.present(&container.id, &container.name).await?;
                if current.started != container.started {
                    self.close().await;
                    self.since = Instant::now();
                }
                container = current;
            }
        };
        match timeout(within, asking.boxed()).await {
            Ok(asked) => asked?,
            Err(_) if answer == Err(NotReady::Unprobed) => {
                container = self.client.present(&container.id, &container.name).await?;
                answer = Err(container.exit().map_or(NotReady::Unprobed, |_| container.ended()));
            }
            Err(_) => (),
        }
        let refusal = OptionFuture::from(answer.err().map(|reason| self.client.with_output(&container.id, reason))).await;
        Ok((container, refusal))
    }

    async fn look(&mut self, container: &Container, patience: Duration) -> Result<Result<(), NotReady>, DockerError> {
        match container.state {
            State::Running => (),
            State::Paused => return Ok(Err(NotReady::Paused)),
            State::Created | State::Refused(_) | State::Restarting(_) | State::Exited(_) | State::Removing(_) | State::Dead(_) => return Ok(Err(container.ended())),
        }
        match self.ask(container, patience).await {
            Ok(Ok(())) if (self.check.is_some() || !self.probe.min_ready.is_zero()) && self.has_ended(container).await? => Ok(Err(NotReady::Unprobed)),
            Ok(Ok(())) if self.client.host().is_virtual => Ok(published(container, self.probe.longest_answer()).await),
            Err(error) if matches!(error.status(), Some(404 | 409)) || matches!(error, DockerError::TimedOut { .. }) || self.has_ended(container).await? => {
                tracing::debug!(container = container.name, error = %Report::new(&error), "a probe got no answer");
                self.close().await;
                Ok(Err(NotReady::Unprobed))
            }
            answer => answer,
        }
    }

    async fn has_ended(&self, container: &Container) -> Result<bool, DockerError> {
        Ok(self.client.container(&container.id).await?.filter(Container::is_running).is_none_or(|current| current.started != container.started))
    }

    async fn ask(&mut self, container: &Container, patience: Duration) -> Result<Result<(), NotReady>, DockerError> {
        const STARTS_WITHIN: Duration = Duration::from_secs(3);
        let (client, within, longest_answer) = (self.client, self.probe.within, self.probe.longest_answer());
        let Some(check) = self.check.clone() else {
            let has_lasted = self.since.elapsed() >= self.probe.min_ready || patience < within && container.has_run_for(self.probe.min_ready, Timestamp::now());
            return Ok(has_lasted.ok_or(NotReady::Unprobed));
        };
        let health = container.inspection.state.as_ref().and_then(|state| state.health.as_ref());
        let (address, commands, limit) = match &check {
            Check::Command(words) => match health.filter(|health| health.status == Some(HealthStatusEnum::STARTING)) {
                Some(starting) => return Ok(Err(starting.log.as_ref().and_then(|log| failure(container, words, log.last()?)).unwrap_or(NotReady::Unprobed))),
                None => (None, client.commands(&container.id), within),
            },
            Check::Tcp(_) | Check::Http { .. } | Check::Grpc { .. } => (Some(client.probe_address(container).await?), self.helper(container).await?.commands(), longest_answer + STARTS_WITHIN),
        };
        let connect = |server: SocketAddr| {
            let commands = commands.clone();
            async move {
                dial(commands.clone(), server, longest_answer).await?;
                commands.open(["nc", &server.ip().to_string(), &server.port().to_string()]).await
            }
        };
        let asked = check.ask(address, Instant::now() + limit, connect, async |words: &NEVec<String>| ask_command(commands.clone(), words).await).await;
        match asked {
            Ok(()) => Ok(Ok(())),
            Err(CheckError::Stalled) => Ok(Err(NotReady::Unprobed)),
            Err(CheckError::Reach(DockerError::Exited { source, .. })) => Ok(Err(NotReady::Failed(source))),
            Err(CheckError::Reach(lost)) => Err(lost),
            Err(refused) => Ok(Err(NotReady::Unhealthy { check, reason: Report::new(refused).to_string() })),
        }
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
    pub async fn wait_ready(&self, container: &Container) -> Result<(), DockerError> { self.ready(self.readiness(container, Duration::MAX).await?) }

    pub async fn readiness(&self, container: &Container, patience: Duration) -> Result<(Container, Option<NotReady>), DockerError> {
        let mut prober = Prober::new(self, container).await?;
        let answered = prober.until_ready(container.clone(), patience).boxed().await;
        prober.close().await;
        answered
    }

    pub(crate) async fn present(&self, id: &str, name: &str) -> Result<Container, DockerError> {
        let gone = || DockerError::NotReady { name: self.project.declared_name(name).to_owned(), reason: NotReady::Exited { exit: None, output: None } };
        self.container(id).await?.ok_or_else(gone)
    }

    fn ready(&self, (container, refusal): (Container, Option<NotReady>)) -> Result<(), DockerError> {
        refusal.map_or(Ok(()), |reason| Err(DockerError::NotReady { name: self.project.declared_name(&container.name).to_owned(), reason }))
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
        let dials = check.is_some_and(|check| !matches!(check, Check::Command(_)));
        OptionFuture::from(dials.then(|| self.acquire(&temporary::IMAGES.curl, None))).await.transpose().map(drop)
    }
}

pub fn check(image: &ImageConfig) -> Option<Check> { repeated_check(image.healthcheck.as_ref()?.test.as_deref()?, image.shell.as_deref()).map(Check::Command) }

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn failure(container: &Container, words: &NEVec<String>, check: &HealthcheckResult) -> Option<NotReady> {
    let started = check.start.as_deref()?.parse::<Timestamp>().ok()?;
    let refused = CommandError { command: line(words), status: ExitStatus::Exited(exit_code(check.exit_code?)), diagnostic: check.output.as_deref().unwrap_or_default().trim_end().to_owned() };
    (started >= container.started?).then_some(NotReady::Failed(refused))
}

async fn ask_command(commands: Commands<'_>, words: &NEVec<String>) -> Result<(), DockerError> {
    const EACH_END: NonZero<usize> = NonZero::new(1 << 11).unwrap();
    let (mut asked, mut printed) = (commands.open(words).await?, Capture::new(EACH_END));
    asked.shutdown().await?;
    copy(&mut asked, &mut printed).await.map(drop).map_err(|failure| match DockerError::from(failure) {
        DockerError::Exited { container, source: CommandError { command, status, diagnostic } } => {
            printed.push(diagnostic.as_bytes());
            let diagnostic = String::from_utf8_lossy_owned(printed.finish().into()).trim_end().to_owned();
            DockerError::Exited { container, source: CommandError { command, status, diagnostic } }
        }
        lost => lost,
    })
}

async fn published(container: &Container, limit: Duration) -> Result<(), NotReady> {
    let ports = container.served().filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP);
    let dialed = ports.filter_map(|published| Some((published.container, published.socket()?)));
    let dialing = dialed.map(async |(container, socket)| match timeout(limit, TcpStream::connect(socket)).await {
        Ok(Ok(_)) => None,
        Ok(Err(refused)) if refused.kind() == ErrorKind::AddrNotAvailable && !socket.ip().is_loopback() => None,
        Ok(Err(_)) | Err(_) => Some(container),
    });
    let silent = future::join_all(dialing).await.into_iter().flatten().collect::<BTreeSet<_>>();
    silent.is_empty().ok_or(NotReady::Unpublished(silent))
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
