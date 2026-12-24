use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerState, ExecConfig, HealthConfig, HealthStatusEnum, HostConfig};
use bollard::query_parameters::EventsOptions;
use futures::{StreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use validated::Validated;
use zirbana_registry::{PinnedImage, RegistryError};

use crate::client::{Docker, Host};
use crate::containers::exec::Limits;
use crate::containers::temporary::Temporary;
use crate::containers::{ContainerSpec, id_of, is_running, labels, name_of};
use crate::errors::{DockerError, decode};
use crate::expiry::helper_labels;
use crate::projects::{Label, Namespace, Project};

static_toml::static_toml! {
    #[static_toml(auto_doc = false)]
    pub(crate) const IMAGES = include_toml!("images.toml");
}

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Check {
    Command(NEVec<String>),
    Http { port: NonZero<u16>, path: String },
    Tcp(NonZero<u16>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub check: Option<Check> = None,
    pub within: Duration = Duration::from_mins(1),
}

impl Probe {
    #[must_use]
    pub const fn runs_in_helper(&self) -> bool { matches!(self.check, Some(Check::Http { .. } | Check::Tcp(_))) }
}

impl Check {
    fn command(&self, address: IpAddr, left: Duration) -> NEVec<String> {
        let limit = seconds(left);
        let words = |program: &str, arguments: &[&str]| NEVec::from((program.to_owned(), arguments.iter().copied().map(str::to_owned).collect()));
        match self {
            Self::Command(command) => command.clone(),
            Self::Http { port, path } =>
                words("curl", &["--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", &limit, &format!("http://{}{path}", SocketAddr::new(address, port.get()))]),
            Self::Tcp(port) => words("nc", &["-z", "-w", &limit, &address.to_string(), &port.to_string()]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotReady {
    Exited,
    OutOfMemory,
    Paused,
    Unprobed,
    Failed { command: String, status: i64, output: Option<String> },
    Unpublished,
}

impl fmt::Display for NotReady {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exited => out.write_str("it exited before its probe passed"),
            Self::OutOfMemory => out.write_str("it ran out of memory"),
            Self::Paused => out.write_str("it is paused"),
            Self::Unprobed => out.write_str("no probe completed before the deadline"),
            Self::Failed { command, status, output } => {
                write!(out, "`{command}` last exited {status}")?;
                output.iter().filter(|output| !output.is_empty()).try_for_each(|output| write!(out, ": {output}"))
            }
            Self::Unpublished => out.write_str("one or more published ports did not answer before the deadline"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HELPER]

pub fn probe_image() -> Result<PinnedImage, RegistryError> { PinnedImage::parse(IMAGES.curl) }

fn helper(namespace: &Namespace, network: String, left: Duration) -> Result<ContainerCreateBody, DockerError> {
    Ok(ContainerCreateBody {
        image: Some(IMAGES.curl.to_owned()),
        entrypoint: Some(vec!["sleep".to_owned()]),
        cmd: Some(vec![seconds(left)]),
        labels: Some(helper_labels(namespace, left)?),
        host_config: Some(HostConfig { auto_remove: Some(true), network_mode: Some(network), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    })
}

#[must_use]
pub fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

fn seconds(left: Duration) -> String { left.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()).to_string() }

// --- [REACHABILITY]

impl Docker {
    pub async fn reachable(
        &self,
        project: &Project,
        endpoints: &BTreeSet<SocketAddr>,
        bound: NonZero<usize>,
        window: Duration,
    ) -> Result<BTreeMap<SocketAddr, Result<(), DockerError>>, NEVec<DockerError>> {
        if endpoints.is_empty() {
            return Ok(BTreeMap::new());
        }
        let helper = Temporary::create(self, helper(&project.namespace, project.network().name, window.saturating_mul(2))?, None).await?;
        let outcome = async {
            self.launch(helper.id()).await?;
            Ok::<_, DockerError>(self.reachable_from(helper.id(), endpoints, bound, window).await)
        }
        .await;
        Validated::from(outcome).map2(Validated::from(helper.close().await), |outcome, ()| outcome).ok()
    }

    pub async fn reachable_from(&self, container: &str, endpoints: &BTreeSet<SocketAddr>, bound: NonZero<usize>, window: Duration) -> BTreeMap<SocketAddr, Result<(), DockerError>> {
        let deadline = Instant::now() + window;
        stream::iter(endpoints.iter().copied())
            .map(async |end| {
                let left = deadline.saturating_duration_since(Instant::now());
                let command = ["nc", "-z", "-w", &seconds(left), &end.ip().to_string(), &end.port().to_string()].map(str::to_owned);
                let config = ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() };
                let result = timeout_at(deadline, self.output(container, config)).await.map_err(|source| DockerError::TimedOut { subject: end.to_string(), source });
                (end, result.flatten().map(drop))
            })
            .buffer_unordered(bound.get())
            .collect()
            .await
    }
}

// --- [READINESS]

impl Docker {
    pub async fn wait_ready(&self, spec: &ContainerSpec, container: &str) -> Result<(), NEVec<DockerError>> { self.wait_probe(&spec.project, &spec.name, container, &spec.probe).await }

    pub(crate) async fn wait_ready_as_recorded(&self, project: &Project, held: &ContainerInspectResponse) -> Result<(), NEVec<DockerError>> {
        let name = name_of(held).unwrap_or("container");
        let recorded = project.label(labels(held), Label::Readiness).ok_or_else(|| DockerError::missing(format!("recorded probe of {name}")))?;
        self.wait_probe(project, name, id_of(held)?, &decode::<Probe>(name, recorded.as_bytes())?).await
    }

    pub(crate) async fn wait_probe(&self, project: &Project, name: &str, container: &str, probe: &Probe) -> Result<(), NEVec<DockerError>> {
        let mut waiting = Waiting { docker: self, project, name, probe, ends: Instant::now() + probe.within, helper: None, last: NotReady::Unprobed };
        let outcome = Box::pin(waiting.run(container)).await;
        Validated::from(outcome).map2(Validated::from(waiting.close_helper().await), |(), ()| ()).ok()
    }
}

struct Waiting<'spec> {
    docker: &'spec Docker,
    project: &'spec Project,
    name: &'spec str,
    probe: &'spec Probe,
    ends: Instant,
    helper: Option<Temporary>,
    last: NotReady,
}

impl Waiting<'_> {
    async fn run(&mut self, container: &str) -> Result<(), DockerError> {
        const MINIMUM: Duration = Duration::from_millis(50);
        let retry = (self.probe.within / 16).clamp(MINIMUM, Duration::from_secs(4));
        let since = Timestamp::now().to_string();
        let first = self.inspect(container).await?;
        let id = id_of(&first)?.to_owned();
        let mut events = pin!(self.events(&id, since).map(StreamExt::fuse));
        let mut restarted = None;
        let ends = self.ends;
        let outcome = timeout_at(ends, async {
            let (mut held, mut delay, mut run) = (first, MINIMUM, None);
            loop {
                match held.state.as_ref() {
                    Some(ContainerState { paused: Some(true), .. }) => return Err(self.failed(NotReady::Paused)),
                    Some(ContainerState { restarting: Some(true), exit_code, .. }) => restarted = Some(process(&held)).zip(*exit_code),
                    Some(ContainerState { running: Some(true), started_at, .. }) => {
                        restarted = None;
                        if run != *started_at {
                            run.clone_from(started_at);
                            self.last = NotReady::Unprobed;
                            self.close_helper().await?;
                        }
                        if self.passes(&id, &held).await? {
                            let checked = match self.probe.check {
                                Some(_) => {
                                    let current = self.inspect(&id).await?;
                                    if !(is_running(&current) && current.state.as_ref().is_some_and(|state| &state.started_at == started_at)) {
                                        held = current;
                                        continue;
                                    }
                                    Some(current)
                                }
                                None => None,
                            };
                            if !matches!(self.docker.host(), Host::VirtualMachine(_)) || publishes(&id, checked.as_ref().unwrap_or(&held), ends).await? {
                                return Ok(());
                            }
                            self.last = NotReady::Unpublished;
                        }
                    }
                    Some(ContainerState { oom_killed: Some(true), .. }) => return Err(self.failed(NotReady::OutOfMemory)),
                    Some(ContainerState { exit_code: Some(status), .. }) => {
                        return Err(self.exited(&id, process(&held), *status, retry).await);
                    }
                    _ => return Err(self.failed(NotReady::Exited)),
                }
                let timer = pin!(sleep(delay));
                delay = delay.saturating_mul(2).min(retry);
                if !self.docker.allows_idle() {
                    events.set(None);
                }
                match events.as_mut().as_pin_mut() {
                    None => timer.await,
                    Some(mut stream) => match future::select(stream.next(), timer).await {
                        future::Either::Left((Some(Ok(_)), _)) | future::Either::Right(((), _)) => (),
                        future::Either::Left((None | Some(Err(_)), timer)) => timer.await,
                    },
                }
                held = self.inspect(&id).await?;
            }
        })
        .await;
        match (outcome, restarted) {
            (Ok(outcome), _) => outcome,
            (Err(_), None) => Err(self.failed(self.last.clone())),
            (Err(_), Some((command, status))) => Err(self.exited(&id, command, status, retry).await),
        }
    }

    fn failed(&self, reason: NotReady) -> DockerError { DockerError::NotReady { name: self.name.to_owned(), reason } }

    async fn exited(&self, id: &str, command: String, status: i64, within: Duration) -> DockerError {
        let output = self.docker.tail_logs(id, 8, 8192, within).await.ok().filter(|text| !text.is_empty());
        self.failed(NotReady::Failed { command, status, output })
    }

    async fn inspect(&self, container: &str) -> Result<ContainerInspectResponse, DockerError> { self.docker.container(container).await?.ok_or_else(|| self.failed(NotReady::Exited)) }

    fn events(&self, id: &str, since: String) -> Option<impl stream::Stream<Item = Result<bollard::models::EventMessage, Error>> + use<>> {
        const CHANGES: [&str; 9] = ["die", "destroy", "start", "stop", "restart", "pause", "unpause", "oom", "health_status"];
        self.docker.allows_idle().then(|| {
            let filters = HashMap::from([("container".to_owned(), vec![id.to_owned()]), ("event".to_owned(), CHANGES.map(str::to_owned).into())]);
            self.docker.api().events(Some(EventsOptions { since: Some(since), filters: Some(filters), ..EventsOptions::default() }))
        })
    }

    async fn passes(&mut self, id: &str, held: &ContainerInspectResponse) -> Result<bool, DockerError> {
        let docker = self.docker;
        let left = self.ends.saturating_duration_since(Instant::now());
        let attempt = left.min((self.probe.within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5)));
        let (target, words, within) = match &self.probe.check {
            None => return Ok(self.is_healthy(held)),
            Some(Check::Command(command)) => (Some(id), command.clone(), left),
            Some(check) => {
                let Some(address) = self.address(held).await? else { return Ok(false) };
                let words = check.command(address, attempt);
                (self.start_helper(id, left).await?, words, attempt)
            }
        };
        let answered = match target {
            Some(target) => run(docker, target, &words, within).await?,
            None => None,
        };
        match answered {
            Some((0, _)) => Ok(true),
            Some((status, output)) => {
                self.last = NotReady::Failed { command: words.iter().join(" "), status, output: Some(output) };
                Ok(false)
            }
            None => self.close_helper().await.map(|()| false),
        }
    }

    async fn address(&self, held: &ContainerInspectResponse) -> Result<Option<IpAddr>, DockerError> {
        let project = self.project.network().name;
        let mut followed = BTreeSet::new();
        let mut related = None;
        loop {
            let current = related.as_ref().unwrap_or(held);
            let mode = current.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).unwrap_or_default();
            break match (mode, mode.strip_prefix("container:")) {
                ("host", _) => Ok(Some(Ipv4Addr::LOCALHOST.into())),
                ("none", _) => Ok(None),
                (_, Some(owner)) => {
                    if !followed.insert(owner.to_owned()) {
                        return Ok(None);
                    }
                    let Some(network) = self.docker.container(owner).await? else { return Ok(None) };
                    related = Some(network);
                    continue;
                }
                _ => address(current, &project, mode),
            };
        }
    }

    fn is_healthy(&mut self, held: &ContainerInspectResponse) -> bool {
        let health = held.state.as_ref().and_then(|state| state.health.as_ref());
        let healthy = health.and_then(|report| report.status).is_none_or(|state| matches!(state, HealthStatusEnum::EMPTY | HealthStatusEnum::NONE | HealthStatusEnum::HEALTHY));
        let failure = health.filter(|_| !healthy).and_then(|report| report.log.as_deref()?.last());
        if let Some(last) = failure
            && let Some(status) = last.exit_code.filter(|&exit| exit != 0)
        {
            let test = held.config.as_ref().and_then(|config| config.healthcheck.as_ref()).and_then(|config| config.test.as_deref());
            let output = last.output.as_deref().map(|output| output.trim_end().to_owned()).filter(|text| !text.is_empty());
            self.last = NotReady::Failed { command: test.map_or_else(|| "healthcheck".to_owned(), |test| test.join(" ")), status, output };
        }
        healthy
    }

    async fn start_helper(&mut self, target: &str, left: Duration) -> Result<Option<&str>, DockerError> {
        if self.helper.is_none() {
            let created = self.helper.insert(Temporary::create(self.docker, helper(&self.project.namespace, format!("container:{target}"), left)?, None).await?);
            match self.docker.api().start_container(created.id(), None).await {
                Ok(_) => (),
                Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => return self.close_helper().await.map(|()| None),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(self.helper.as_ref().map(Temporary::id))
    }

    async fn close_helper(&mut self) -> Result<(), DockerError> {
        match self.helper.take() {
            Some(helper) => helper.close().await,
            None => Ok(()),
        }
    }
}

fn process(held: &ContainerInspectResponse) -> String { held.path.as_deref().into_iter().chain(held.args.iter().flatten().map(String::as_str)).join(" ") }

fn address(held: &ContainerInspectResponse, project: &str, mode: &str) -> Result<Option<IpAddr>, DockerError> {
    let Some(networks) = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()) else { return Ok(None) };
    let selected = networks
        .get(project)
        .or_else(|| networks.get(mode))
        .or_else(|| networks.values().find(|endpoint| endpoint.network_id.as_deref() == Some(mode)))
        .or_else(|| networks.iter().min_by_key(|(name, _)| *name).map(|(_, endpoint)| endpoint));
    let stated = selected.and_then(|endpoint| [&endpoint.ip_address, &endpoint.global_ipv6_address].into_iter().filter_map(Option::as_deref).find(|text| !text.is_empty()));
    stated.map(|text| text.parse().map_err(|source| DockerError::malformed(format!("address of container {}", name_of(held).unwrap_or_default()), source))).transpose()
}

async fn run(docker: &Docker, container: &str, words: &NEVec<String>, within: Duration) -> Result<Option<(i64, String)>, DockerError> {
    let config = ExecConfig { cmd: Some(words.iter().cloned().collect()), ..ExecConfig::default() };
    match docker.capture(container, config, None, Limits { within, bytes: 64 * 1024 }).await {
        Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 404 | 409, .. }) | DockerError::TimedOut { .. }) => Ok(None),
        answered => answered.map(|output| Some((output.status, String::from_utf8_lossy(&[output.stderr, output.stdout].concat()).trim_end().to_owned()))),
    }
}

async fn publishes(id: &str, held: &ContainerInspectResponse, ends: Instant) -> Result<bool, DockerError> {
    let expected = held.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
    let published = held.network_settings.as_ref().and_then(|network| network.ports.as_ref());
    let bindings = expected.into_iter().flatten().filter(|(port, _)| port.ends_with("/tcp")).flat_map(|(port, bindings)| {
        let configured = bindings.iter().flatten().count();
        let live = published.and_then(|published| published.get(port)).and_then(Option::as_ref).into_iter().flatten();
        live.map(Some).chain(core::iter::repeat_n(None, configured)).take(configured)
    });
    let answers = bindings.map(async |binding| {
        let Some(port) = binding.and_then(|binding| binding.host_port.as_deref()).and_then(|port| port.parse::<NonZero<u16>>().ok()) else { return Ok(false) };
        let stated = binding.and_then(|binding| binding.host_ip.as_deref()).filter(|ip| !ip.is_empty());
        let address = stated.map(str::parse::<IpAddr>).transpose().map_err(|source| DockerError::malformed(format!("address of port {port} of container {id}"), source))?;
        let address = match address {
            Some(IpAddr::V6(address)) if address.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            Some(address) if !address.is_unspecified() => address,
            _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
        };
        match timeout(ends.saturating_duration_since(Instant::now()), TcpStream::connect((address, port.get()))).await {
            Ok(Ok(_)) => Ok(true),
            Ok(Err(refused)) if refused.kind() == io::ErrorKind::AddrNotAvailable => Ok(!address.is_loopback()),
            Ok(Err(refused)) if refused.kind() == io::ErrorKind::ConnectionRefused => Ok(false),
            Err(_) => Ok(false),
            Ok(Err(source)) => Err(DockerError::Io(source)),
        }
    });
    future::join_all(answers).await.into_iter().try_fold(true, |all, answered| answered.map(|answered| all && answered))
}
