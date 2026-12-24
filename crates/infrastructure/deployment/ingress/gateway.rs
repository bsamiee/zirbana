use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};

use async_trait::async_trait;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, EndpointSettings, ExecConfig, HostConfig, Mount, MountType, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, VolumeCreateRequest,
};
use zirbana::names::{Domain, Name};
use zirbana::reference::{Id, Kind};
use zirbana::route::{Acme, Ingress};
use zirbana_docker::images::ImageReference;
use zirbana_docker::projects::plan::Change;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Daemon, Docker, Label, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};
use zirbana_reverse_proxy::traefik::{Host, Proxy};

use super::publication::BackendLocation;
use super::refused;
use crate::containers::{pinned, read_file, write_file};
use crate::host::paths::RESOURCE_PREFIX;
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};
use crate::services::traefik::{ADMINISTRATION, USER};
use crate::{DeploymentError, DriverError};

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/var/lib/traefik";

pub(super) const RESOLVER: &str = "public";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub(super) enum Entry {
    Private,
    Edge,
    Public,
    Tls,
}

impl Entry {
    pub(super) const fn port(self) -> u16 {
        match self {
            Self::Private => 8081,
            Self::Edge => 8082,
            Self::Public => Ingress::HTTP_PORT,
            Self::Tls => Ingress::HTTPS_PORT,
        }
    }
}

impl From<Entry> for EntryPoint<'static> {
    fn from(entry: Entry) -> Self { Self { name: entry.into(), port: entry.port(), .. } }
}

pub(crate) struct ProxyContainer<'docker> {
    pub docker: &'docker Docker,
    pub container: String,
}

impl ProxyContainer<'_> {
    async fn run<const COUNT: usize>(&self, command: [&str; COUNT]) -> Result<Vec<u8>, DriverError> {
        let command = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
        Ok(self.docker.output(&self.container, command).await?)
    }
}

#[async_trait]
impl Host for ProxyContainer<'_> {
    type Error = DriverError;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, DriverError> { Ok(read_file(self.docker, &self.container, path).await?) }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), DriverError> {
        match contents {
            Some(contents) => Ok(write_file(self.docker, &self.container, path, USER, contents).await?),
            None => self.run(["rm", "-f", path]).await.map(drop),
        }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, DriverError> { self.run(["wget", "-qO", "-", url]).await }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, DriverError> { Ok(self.docker.tcp_peers(&self.container).await?) }
}

pub(super) struct Gateway<'deployment> {
    pub docker: &'deployment Docker,
    pub project: &'deployment Project,
    pub owner: &'deployment Id<{ Kind::Machine }>,
    pub name: String,
    bridge: String,
}

impl<'deployment> Gateway<'deployment> {
    pub(super) fn new(docker: &'deployment Docker, project: &'deployment Project, owner: &'deployment Id<{ Kind::Machine }>) -> Self {
        Self { docker, project, owner, name: proxy_name(project), bridge: project.network().name }
    }

    // --- [CONTAINERS]

