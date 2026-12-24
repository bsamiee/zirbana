use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::io;

use bollard::errors::Error;
use bollard::models::{ContainerInspectResponse, ContainerState, EventMessage, ExecConfig, HealthConfig, HealthStatusEnum, HealthcheckResult};
use bollard::query_parameters::EventsOptions;
use futures::future::{self, OptionFuture};
use futures::{Stream, StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};
use validated::Validated;

use crate::client::{Docker, Host, joined, pauses};
use crate::containers::connections::{dial, seconds};
use crate::containers::exec::{Limits, Output};
use crate::containers::helpers::{HelperContainer, IMAGES};
use crate::containers::ports::bindings;
use crate::containers::{ContainerSpec, id_of, is_running, labels, name_of};
use crate::errors::{DockerError, decode};
use crate::projects::{Label, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Check {
    Command(NEVec<String>),
    Http { port: NonZero<u16>, path: String },
    Tcp(NonZero<u16>),
}

impl Check {
    fn command(&self, address: IpAddr, limit: Duration) -> Vec<String> {
        match self {
            Self::Command(command) => command.iter().cloned().collect(),
            Self::Http { port, path } => {
                let url = format!("http://{}{path}", SocketAddr::new(address, port.get()));
                ["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", &seconds(limit), &url].map(str::to_owned).into()
            }
            Self::Tcp(port) => dial(address, port.get(), limit),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub check: Option<Check> = None,
    pub within: Duration = Duration::from_mins(1),
}

impl Probe {
    pub(super) fn health(&self, stated: Option<&HealthConfig>) -> HealthConfig {
        const RETRY: Duration = Duration::from_millis(250);
        let stated = stated.cloned().unwrap_or_default();
        let nanoseconds = |duration: Duration| i64::try_from(duration.max(Duration::from_millis(1)).as_nanos()).unwrap_or(i64::MAX);
        let test = match &self.check {
            Some(Check::Command(command)) => Some(iter::once("CMD".to_owned()).chain(command.iter().cloned()).collect()),
            Some(Check::Http { .. } | Check::Tcp(_)) if stated.test.is_none() => return unchecked(),
            Some(Check::Http { .. } | Check::Tcp(_)) | None => stated.test,
        };
        HealthConfig { test, start_period: stated.start_period.or_else(|| Some(nanoseconds(self.within))), start_interval: stated.start_interval.or_else(|| Some(nanoseconds(RETRY))), ..stated }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum NotReady {
    #[display("it exited before its probe passed")]
    Exited,
    #[display("it ran out of memory")]
    OutOfMemory,
    #[display("it is paused")]
    Paused,
    #[display("no probe completed before the deadline")]
    Unprobed,
    #[display("`{command}` last exited {status}{}", output.iter().filter(|output| !output.is_empty()).format_with("", |output, out| out(&format_args!(": {output}"))))]
    Failed { command: String, status: i64, output: Option<String> },
    #[display("one or more published ports did not answer before the deadline")]
    Unpublished,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

impl Docker {
    pub async fn wait_ready(&self, spec: &ContainerSpec, container: &str) -> Result<(), NEVec<DockerError>> { self.wait_probe(&spec.project, &spec.name, container, &spec.probe).await }

    pub(crate) async fn wait_ready_as_recorded(&self, project: &Project, held: &ContainerInspectResponse) -> Result<(), NEVec<DockerError>> {
        self.wait_probe(project, name_of(held).unwrap_or("container"), id_of(held)?, &recorded_probe(project, held)?).await
    }

    pub(crate) async fn acquire_probe(&self, probe: &Probe) -> Result<(), DockerError> {
        match probe.check {
            Some(Check::Http { .. } | Check::Tcp(_)) => self.acquire(&IMAGES.curl, None).await.map(drop),
            Some(Check::Command(_)) | None => Ok(()),
        }
    }

    async fn wait_probe(&self, project: &Project, name: &str, container: &str, probe: &Probe) -> Result<(), NEVec<DockerError>> {
        self.acquire_probe(probe).await?;
        let mut waiting = Waiting { docker: self, project, name, probe, ends: Instant::now() + probe.within, run: None, creating: None, helper: None, last: NotReady::Unprobed, stale: None };
        let outcome = Box::pin(waiting.run(container)).await;
        Validated::from(outcome).map2(Validated::from(waiting.close_helper().await), |(), ()| ()).ok()
    }
}

pub(crate) fn recorded_probe(project: &Project, held: &ContainerInspectResponse) -> Result<Probe, DockerError> {
    let name = name_of(held).unwrap_or("container");
    decode(name, project.namespace.value(labels(held), Label::Readiness).ok_or_else(|| DockerError::missing(format!("recorded probe of {name}")))?.as_bytes())
}

struct Waiting<'spec> {
    docker: &'spec Docker,
    project: &'spec Project,
    name: &'spec str,
    probe: &'spec Probe,
    ends: Instant,
    run: Option<String>,
    creating: Option<JoinHandle<Result<HelperContainer, DockerError>>>,
    helper: Option<HelperContainer>,
    last: NotReady,
    stale: Option<String>,
}

impl Waiting<'_> {
    async fn run(&mut self, container: &str) -> Result<(), DockerError> {
        let longest = (self.probe.within / 16).clamp(Duration::from_millis(50), Duration::from_secs(4));
        let since = Timestamp::now().to_string();
        let first = self.inspect(container).await?;
        let id = id_of(&first)?;
        self.stale = last_check(&first).and_then(|check| check.start.clone());
        let ends = self.ends;
        let mut pauses = pin!(pauses(longest, self.changes(id, since)));
        let waiting = async {
            while let Some(reason) = self.attempt(id).await? {
                self.last = Some(reason).filter(|reason| *reason != NotReady::Unprobed).unwrap_or_else(|| self.last.clone());
                pauses.next().await;
            }
            Ok(())
        };
        let mut outcome = timeout_at(ends, waiting).await.unwrap_or_else(|_| Err(self.failed(self.last.clone())));
        if let Err(DockerError::NotReady { reason: NotReady::Failed { output: output @ None, .. }, .. }) = &mut outcome {
            *output = self.docker.tail_logs(id, 8, 8192, longest).await.ok();
        }
        outcome
    }

    fn failed(&self, reason: NotReady) -> DockerError { DockerError::NotReady { name: self.name.to_owned(), reason } }

    async fn inspect(&self, container: &str) -> Result<ContainerInspectResponse, DockerError> { self.docker.container(container).await?.ok_or_else(|| self.failed(NotReady::Exited)) }

    fn changes(&self, id: &str, since: String) -> impl Stream<Item = Result<EventMessage, Error>> + use<> {
        const CHANGES: [&str; 9] = ["die", "destroy", "start", "stop", "restart", "pause", "unpause", "oom", "health_status"];
        let events = self.docker.allows_idle().then(|| {
            let filters = HashMap::from([("container".to_owned(), vec![id.to_owned()]), ("event".to_owned(), CHANGES.map(str::to_owned).into())]);
            self.docker.api().events(Some(EventsOptions { since: Some(since), filters: Some(filters), ..EventsOptions::default() }))
        });
        stream::iter(events).flatten().take_while(|event| core::future::ready(event.is_ok()))
    }

    async fn attempt(&mut self, id: &str) -> Result<Option<NotReady>, DockerError> {
        let held = self.inspect(id).await?;
        let exited = |status| NotReady::Failed { command: held.path.iter().chain(held.args.iter().flatten()).join(" "), status, output: None };
        match held.state.clone().unwrap_or_default() {
            ContainerState { paused: Some(true), .. } => Err(self.failed(NotReady::Paused)),
            ContainerState { restarting: Some(true), exit_code, .. } => Ok(Some(exit_code.map_or(NotReady::Unprobed, exited))),
            ContainerState { running: Some(true), started_at, .. } => {
                if self.run != started_at {
                    self.run.clone_from(&started_at);
                    self.last = NotReady::Unprobed;
                    self.close_helper().await?;
                }
                if let Some(reason) = self.probe(id, &held).await? {
                    return Ok(Some(reason));
                }
                let current = self.inspect(id).await?;
                let is_same_run = is_running(&current) && current.state.as_ref().is_some_and(|state| state.started_at == started_at);
                Ok(match self.docker.host() {
                    _ if !is_same_run => Some(NotReady::Unprobed),
                    Host::VirtualMachine(_) => (!publishes(&current, self.ends).await?).then_some(NotReady::Unpublished),
                    _ => None,
                })
            }
            ContainerState { oom_killed: Some(true), .. } => Err(self.failed(NotReady::OutOfMemory)),
            ContainerState { exit_code, .. } => Err(self.failed(exit_code.map_or(NotReady::Exited, exited))),
        }
    }

    async fn probe(&mut self, id: &str, held: &ContainerInspectResponse) -> Result<Option<NotReady>, DockerError> {
        let (docker, probe) = (self.docker, self.probe);
        let starting = held.state.as_ref().and_then(|state| state.health.as_ref()?.status) == Some(HealthStatusEnum::STARTING);
        let is_reported = starting || last_check(held).and_then(|check| check.start.as_ref()) != self.stale.as_ref();
        let check = match &probe.check {
            None => return Ok(unhealthy(held)),
            Some(Check::Command(_)) if is_reported => return Ok(unhealthy(held)),
            Some(check) => check,
        };
        let left = self.ends.saturating_duration_since(Instant::now());
        let probing = async {
            let (target, address, within) = match check {
                Check::Command(_) => (id, Ipv4Addr::LOCALHOST.into(), left),
                Check::Http { .. } | Check::Tcp(_) => {
                    let Some(address) = self.address(held.clone()).await? else { return Ok(Some(NotReady::Unprobed)) };
                    (self.helper(id).await?, address, left.min((probe.within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5))))
                }
            };
            let words = check.command(address, within);
            let config = ExecConfig { cmd: Some(words.clone()), ..ExecConfig::default() };
            let Output { status, stdout, stderr } = docker.capture(target, config, None, Limits { within: left, bytes: 64 * 1024 }).await?;
            let output = String::from_utf8_lossy(&[stderr, stdout].concat()).trim_end().to_owned();
            Ok((status != 0).then(|| NotReady::Failed { command: words.join(" "), status, output: Some(output) }))
        };
        match probing.await {
            Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 404 | 409, .. }) | DockerError::TimedOut { .. }) => self.close_helper().await.map(|()| Some(NotReady::Unprobed)),
            answered => answered,
        }
    }

    async fn address(&self, mut held: ContainerInspectResponse) -> Result<Option<IpAddr>, DockerError> {
        loop {
            let mode = held.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
            match mode.strip_prefix("container:") {
                Some(owner) => match self.docker.container(owner).await? {
                    Some(shared) => held = shared,
                    None => break Ok(None),
                },
                None => break address(&held, &self.project.network().name, mode),
            }
        }
    }

    async fn helper(&mut self, target: &str) -> Result<&str, DockerError> {
        let helper = match self.helper.take() {
            Some(helper) => helper,
            None => {
                let (docker, namespace, network) = (self.docker.clone(), self.project.namespace.clone(), format!("container:{target}"));
                let created = self.creating.get_or_insert_with(|| tokio::spawn(async move { HelperContainer::in_network(&docker, &namespace, network).await })).await;
                self.creating = None;
                joined(created)??
            }
        };
        Ok(self.helper.insert(helper).id())
    }

    async fn close_helper(&mut self) -> Result<(), DockerError> {
        let late = OptionFuture::from(self.creating.as_mut()).await.map(|created| joined(created).flatten());
        self.creating = None;
        let created = late.and_then(|created| created.inspect_err(|error| tracing::debug!(%error, "could not create a probe helper")).ok());
        self.helper = self.helper.take().or(created);
        let removed = OptionFuture::from(self.helper.as_ref().map(|helper| self.docker.remove(helper.id()))).await.unwrap_or(Ok(()));
        self.helper = None;
        removed
    }
}

