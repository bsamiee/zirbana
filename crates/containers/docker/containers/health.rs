use core::future::ready;
use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::error::Report;
use std::io;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, EventMessage, ExecConfig, HealthConfig, HealthStatusEnum, HealthcheckResult, PortSummaryTypeEnum};
use bollard::query_parameters::EventsOptions;
use futures::future::{self, OptionFuture};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::time::timeout;
pub use zirbana_service_manager::supervision::Check;
use zirbana_terminal::capture::Capture;

use crate::client::{Docker, Host, pauses, within};
use crate::containers::connections::{dial, seconds};
use crate::containers::exec::{Attached, Exit, ExitCause, Limits};
use crate::containers::helpers::{HelperContainer, IMAGES};
use crate::containers::ports::{ContainerPort, PublishedPort, requested, served};
use crate::containers::{ContainerSpec, id_of, is_running, labels, name_of};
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
    pub(super) fn health(&self, stated: Option<&HealthConfig>) -> HealthConfig {
        const RETRY: Duration = Duration::from_millis(250);
        let stated = stated.cloned().unwrap_or_default();
        let nanoseconds = |duration: Duration| i64::try_from(duration.max(Duration::from_millis(1)).as_nanos()).unwrap_or(i64::MAX);
        let test = match &self.check {
            Some(Check::Command(command)) => Some(iter::once("CMD".to_owned()).chain(command.iter().cloned()).collect()),
            Some(Check::Http { .. } | Check::Tcp(_)) if stated.test.is_none() => return unchecked(),
            Some(Check::Http { .. } | Check::Tcp(_)) | None => stated.test,
        };
        let start_period = stated.start_period.or_else(|| Some(nanoseconds(self.within)));
        let start_interval = stated.start_interval.or_else(|| Some(nanoseconds(RETRY)));
        HealthConfig { test, start_period, start_interval, ..stated }
    }

    pub(super) fn asked<'stated>(&self, health: impl IntoIterator<Item = &'stated HealthConfig>, shell: Option<&[String]>) -> Option<Check> {
        let test = health.into_iter().find_map(|health| health.test.as_deref().filter(|test| !test.is_empty()));
        let repeated = || repeated_check(test?, shell).map(Check::Command);
        self.check.clone().or_else(repeated).or_else(|| self.port.map(Check::Tcp))
    }

    fn longest_pause(&self) -> Duration { (self.within / 16).clamp(Duration::from_millis(50), Duration::from_secs(4)) }

    fn longest_dial(&self) -> Duration { (self.within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5)) }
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
    #[display("`{command}` last exited {status}{}", output.as_deref().filter(|output| !output.is_empty()).map_or_default(|output| format!(": {output}")))]
    Failed { command: String, status: i64, output: Option<String> },
    #[display("the host reached no server at published port {} before the deadline", _0.iter().join(", "))]
    Unpublished(BTreeSet<ContainerPort>),
    #[display("its caller stopped waiting")]
    Abandoned,
}

enum Readiness {
    Ready,
    Checking,
    Unready(Option<NotReady>),
}

struct Helper {
    run: Option<String>,
    container: HelperContainer,
}

struct Waiting<'spec> {
    docker: &'spec Docker,
    project: &'spec Project,
    name: &'spec str,
    probe: &'spec Probe,
    check: Option<&'spec Check>,
    checked_before: Option<String>,
    helper: Option<Helper>,
    last: Option<NotReady>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WAITS]

