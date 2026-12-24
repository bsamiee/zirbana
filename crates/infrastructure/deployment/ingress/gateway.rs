use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};

use async_trait::async_trait;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, EndpointSettings, ExecConfig, HostConfig, Mount, MountType, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, VolumeCreateRequest,
};
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::route::{Acme, Ingress};
use zirbana_docker::containers::{is_running, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::{Handover, Retention};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Label, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};
use zirbana_reverse_proxy::traefik::{Host, Proxy, Routes};

use super::{LOADS_WITHIN, Publication, refused};
use crate::DeploymentError;
use crate::containers::{pinned, read_file, write_file};
use crate::host::paths::RESOURCE_PREFIX;
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};
use crate::services::traefik::{ADMINISTRATION, USER};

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
    async fn run<const COUNT: usize>(&self, command: [&str; COUNT]) -> Result<Vec<u8>, DeploymentError> {
        let command = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
        Ok(self.docker.output(&self.container, command).await?)
    }
}

#[async_trait]
impl Host for ProxyContainer<'_> {
    type Error = DeploymentError;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, DeploymentError> { Ok(read_file(self.docker, &self.container, path).await?) }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), DeploymentError> {
        match contents {
            Some(contents) => Ok(write_file(self.docker, &self.container, path, USER, contents).await?),
            None => self.run(["rm", "-f", path]).await.map(drop),
        }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, DeploymentError> { self.run(["wget", "-qO", "-", url]).await }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
        match self.docker.container(&self.container).await? {
            Some(proxy) if is_running(&proxy) => Ok(self.docker.tcp_peers(&self.container).await?),
            _ => Ok(BTreeSet::new()),
        }
    }
}

pub(crate) struct Gateway<'deployment> {
    pub docker: &'deployment Docker,
    pub project: &'deployment Project,
    pub owner: &'deployment Id<{ Kind::Machine }>,
    pub name: String,
    bridge: String,
}

impl<'deployment> Gateway<'deployment> {
    pub(crate) fn new(docker: &'deployment Docker, project: &'deployment Project, owner: &'deployment Id<{ Kind::Machine }>) -> Self {
        Self { docker, project, owner, name: proxy_name(project), bridge: project.network().name }
    }

    // --- [CONTAINERS]

    pub(super) async fn listening(
        &self,
        observed: &Observation,
        addresses: (&[IpAddr], &BTreeSet<IpAddr>),
        certificates: Option<&Acme>,
        account: Option<&[u8]>,
    ) -> Result<(String, LoadedConfiguration), DeploymentError> {
        let answered = async {
            let proxy = self.container(observed, addresses, certificates).await?;
            if let Some(account) = account.filter(|_| certificates.is_some()) {
                write_file(self.docker, &proxy, &account_file(), USER, account).await?;
                self.docker.api().restart_container(&proxy, None).await.map_err(DockerError::from)?;
            }
            let loaded = serving(self.docker, &proxy).answering(LOADS_WITHIN).await?;
            loaded.map(|loaded| (proxy, loaded)).ok_or_else(|| refused(self.owner.name(), "the ingress proxy did not answer in time"))
        };
        match Box::pin(answered).await {
            Ok(listening) if observed.replacing(self.project).is_empty() && self.held(observed).is_some_and(|held| held.id.as_ref() == Some(&listening.0)) => Ok(listening),
            Ok(listening) => Ok(self.docker.settle(self.project, &self.name, Handover::Complete).await.map(|()| listening)?),
            Err(error) => DeploymentError::cleaned(Err(error), Box::pin(self.docker.settle(self.project, &self.name, Handover::RollBack)).await.map_err(DeploymentError::from)),
        }
    }