fn unhealthy(held: &ContainerInspectResponse) -> Option<NotReady> {
    match held.state.as_ref().and_then(|state| state.health.as_ref()?.status) {
        None | Some(HealthStatusEnum::EMPTY | HealthStatusEnum::NONE | HealthStatusEnum::HEALTHY) => None,
        Some(HealthStatusEnum::STARTING | HealthStatusEnum::UNHEALTHY) => {
            let test = held.config.as_ref().and_then(|config| config.healthcheck.as_ref()?.test.as_deref()).unwrap_or_default();
            let failure = last_check(held).and_then(|check| Some((check.exit_code.filter(|&exit| exit != 0)?, check.output.as_deref().unwrap_or_default())));
            let failed = |(status, output): (i64, &str)| NotReady::Failed { command: test.iter().skip(1).join(" "), status, output: Some(output.trim_end().to_owned()) };
            Some(failure.map_or(NotReady::Unprobed, failed))
        }
    }
}

fn last_check(held: &ContainerInspectResponse) -> Option<&HealthcheckResult> { held.state.as_ref()?.health.as_ref()?.log.as_ref()?.last() }

fn address(held: &ContainerInspectResponse, project: &str, mode: &str) -> Result<Option<IpAddr>, DockerError> {
    let networks = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    let selected = networks.and_then(|networks| {
        let joined = networks.get(project).or_else(|| networks.get(mode)).or_else(|| networks.values().find(|endpoint| endpoint.network_id.as_deref() == Some(mode)));
        joined.or_else(|| networks.iter().min_by_key(|(name, _)| *name).map(|(_, endpoint)| endpoint))
    });
    match (mode, selected.and_then(|endpoint| [&endpoint.ip_address, &endpoint.global_ipv6_address].into_iter().flatten().find(|text| !text.is_empty()))) {
        ("host", _) => Ok(Some(Ipv4Addr::LOCALHOST.into())),
        ("none", _) | (_, None) => Ok(None),
        (_, Some(text)) => text.parse().map(Some).map_err(|source| DockerError::malformed(format!("address of container {}", name_of(held).unwrap_or_default()), source)),
    }
}