    pub(super) async fn container(&self, daemon: &Daemon, (public, private): (&[IpAddr], &BTreeSet<IpAddr>), certificates: Option<&Acme>) -> Result<String, DeploymentError> {
        let volume = format!("{}.state", self.name);
        if retained_proxy(self.docker, self.project).await?.is_some() && self.docker.volume(&volume).await?.is_none() {
            return Err(refused(self.owner.name(), format!("retained ingress state {volume} is missing")));
        }
        let marks = [NAMESPACE.key(Label::Name), NAMESPACE.key(WorkloadLabel::Ingress)].map(|label| (label, self.name.clone()));
        let labels = self.project.labels().into_iter().chain(marks).collect();
        self.docker.ensure_volume(&self.project.namespace, VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        let public = public
            .iter()
            .map(|address| match address {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            })
            .collect::<BTreeSet<_>>();
        let (http, https) = ((!public.is_empty()).then_some(Entry::Public), certificates.map(|_| Entry::Tls));
        let ports = [(Some(Entry::Private), private), (http, &public), (https, &public)]
            .into_iter()
            .filter_map(|(entry, addresses)| Some((entry?.port().to_string(), addresses)))
            .filter(|(_, addresses)| !addresses.is_empty())
            .map(|(port, addresses)| {
                let bindings = addresses.iter().map(|host| PortBinding { host_ip: Some(host.to_string()), host_port: Some(port.clone()) }).collect();
                (format!("{port}/tcp"), Some(bindings))
            })
            .collect::<HashMap<_, _>>();
        let directory = certificates.and_then(|account| account.directory.as_ref()).map(ToString::to_string);
        let startup = Startup {
            administration: ADMINISTRATION,
            routes: DIRECTORY,
            entry_points: &[Some(Entry::Private), Some(Entry::Edge), http, https].into_iter().flatten().map(EntryPoint::from).collect::<Vec<_>>(),
            ping: None,
            resolver: certificates.map(|account| Resolver { name: RESOLVER, email: account.email.as_str(), directory: directory.as_deref(), http: Entry::Public.into(), https: Entry::Tls.into() }),
        };
        let body = ContainerCreateBody {
            cmd: Some(core::iter::once("traefik".to_owned()).chain(startup.arguments()).collect()),
            exposed_ports: Some(ports.keys().cloned().collect()),
            host_config: Some(HostConfig {
                mounts: Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(volume), target: Some(DIRECTORY.to_owned()), ..Mount::default() }]),
                port_bindings: Some(ports),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        crate::application::ready_bridge(self.docker, self.project).await?;
        self.converge(daemon, &self.name, ServiceEngine::Traefik, body).await?;
        retained_proxy(self.docker, self.project).await?.ok_or_else(|| refused(self.owner.name(), "Docker did not return the ingress proxy identity"))
    }

    pub(super) async fn converge(&self, daemon: &Daemon, name: &str, engine: ServiceEngine, mut body: ContainerCreateBody) -> Result<(), DeploymentError> {
        let host = body.host_config.get_or_insert_default();
        host.network_mode = Some(self.bridge.clone());
        host.restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() });
        body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(self.bridge.clone(), EndpointSettings::default())])) });
        body.labels = Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Ingress), name.to_owned()), (NAMESPACE.key(Label::Manager), "ingress".to_owned())]));
        let image = pinned(engine.image());
        let spec = ContainerSpec { project: self.project.clone(), name: name.to_owned(), identity: name.to_owned(), image: ImageReference::from(&image), body, .. };
        let change = match self.docker.container(name).await? {
            None => Change::Create(Box::new(spec)),
            Some(held) => self.docker.plan_container(&spec, &held).await?,
        };
        if matches!(change, Change::Create(_) | Change::Recreate { .. }) {
            self.docker.acquire(&image, Some(&daemon.platform)).await?;
        }
        let retention = if name == self.name { Retention::Keep } else { Retention::Remove };
        Ok(Box::pin(self.docker.apply_change(self.project, change, retention)).await?)
    }

    // --- [BACKENDS]

    pub(super) async fn endpoint(&self, (docker, origin): (&Docker, Option<IpAddr>), machine: &Name, id: &str, port: NonZero<u16>) -> Result<(SocketAddr, BackendLocation), DeploymentError> {
        let held = docker.container(id).await?;
        let located = held.and_then(|held| Some((self.address(&held, origin, port)?, BackendLocation { machine: machine.clone(), container: held.id?, port, origin })));
        located.ok_or_else(|| refused(self.owner.name(), format!("backend {id} has no running ingress socket on {}", origin.map_or_else(|| self.bridge.clone(), |ip| ip.to_string()))))
    }

    fn address(&self, held: &ContainerInspectResponse, origin: Option<IpAddr>, port: NonZero<u16>) -> Option<SocketAddr> {
        let state = held.state.as_ref()?;
        let running = self.project.owns(held.config.as_ref()?.labels.as_ref()) && state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true);
        let network = held.network_settings.as_ref().filter(|_| running)?;
        match origin {
            Some(ip) => {
                let target = format!("{port}/tcp");
                zirbana_docker::containers::ports::bindings(network.ports.as_ref())
                    .find_map(|(key, address, published)| (key == target && address == Some(ip.to_canonical())).then_some(SocketAddr::new(ip, published?.get())))
            }
            None => {
                let attached = network.networks.as_ref()?.get(&self.bridge)?;
                let ip = attached.ip_address.iter().chain(&attached.global_ipv6_address).find_map(|address| address.parse::<IpAddr>().ok())?;
                Some(SocketAddr::new(ip, port.get()))
            }
        }
    }

    // --- [CONFIGURATION]

    pub(super) async fn installed(&self, proxy: &str) -> Result<Vec<u8>, DeploymentError> { Ok(read_file(self.docker, proxy, &routes_file()).await?.unwrap_or_default()) }

    pub(super) async fn install(&self, proxy: &str, configuration: &[u8]) -> Result<(), DeploymentError> { Ok(write_file(self.docker, proxy, &routes_file(), USER, configuration).await?) }

    pub(super) async fn certificates<'name>(&self, proxy: &str, names: impl Iterator<Item = &'name Domain>) -> Result<Option<std::collections::BTreeMap<String, String>>, DeploymentError> {
        Ok(serving(self.docker, proxy).certificates(&names.map(ToString::to_string).collect(), Duration::ZERO).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn proxy_name(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.ingress.proxy") }

fn routes_file() -> String { format!("{DIRECTORY}/routes.toml") }

pub(super) async fn retained_proxy(docker: &Docker, project: &Project) -> Result<Option<String>, DeploymentError> {
    let name = proxy_name(project);
    let Some(held) = docker.container(&name).await? else { return Ok(None) };
    let owner = held.config.as_ref().and_then(|config| config.labels.as_ref());
    let id = held.id.filter(|_| project.owns(owner) && labelled(owner, WorkloadLabel::Ingress) == Some(&name));
    id.map(Some).ok_or_else(|| DeploymentError::Destination { name, reason: "the native ingress identity could not be confirmed".to_owned() })
}

pub(crate) async fn observed(docker: &Docker, proxy: &str) -> Result<LoadedConfiguration, DriverError> { serving(docker, proxy).loaded().await }

fn serving<'docker>(docker: &'docker Docker, container: &str) -> Proxy<ProxyContainer<'docker>> {
    Proxy { host: ProxyContainer { docker, container: container.to_owned() }, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}