    fn held<'observed>(&self, observed: &'observed Observation) -> Option<&'observed ContainerInspectResponse> { observed.containers.iter().find(|held| name_of(held) == Some(&self.name)) }

    async fn container(&self, observed: &Observation, (public, private): (&[IpAddr], &BTreeSet<IpAddr>), certificates: Option<&Acme>) -> Result<String, DeploymentError> {
        let volume = state_volume(&self.name);
        if !observed.volumes.iter().any(|held| held.name == volume) {
            self.held(observed).is_none().ok_or_else(|| refused(self.owner.name(), format!("retained ingress state {volume} is missing")))?;
            let marks = [NAMESPACE.key(Label::Name), NAMESPACE.key(WorkloadLabel::Ingress)].map(|label| (label, self.name.clone()));
            let labels = self.project.labels().into_iter().chain(marks).collect();
            self.docker.ensure_volume(&self.project.namespace, VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        }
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
        self.converge(observed, &self.name, ServiceEngine::Traefik, body).await
    }

    pub(super) async fn converge(&self, observed: &Observation, name: &str, engine: ServiceEngine, mut body: ContainerCreateBody) -> Result<String, DeploymentError> {
        let host = body.host_config.get_or_insert_default();
        host.network_mode = Some(self.bridge.clone());
        host.restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() });
        body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(self.bridge.clone(), EndpointSettings::default())])) });
        body.labels = Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Ingress), name.to_owned()), (NAMESPACE.key(Label::Manager), "ingress".to_owned())]));
        let retention = if name == self.name { Retention::Keep } else { Retention::Remove };
        let spec = ContainerSpec { project: self.project.clone(), name: name.to_owned(), identity: name.to_owned(), image: pinned(engine.image()), body, retention, .. };
        Ok(self.docker.converge_from(&spec, observed).await?)
    }

    // --- [BACKENDS]

    pub(crate) async fn restore(&self, Publication { change, routes, .. }: &Publication) -> Result<(), DeploymentError> {
        match retained_proxy(self.docker, self.project).await? {
            Some(proxy) => serving(self.docker, &proxy).restore(change, routes, LOADS_WITHIN).await,
            None => Ok(()),
        }
    }

    pub(super) async fn probe(&self, proxy: &str, routes: &Routes, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let reached = self.docker.reachable_from(proxy, &routes.upstreams().collect(), bound, LOADS_WITHIN).await;
        let failed = reached.into_iter().find_map(|(endpoint, result)| Some((endpoint, result.err()?)));
        failed.map_or(Ok(()), |(endpoint, source)| Err(refused(self.owner.name(), format!("the ingress network cannot reach its backend {endpoint}: {source}"))))
    }

    pub(super) async fn endpoint(&self, (docker, origin): (&Docker, Option<IpAddr>), machine: &Name, id: &str, port: NonZero<u16>) -> Result<(SocketAddr, (Name, String)), DeploymentError> {
        let held = docker.container(id).await?;
        let located = held.and_then(|held| Some((self.address(&held, origin, port)?, (machine.clone(), held.id?))));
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn account_file() -> String { format!("{DIRECTORY}/{}", Startup::CERTIFICATES) }

pub(crate) async fn account(docker: &Docker, project: &Project) -> Result<Option<Vec<u8>>, DeploymentError> {
    Ok(OptionFuture::from(retained_proxy(docker, project).await?.map(async |proxy| read_file(docker, &proxy, &account_file()).await)).await.transpose()?.flatten())
}

pub(crate) async fn close(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let listed = docker.project_containers(project).await?;
    let ours = listed.iter().filter(|held| labelled(held.labels.as_ref(), WorkloadLabel::Ingress).is_some()).filter_map(|held| held.id.as_deref());
    let closing = stream::iter(ours).map(|id| docker.remove_owned(project, id)).buffer_unordered(bound.get()).filter_map(async |closed| closed.err()).collect::<Vec<_>>();
    DeploymentError::all(closing.await.into_iter().map(DeploymentError::from))?;
    Ok(docker.remove_volume(&state_volume(&proxy_name(project))).await?)
}

fn state_volume(proxy: &str) -> String { format!("{proxy}.state") }

pub(super) fn proxy_name(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.ingress.proxy") }

pub(super) async fn retained_proxy(docker: &Docker, project: &Project) -> Result<Option<String>, DeploymentError> {
    let name = proxy_name(project);
    let Some(held) = docker.container(&name).await? else { return Ok(None) };
    let owner = held.config.as_ref().and_then(|config| config.labels.as_ref());
    let id = held.id.filter(|_| project.owns(owner) && labelled(owner, WorkloadLabel::Ingress) == Some(&name));
    id.map(Some).ok_or_else(|| DeploymentError::Destination { name, reason: "the native ingress identity could not be confirmed".to_owned() })
}

pub(super) fn serving<'docker>(docker: &'docker Docker, container: &str) -> Proxy<ProxyContainer<'docker>> {
    Proxy { host: ProxyContainer { docker, container: container.to_owned() }, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}