async fn publishes(held: &ContainerInspectResponse, ends: Instant) -> Result<bool, DockerError> {
    let tcp = |ports| bindings(ports).filter(|(target, ..)| target.ends_with("/tcp"));
    let stated = tcp(held.host_config.as_ref().and_then(|host| host.port_bindings.as_ref())).count();
    let live = tcp(held.network_settings.as_ref().and_then(|network| network.ports.as_ref())).filter_map(|(_, address, port)| Some((address, port?))).collect::<Vec<_>>();
    let answers = live.iter().map(async |(address, port)| {
        let address = match address {
            Some(IpAddr::V6(address)) if address.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            Some(address) if !address.is_unspecified() => *address,
            _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
        };
        match timeout_at(ends, TcpStream::connect((address, port.get()))).await {
            Ok(Ok(_)) => Ok(true),
            Ok(Err(refused)) if refused.kind() == io::ErrorKind::AddrNotAvailable => Ok(!address.is_loopback()),
            Ok(Err(refused)) if refused.kind() != io::ErrorKind::ConnectionRefused => Err(DockerError::Io(refused)),
            Ok(Err(_)) | Err(_) => Ok(false),
        }
    });
    future::join_all(answers).await.into_iter().try_fold(live.len() >= stated, |all, answered| answered.map(|answered| all && answered))
}