impl Docker {
    pub async fn wait_ready(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> { self.wait_probe(&spec.project, &spec.name, container, &spec.probe).await }

    pub(crate) async fn wait_ready_as_recorded(&self, project: &Project, held: &ContainerInspectResponse) -> Result<(), DockerError> {
        let name = name_of(held).unwrap_or("container");
        let recorded = project.namespace.value(labels(held), Label::Readiness).ok_or_else(|| DockerError::missing(format!("recorded probe of {name}")))?;
        self.wait_probe(project, name, id_of(held)?, &decode(name, recorded.as_bytes())?).await
    }

    pub(super) async fn acquire_probe(&self, check: Option<&Check>) -> Result<(), DockerError> {
        match check {
            Some(Check::Http { .. } | Check::Tcp(_)) => self.acquire(&IMAGES.curl, None).await.map(drop),
            Some(Check::Command(_)) | None => Ok(()),
        }
    }

    async fn wait_probe(&self, project: &Project, name: &str, container: &str, probe: &Probe) -> Result<(), DockerError> {
        let first = self.container(container).await?.ok_or_else(|| DockerError::NotReady { name: name.to_owned(), reason: NotReady::Exited })?;
        let config = first.config.as_ref();
        let check = probe.asked(config.and_then(|config| config.healthcheck.as_ref()), config.and_then(|config| config.shell.as_deref()));
        self.acquire_probe(check.as_ref()).await?;
        let id = id_of(&first)?.to_owned();
        let checked_before = last_check(&first).and_then(|last| last.start.clone());
        let mut waiting = Waiting { docker: self, project, name, probe, check: check.as_ref(), checked_before, helper: None, last: None };
        let settled = timeout(probe.within, Box::pin(waiting.settled(&id, first))).await;
        let outcome = match settled {
            Ok(settled) => settled,
            Err(_) => Err(waiting.expired(&id).await),
        };
        let closing = waiting.helper.map(|helper| helper.container.close());
        let closed = OptionFuture::from(closing).await.unwrap_or(Ok(()));
        closed.unwrap_or_else(|error| tracing::warn!(container = name, error = %Report::new(&error), "could not remove a probe's helper container, which ends with its connection"));
        match outcome {
            Err(DockerError::NotReady { reason: NotReady::Failed { command, status, output: None }, .. }) => {
                let output = self.tail_logs(&id, 8, Limits { within: probe.longest_pause(), bytes: 8192 }).await.ok();
                Err(DockerError::NotReady { name: name.to_owned(), reason: NotReady::Failed { command, status, output } })
            }
            outcome => outcome,
        }
    }
}

impl Waiting<'_> {
    async fn settled(&mut self, id: &str, first: ContainerInspectResponse) -> Result<(), DockerError> {
        let mut changes = pin!(self.changes(id, &first).fuse());
        let mut pauses = pin!(pauses(self.probe.longest_pause()));
        let mut held = first;
        loop {
            let found = tokio::select! {
                biased;
                found = self.observed(id, &held) => Some(found?),
                Some(_) = changes.next() => None,
            };
            match found {
                Some(Readiness::Ready) => break Ok(()),
                Some(Readiness::Checking) => match changes.next().await {
                    Some(_) => (),
                    None => pauses.next().await.unwrap_or_default(),
                },
                Some(Readiness::Unready(reason)) => {
                    let earlier = self.last.take();
                    self.last = reason.or(earlier);
                    tokio::select! {
                        Some(_) = changes.next() => (),
                        _ = pauses.next() => (),
                    }
                }
                None => (),
            }
            held = self.docker.container(id).await?.ok_or_else(|| self.failed(NotReady::Exited))?;
        }
    }

    fn changes(&self, id: &str, first: &ContainerInspectResponse) -> impl Stream<Item = Result<EventMessage, Error>> + use<> {
        const CHANGES: [&str; 3] = ["die", "health_status", "pause"];
        let known = last_check(first).and_then(|check| check.end.clone()).or_else(|| first.state.as_ref()?.started_at.clone());
        let filters = HashMap::from([("container".to_owned(), vec![id.to_owned()]), ("event".to_owned(), CHANGES.map(str::to_owned).into())]);
        let options = EventsOptions { since: known, filters: Some(filters), ..EventsOptions::default() };
        let events = self.docker.allows_idle().then(|| self.docker.api().events(Some(options)));
        stream::iter(events).flatten().take_while(|event| ready(event.is_ok()))
    }

    async fn expired(&mut self, id: &str) -> DockerError {
        let refused = match self.check {
            Some(Check::Command(words)) => {
                let held = within(self.probe.longest_pause(), id, self.docker.container(id)).await.ok().flatten();
                held.filter(is_running).and_then(|held| refused_check(words, &held))
            }
            Some(Check::Http { .. } | Check::Tcp(_)) | None => None,
        };
        let reason = refused.or_else(|| self.last.take()).unwrap_or(NotReady::Unprobed);
        self.failed(reason)
    }

    fn failed(&self, reason: NotReady) -> DockerError { DockerError::NotReady { name: self.name.to_owned(), reason } }
}

// --- [OBSERVATIONS]

