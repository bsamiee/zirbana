use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{num::NonZero, pin::pin, time::Duration};
use std::{collections::BTreeSet, error::Report, io};

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ExecConfig, HealthConfig, HealthStatusEnum, HealthcheckResult, PortSummaryTypeEnum};
use futures::future::{self, OptionFuture};
use futures::{Stream, StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use zirbana_terminal::process::line;

use crate::client::{Docker, Host};
use crate::containers::connections::{dial, seconds};
use crate::containers::exec::{Attached, Exit, Limits, collect_logs, exit_code};
use crate::containers::ports::{ContainerPort, served};
use crate::containers::{ContainerSpec, id_of, is_running, labels, name_of, temporary};
use crate::errors::{DockerError, decode};
use crate::projects::{Label, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub check: Option<Check> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<NonZero<u16>> = None,
    pub within: Duration = Duration::from_mins(1),
}

impl Probe {
    const RETRY: Duration = Duration::from_millis(250);

    pub(super) fn health(&self, stated: Option<&HealthConfig>) -> HealthConfig {
        let stated = stated.cloned().unwrap_or_default();
        let nanoseconds = |duration: Duration| i64::try_from(duration.max(Duration::from_millis(1)).as_nanos()).unwrap_or(i64::MAX);
        let test = match &self.check {
            Some(Check::Command(command)) => Some(iter::once("CMD".to_owned()).chain(command.iter().cloned()).collect()),
            Some(Check::Http { .. } | Check::Tcp(_)) if stated.test.is_none() => return unchecked(),
            Some(Check::Http { .. } | Check::Tcp(_)) | None => stated.test,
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum NotReady {
    #[display("it exited before its probe passed")]
    Exited,
    #[display("it is paused")]
    Paused,
    #[display("no probe completed before the deadline")]
    Unprobed,
    #[display("`{command}` last exited {status}{}", output.as_deref().filter(|output| !output.is_empty()).map_or_default(|output| format!(": {output}")))]
    Failed { command: String, status: u32, output: Option<String> },
    #[display("the host reached no server at published port {} before the deadline", _0.iter().join(", "))]
    Unpublished(BTreeSet<ContainerPort>),
    #[display("its caller stopped waiting")]
    Abandoned,
}

struct ReadinessWait<'spec> {
    docker: &'spec Docker,
    project: &'spec Project,
    name: &'spec str,
    id: &'spec str,
    probe: &'spec Probe,
    check: Option<&'spec Check>,
    checked_before: Option<String>,
    helper: Option<temporary::Container>,
    last: NotReady,
}

impl ReadinessWait<'_> {
    async fn until_ready(&mut self, first: ContainerInspectResponse) -> Result<(), DockerError> {
        let mut pauses = pin!(pauses(self.probe.longest_pause()));
        let mut held = first;
        while let Some(refusal) = self.probe_failure(&held).await? {
            match refusal {
                NotReady::Unprobed => sleep(Probe::RETRY).await,
                refusal => {
                    self.last = refusal;
                    pauses.next().await.unwrap_or_default();
                }
            }
            let now = self.docker.container(self.id).await?.ok_or_else(|| self.failed(NotReady::Exited))?;
            if started(&now) != started(&held) {
                self.close_helper().await;
            }
            held = now;
        }
        Ok(())
    }

    fn failed(&self, reason: NotReady) -> DockerError { DockerError::NotReady { name: self.name.to_owned(), reason } }

    async fn probe_failure(&mut self, held: &ContainerInspectResponse) -> Result<Option<NotReady>, DockerError> {
        match held.state.as_ref().and_then(|state| state.status) {
            Some(ContainerStateStatusEnum::PAUSED) => Err(self.failed(NotReady::Paused)),
            Some(ContainerStateStatusEnum::RESTARTING) => Ok(Some(ended(held))),
            Some(ContainerStateStatusEnum::RUNNING) => match self.probe_container(held).await {
                Ok(None) if self.check.is_some() && self.has_ended(held).await? => Ok(Some(NotReady::Unprobed)),
                Ok(None) if matches!(self.docker.host(), Host::VirtualMachine(_)) => unpublished(held, self.probe.longest_answer()).await,
                Err(error) if matches!(error.status(), Some(404 | 409)) || matches!(error, DockerError::TimedOut { .. }) || self.has_ended(held).await? => {
                    tracing::debug!(container = self.name, error = %Report::new(&error), "a probe got no answer");
                    self.close_helper().await;
                    Ok(Some(NotReady::Unprobed))
                }
                probed => probed,
            },
            _ => Err(self.failed(ended(held))),
        }
    }

    async fn has_ended(&self, held: &ContainerInspectResponse) -> Result<bool, DockerError> {
        Ok(self.docker.container(self.id).await?.filter(is_running).is_none_or(|now| started(&now) != started(held)))
    }

    async fn probe_container(&mut self, held: &ContainerInspectResponse) -> Result<Option<NotReady>, DockerError> {
        let (docker, limit) = (self.docker, self.probe.longest_answer());
        let command = match self.check {
            None => return Ok(None),
            Some(Check::Command(words)) => return self.command_readiness(held, words).await,
            Some(Check::Http { port, path }) => fetch(SocketAddr::new(docker.probe_address(self.project, held).await?, port.get()), path, limit),
            Some(Check::Tcp(port)) => dial(docker.probe_address(self.project, held).await?, port.get(), limit),
        };
        let helper = match &mut self.helper {
            Some(helper) => helper,
            slot => slot.insert(temporary::Container::in_network(docker, &self.project.namespace, format!("container:{}", self.id)).await?),
        };
        docker.run_probe_command(helper.id(), command).await
    }

    async fn command_readiness(&mut self, held: &ContainerInspectResponse, words: &NEVec<String>) -> Result<Option<NotReady>, DockerError> {
        match (held.state.as_ref().and_then(|state| state.health.as_ref()?.status), last_check(held)) {
            (Some(HealthStatusEnum::STARTING), Some(HealthcheckResult { exit_code: Some(status), output, .. })) => {
                self.last = NotReady::Failed { command: line(words), status: exit_code(*status), output: output.as_deref().map(|output| output.trim_end().to_owned()) };
                Ok(Some(NotReady::Unprobed))
            }
            (Some(HealthStatusEnum::STARTING), _) => Ok(Some(NotReady::Unprobed)),
            (_, Some(last)) if last.exit_code == Some(0) && last.start != self.checked_before => Ok(None),
            _ => self.docker.run_probe_command(self.id, words.iter().cloned().collect()).await,
        }
    }

    async fn close_helper(&mut self) {
        if let Some(Err(error)) = OptionFuture::from(self.helper.take().map(temporary::Container::close)).await {
            tracing::warn!(container = self.name, error = %Report::new(&error), "could not remove a probe's helper container, which ends with its connection");
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn wait_ready(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> { self.wait_probe(&spec.project, &spec.name, container, &spec.probe).await }

    pub async fn wait_ready_as_recorded(&self, project: &Project, held: &ContainerInspectResponse) -> Result<(), DockerError> {
        let name = name_of(held).unwrap_or("container");
        let recorded = project.namespace.value(labels(held), Label::Readiness).ok_or_else(|| DockerError::missing(format!("recorded probe of {name}")))?;
        self.wait_probe(project, name, id_of(held)?, &decode(&format!("recorded probe of {name}"), recorded.as_bytes())?).await
    }

    pub(super) async fn acquire_probe(&self, check: Option<&Check>) -> Result<(), DockerError> {
        match check {
            Some(Check::Http { .. } | Check::Tcp(_)) => self.acquire(&temporary::IMAGES.curl, None).await.map(drop),
            Some(Check::Command(_)) | None => Ok(()),
        }
    }

    async fn wait_probe(&self, project: &Project, name: &str, container: &str, probe: &Probe) -> Result<(), DockerError> {
        let first = self.container(container).await?.ok_or_else(|| DockerError::NotReady { name: name.to_owned(), reason: NotReady::Exited })?;
        let config = first.config.as_ref();
        let check = probe.selected_check(config.and_then(|config| config.healthcheck.as_ref()), config.and_then(|config| config.shell.as_deref()));
        self.acquire_probe(check.as_ref()).await?;
        let id = id_of(&first)?.to_owned();
        let checked_before = last_check(&first).and_then(|last| last.start.clone());
        let mut waiting = ReadinessWait { docker: self, project, name, id: &id, probe, check: check.as_ref(), checked_before, helper: None, last: NotReady::Unprobed };
        let settled = timeout(probe.within, Box::pin(waiting.until_ready(first))).await;
        waiting.close_helper().await;
        match settled.unwrap_or_else(|_| Err(DockerError::NotReady { name: name.to_owned(), reason: waiting.last })) {
            Err(DockerError::NotReady { name, reason: NotReady::Failed { command, status, output: None } }) => {
                let output = self.tail_logs(&id, 8, Limits { within: probe.longest_answer(), bytes: 8192, .. }).await.ok();
                Err(DockerError::NotReady { name, reason: NotReady::Failed { command, status, output } })
            }
            outcome => outcome,
        }
    }

    async fn run_probe_command(&self, container: &str, words: Vec<String>) -> Result<Option<NotReady>, DockerError> {
        let command = line(&words);
        let Attached { id, output, .. } = self.attach_exec(container, ExecConfig { cmd: Some(words), ..ExecConfig::default() }).await?;
        let output = collect_logs(output, 4096).await?;
        let status = self.exit_status(&id).await?;
        Ok((status != 0).then_some(NotReady::Failed { command, status, output: Some(output) }))
    }

    async fn probe_address(&self, project: &Project, held: &ContainerInspectResponse) -> Result<IpAddr, DockerError> {
        let owner = held.host_config.as_ref().and_then(|host| host.network_mode.as_deref()?.strip_prefix("container:"));
        if let Some(owner) = owner
            && let Some(owner) = self.container(owner).await?
        {
            return Box::pin(self.probe_address(project, &owner)).await;
        }
        let networks = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
        let endpoint = networks.and_then(|networks| networks.get(&project.network().name).or_else(|| networks.iter().min_by_key(|(name, _)| *name).map(|(_, endpoint)| endpoint)));
        let stated = endpoint.and_then(|endpoint| [&endpoint.ip_address, &endpoint.global_ipv6_address].into_iter().flatten().find(|text| !text.is_empty()));
        let malformed = |source| DockerError::malformed(format!("address of container {}", name_of(held).unwrap_or_default()), source);
        stated.map_or(Ok(Ipv4Addr::LOCALHOST.into()), |text| text.parse::<IpAddr>().map_err(malformed))
    }
}

pub(super) fn pauses(longest: Duration) -> impl Stream<Item = ()> {
    let delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(longest).with_jitter().without_max_times().build();
    stream::iter(delays).then(sleep)
}

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn fetch(server: SocketAddr, path: &str, limit: Duration) -> Vec<String> {
    let url = format!("http://{server}{path}");
    ["curl", "--globoff", "--fail-with-body", "--silent", "--show-error", "--max-time", &seconds(limit), &url].map(str::to_owned).into()
}

async fn unpublished(held: &ContainerInspectResponse, limit: Duration) -> Result<Option<NotReady>, DockerError> {
    let published = served(held).filter(|published| published.container.protocol == PortSummaryTypeEnum::TCP);
    let dialed = published.filter_map(|published| Some((published.container, published.socket()?))).map(async |(container, socket)| {
        let is_accepted = accepts(socket, limit).await?;
        Ok::<_, DockerError>((!is_accepted).then_some(container))
    });
    let silent = future::join_all(dialed).await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeSet<_>, _>>()?;
    Ok((!silent.is_empty()).then_some(NotReady::Unpublished(silent)))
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

fn started(held: &ContainerInspectResponse) -> Option<&str> { held.state.as_ref()?.started_at.as_deref() }

fn last_check(held: &ContainerInspectResponse) -> Option<&HealthcheckResult> {
    let last = held.state.as_ref()?.health.as_ref()?.log.as_ref()?.last()?;
    let at = |time: Option<&str>| time?.parse::<Timestamp>().ok();
    (at(last.start.as_deref())? >= at(started(held))?).then_some(last)
}

pub(crate) fn ended(held: &ContainerInspectResponse) -> NotReady {
    held.state.as_ref().map_or(NotReady::Exited, |state| {
        let Exit { status, cause } = Exit::from(state);
        let command = line(held.path.iter().chain(held.args.iter().flatten()));
        NotReady::Failed { command, status, output: cause.map(|cause| cause.to_string()) }
    })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::supervision::Check;