impl Waiting<'_> {
    async fn observed(&mut self, id: &str, held: &ContainerInspectResponse) -> Result<Readiness, DockerError> {
        match held.state.as_ref().and_then(|state| state.status) {
            Some(ContainerStateStatusEnum::PAUSED) => Err(self.failed(NotReady::Paused)),
            Some(ContainerStateStatusEnum::RESTARTING) => Ok(Readiness::Unready(Some(ended(held)))),
            Some(ContainerStateStatusEnum::RUNNING) => match self.probed(id, held).await {
                Ok(Readiness::Ready) => self.published(held).await,
                Err(error) if matches!(error.status(), Some(404 | 409)) || matches!(error, DockerError::TimedOut { .. }) || self.has_ended(id, held).await? => {
                    tracing::debug!(container = self.name, error = %Report::new(&error), "a probe got no answer");
                    self.helper = None;
                    Ok(Readiness::Unready(None))
                }
                probed => probed,
            },
            _ => Err(self.failed(ended(held))),
        }
    }

    async fn has_ended(&self, id: &str, held: &ContainerInspectResponse) -> Result<bool, DockerError> {
        let run = |container: &ContainerInspectResponse| container.state.as_ref().and_then(|state| state.started_at.clone());
        Ok(self.docker.container(id).await?.filter(is_running).is_none_or(|now| run(&now) != run(held)))
    }

    async fn probed(&mut self, id: &str, held: &ContainerInspectResponse) -> Result<Readiness, DockerError> {
        match self.check {
            None => Ok(Readiness::Ready),
            Some(Check::Command(words)) => self.checked(id, held, words).await,
            Some(Check::Http { port, path }) => self.dialed(id, held, |address, limit| fetch(SocketAddr::new(address, port.get()), path, limit)).await,
            Some(Check::Tcp(port)) => self.dialed(id, held, |address, limit| dial(address, port.get(), limit)).await,
        }
    }

    async fn checked(&self, id: &str, held: &ContainerInspectResponse, words: &NEVec<String>) -> Result<Readiness, DockerError> {
        let status = held.state.as_ref().and_then(|state| state.health.as_ref()?.status);
        let has_passed = last_check(held).is_some_and(|last| last.exit_code == Some(0) && last.start != self.checked_before);
        match status {
            Some(HealthStatusEnum::STARTING) => Ok(Readiness::Checking),
            _ if has_passed => Ok(Readiness::Ready),
            _ => self.docker.answer(id, words.iter().cloned().collect()).await,
        }
    }

    async fn dialed(&mut self, id: &str, held: &ContainerInspectResponse, words: impl FnOnce(IpAddr, Duration) -> Vec<String>) -> Result<Readiness, DockerError> {
        let docker = self.docker;
        let words = words(docker.address(self.project, held).await?, self.probe.longest_dial());
        docker.answer(self.helper(id, held).await?.id(), words).await
    }

    async fn helper(&mut self, id: &str, held: &ContainerInspectResponse) -> Result<&HelperContainer, DockerError> {
        let run = held.state.as_ref().and_then(|state| state.started_at.clone());
        let helper = match self.helper.take_if(|helper| helper.run == run) {
            Some(helper) => helper,
            None => Helper { run, container: HelperContainer::in_network(self.docker, &self.project.namespace, format!("container:{id}")).await? },
        };
        Ok(&self.helper.insert(helper).container)
    }

    async fn published(&self, held: &ContainerInspectResponse) -> Result<Readiness, DockerError> {
        let silent = match self.docker.host() {
            Host::VirtualMachine(_) => silent_ports(held, self.probe.longest_dial()).await?,
            _ => BTreeSet::new(),
        };
        Ok(if silent.is_empty() { Readiness::Ready } else { Readiness::Unready(Some(NotReady::Unpublished(silent))) })
    }
}

// --- [ANSWERS]

impl Docker {
    async fn answer(&self, container: &str, words: Vec<String>) -> Result<Readiness, DockerError> {
        const EXPLANATION: NonZero<usize> = NonZero::new(2048).unwrap();
        let command = words.join(" ");
        let Attached { id, input: _input, output } = self.attach_exec(container, ExecConfig { cmd: Some(words), ..ExecConfig::default() }).await?;
        let printed = output.map_ok(LogOutput::into_bytes).try_fold(Capture::new(EXPLANATION), |mut printed, bytes| {
            printed.push(&bytes);
            ready(Ok(printed))
        });
        let printed = printed.await?;
        Ok(match self.exit_status(&id).await? {
            0 => Readiness::Ready,
            status => {
                let explanation = String::from_utf8_lossy(&Vec::from(printed.finish())).trim_end().to_owned();
                Readiness::Unready(Some(NotReady::Failed { command, status, output: Some(explanation) }))
            }
        })
    }

    async fn address(&self, project: &Project, held: &ContainerInspectResponse) -> Result<IpAddr, DockerError> {
        let mode = held.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
        match mode.strip_prefix("container:") {
            None => address(held, &project.network().name, mode),
            Some(owner) => match self.container(owner).await? {
                Some(owner) => Box::pin(self.address(project, &owner)).await,
                None => Ok(Ipv4Addr::LOCALHOST.into()),
            },
        }
    }
}

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn fetch(server: SocketAddr, path: &str, limit: Duration) -> Vec<String> {
    let url = format!("http://{server}{path}");
    ["curl", "--globoff", "--fail-with-body", "--silent", "--show-error", "--max-time", &seconds(limit), &url].map(str::to_owned).into()
}

fn address(held: &ContainerInspectResponse, project: &str, mode: &str) -> Result<IpAddr, DockerError> {
    let networks = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    let endpoint = networks.and_then(|networks| {
        let named = networks.get(project).or_else(|| networks.get(mode));
        let identified = || networks.values().find(|endpoint| endpoint.network_id.as_deref() == Some(mode));
        named.or_else(identified).or_else(|| networks.iter().min_by_key(|(name, _)| *name).map(|(_, endpoint)| endpoint))
    });
    let stated = endpoint.and_then(|endpoint| [&endpoint.ip_address, &endpoint.global_ipv6_address].into_iter().flatten().find(|text| !text.is_empty()));
    let malformed = |source| DockerError::malformed(format!("address of container {}", name_of(held).unwrap_or_default()), source);
    stated.map_or(Ok(Ipv4Addr::LOCALHOST.into()), |text| text.parse::<IpAddr>().map_err(malformed))
}

async fn silent_ports(held: &ContainerInspectResponse, limit: Duration) -> Result<BTreeSet<ContainerPort>, DockerError> {
    let is_tcp = |published: &PublishedPort| published.container.protocol == PortSummaryTypeEnum::TCP;
    let live = served(held).filter(is_tcp).filter_map(|published| Some((published.container, published.address, published.port?))).collect::<Vec<_>>();
    let absent = requested(held.host_config.as_ref()).filter(is_tcp).map(|published| published.container).filter(|container| live.iter().all(|(served, ..)| served != container));
    let dialed = live.iter().map(async |&(container, address, port)| Ok::<_, DockerError>((!accepts(address, port, limit).await?).then_some(container)));
    let refused = future::join_all(dialed).await.into_iter().filter_map(Result::transpose);
    refused.chain(absent.map(Ok)).collect()
}

async fn accepts(address: Option<IpAddr>, port: NonZero<u16>, limit: Duration) -> Result<bool, DockerError> {
    let address = match address {
        Some(IpAddr::V6(address)) if address.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        Some(address) if !address.is_unspecified() => address,
        _ => IpAddr::from(Ipv4Addr::LOCALHOST),
    };
    match timeout(limit, TcpStream::connect((address, port.get()))).await {
        Ok(Ok(_)) => Ok(true),
        Ok(Err(refused)) => match refused.kind() {
            io::ErrorKind::ConnectionRefused => Ok(false),
            io::ErrorKind::AddrNotAvailable => Ok(!address.is_loopback()),
            _ => Err(refused.into()),
        },
        Err(_) => Ok(false),
    }
}

// --- [RECORDS]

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

fn last_check(held: &ContainerInspectResponse) -> Option<&HealthcheckResult> {
    let state = held.state.as_ref()?;
    let last = state.health.as_ref()?.log.as_ref()?.last()?;
    let at = |time: Option<&String>| time?.parse::<Timestamp>().ok();
    (at(last.start.as_ref()) >= at(state.started_at.as_ref())).then_some(last)
}

fn refused_check(words: &NEVec<String>, held: &ContainerInspectResponse) -> Option<NotReady> {
    let check = last_check(held)?;
    let status = check.exit_code.filter(|&status| status != 0)?;
    let output = check.output.as_deref().map(|output| output.trim_end().to_owned());
    Some(NotReady::Failed { command: words.iter().join(" "), status, output })
}

fn ended(held: &ContainerInspectResponse) -> NotReady {
    match held.state.as_ref().map(Exit::from) {
        None => NotReady::Exited,
        Some(Exit { cause: Some(ExitCause::OutOfMemory), .. }) => NotReady::OutOfMemory,
        Some(Exit { status, cause }) => {
            let command = held.path.iter().chain(held.args.iter().flatten()).join(" ");
            NotReady::Failed { command, status, output: cause.map(|cause| cause.to_string()) }
        }
    }
}
