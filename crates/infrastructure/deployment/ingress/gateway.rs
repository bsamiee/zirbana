use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};

use async_trait::async_trait;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ExecConfig, HostConfig, Mount, MountType, VolumeCreateRequest};
use futures::future::OptionFuture;
use serde_json::Value;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::route::{Acme, Ingress};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports::{PublishedPort, publish};
use zirbana_docker::containers::{is_running, labels, name_of, ports};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::projects::replacement::{Handover, Member, Retention};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Label, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};
use zirbana_reverse_proxy::traefik::{Host, Proxy, Routes};

use super::{LOADS_WITHIN, Publication, Reach, refused};
use crate::DeploymentError;
use crate::changes::{Live, Standing};
use crate::containers::{pinned, write_file};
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

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, DeploymentError> { Ok(self.docker.read_file(&self.container, path, Limits { .. }).await?) }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), DeploymentError> {
        match contents {
            Some(contents) => Ok(write_file(self.docker, &self.container, path, USER, contents).await?),
            None => self.run(["rm", "-f", path]).await.map(drop),
        }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, DeploymentError> { self.run(["wget", "-qO", "-", url]).await }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
        match self.docker.container(&self.container).await? {
            Some(proxy) if !is_stopped(&proxy) => Ok(self.docker.tcp_peers(&self.container).await?),
            _ => Ok(BTreeSet::new()),
        }
    }

    async fn log(&self) -> Result<Vec<u8>, DeploymentError> { Ok(self.docker.tail_logs(&self.container, 1_000, Limits { within: LOADS_WITHIN, bytes: 1 << 20 }).await?.into_bytes()) }
}

struct Retained<'docker> {
    proxy: Proxy<ProxyContainer<'docker>>,
    is_stopped: bool,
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
        reach: &Reach,
        certificates: Option<&Acme>,
        account: Option<&[u8]>,
    ) -> Result<(String, LoadedConfiguration), DeploymentError> {
        let answered = async {
            let proxy = self.container(observed, reach, certificates).await?;
            if let Some(account) = account.filter(|_| certificates.is_some()) {
                self.adopt(&proxy, account).await?;
            }
            let loaded = serving(self.docker, &proxy).answering(LOADS_WITHIN).await?;
            Ok((proxy, loaded))
        };
        match Box::pin(answered).await {
            Ok(listening) if observed.replacing(self.project).is_empty() && self.held(observed).is_some_and(|held| held.id.as_ref() == Some(&listening.0)) => Ok(listening),
            Ok(listening) => Ok(self.docker.settle(self.project, &self.name, Handover::Complete).await.map(|()| listening)?),
            Err(error) => DeploymentError::cleaned(Err(error), Box::pin(self.docker.settle(self.project, &self.name, Handover::RollBack)).await.map_err(DeploymentError::from)),
        }
    }

    async fn adopt(&self, proxy: &str, account: &[u8]) -> Result<(), DeploymentError> {
        if read_account(self.docker, proxy).await?.is_some() {
            return Ok(());
        }
        let (uid, gid) = USER;
        self.docker.stop(proxy).await?;
        self.docker.upload(proxy, &[Upload { path: account_file(), uid, gid, bytes: account.to_vec().into(), .. }]).await?;
        self.docker.api().start_container(proxy, None).await.map_err(DockerError::from)?;
        Ok(())
    }

    fn held<'observed>(&self, observed: &'observed Observation) -> Option<&'observed ContainerInspectResponse> { observed.containers.iter().find(|held| name_of(held) == Some(&self.name)) }

    async fn container(&self, observed: &Observation, reach: &Reach, certificates: Option<&Acme>) -> Result<String, DeploymentError> {
        let volume = state_volume(&self.name);
        if !observed.volumes.iter().any(|held| held.name == volume) {
            self.held(observed).is_none().ok_or_else(|| refused(self.owner.name(), format!("retained ingress state {volume} is missing")))?;
            let marks = [NAMESPACE.key(Label::Name), NAMESPACE.key(WorkloadLabel::Ingress)].map(|label| (label, self.name.clone()));
            let labels = self.project.labels().into_iter().chain(marks).collect();
            self.docker.ensure_volume(&self.project.namespace, VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        }
        Ok(self.docker.converge_from(&self.spec(reach, certificates), observed).await?)
    }

    pub(crate) fn planned(&self, observed: &Observation, reach: &Reach, certificates: Option<&Acme>) -> Result<Live, DeploymentError> {
        let plan = Plan::new(self.project, &[self.spec(reach, certificates)], &[], observed)?;
        let installed = plan.steps.into_iter().find_map(|step| if let Change::Install(members) = step.change { members.into_iter().find(|member| member.spec.name == self.name) } else { None });
        let stops = self.held(observed).is_some_and(is_running);
        let (standing, interruption) = match installed {
            None => (Standing::Differs(BTreeSet::new()), Interruption::None),
            Some(Member { predecessor: None, .. }) => (Standing::Absent, Interruption::None),
            Some(Member { reasons, .. }) => (Standing::Differs(reasons.iter().map(ToString::to_string).collect()), if stops { Interruption::Service } else { Interruption::None }),
        };
        Ok(Live { standing, effects: (interruption, DataEffect::Retained), shown: Value::Null })
    }

    fn spec(&self, Reach { public, private, .. }: &Reach, certificates: Option<&Acme>) -> ContainerSpec {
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
            .filter_map(|(entry, addresses)| Some((NonZero::new(entry?.port())?, addresses)))
            .flat_map(|(port, addresses)| addresses.iter().map(move |&address| PublishedPort::tcp(port, address, Some(port))));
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
            host_config: Some(HostConfig {
                mounts: Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(state_volume(&self.name)), target: Some(DIRECTORY.to_owned()), ..Mount::default() }]),
                port_bindings: Some(publish(ports)),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        let probe = Probe { check: Some(Check::Command(startup.healthcheck())), within: LOADS_WITHIN };
        ContainerSpec { retention: Retention::Keep, ..self.service(&self.name, ServiceEngine::Traefik, probe, body) }
    }

    pub(super) fn service(&self, name: &str, engine: ServiceEngine, probe: Probe, body: ContainerCreateBody) -> ContainerSpec {
        let labels = Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Ingress), name.to_owned()), (NAMESPACE.key(Label::Manager), "ingress".to_owned())]));
        let service = ContainerSpec::service(self.project, name, pinned(engine.image()), &[], ContainerCreateBody { labels, ..body });
        ContainerSpec { name: name.to_owned(), probe, ..service }
    }

    // --- [BACKENDS]

    pub(crate) async fn restore(&self, Publication { change, .. }: &Publication) -> Result<(), DeploymentError> {
        match retained_proxy(self.docker, self.project).await? {
            Some(held) => held.proxy.restore(change, LOADS_WITHIN).await.map(drop),
            None => Ok(()),
        }
    }

    pub(super) async fn probe(&self, proxy: &str, routes: &Routes) -> Result<(), DeploymentError> {
        let unreached = self.docker.unreachable_from(proxy, &routes.upstreams().collect(), LOADS_WITHIN).await?;
        unreached.into_iter().next().map_or(Ok(()), |(endpoint, source)| Err(refused(self.owner.name(), format!("the ingress network cannot reach its backend {endpoint}: {source}"))))
    }

    pub(super) async fn endpoint(&self, (docker, origin): (&Docker, Option<IpAddr>), machine: &Name, id: &str, port: NonZero<u16>) -> Result<(SocketAddr, (Name, String)), DeploymentError> {
        let held = docker.container(id).await?;
        let located = held.and_then(|held| Some((self.address(&held, origin, port)?, (machine.clone(), held.id?))));
        located.ok_or_else(|| refused(self.owner.name(), format!("backend {id} has no running ingress socket on {}", origin.map_or_else(|| self.bridge.clone(), |ip| ip.to_string()))))
    }

    fn address(&self, held: &ContainerInspectResponse, origin: Option<IpAddr>, port: NonZero<u16>) -> Option<SocketAddr> {
        let network = held.network_settings.as_ref().filter(|_| self.project.owns(labels(held)) && is_running(held))?;
        match origin {
            Some(ip) => ports::endpoint(held, port, |address| *address == ip.to_canonical()),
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
    let reading = retained_proxy(docker, project).await?.map(async |held| read_account(docker, &held.proxy.host.container).await);
    Ok(OptionFuture::from(reading).await.transpose()?.flatten())
}

async fn read_account(docker: &Docker, proxy: &str) -> Result<Option<Vec<u8>>, DeploymentError> {
    Ok(docker.read_file(proxy, &account_file(), Limits { .. }).await?.filter(|account| !account.trim_ascii().is_empty()))
}

pub(crate) async fn close(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let listed = docker.project_containers(project).await?;
    let ours = listed.iter().filter(|held| labelled(held.labels.as_ref(), WorkloadLabel::Ingress).is_some()).filter_map(|held| held.id.as_deref());
    docker.remove_each(project, ours, bound).await?;
    Ok(docker.remove_volume(&state_volume(&proxy_name(project))).await?)
}

fn state_volume(proxy: &str) -> String { format!("{proxy}.state") }

pub(super) fn proxy_name(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.ingress.proxy") }

async fn retained_proxy<'docker>(docker: &'docker Docker, project: &Project) -> Result<Option<Retained<'docker>>, DeploymentError> {
    let name = proxy_name(project);
    let Some(held) = docker.container(&name).await? else { return Ok(None) };
    let is_ours = project.owns(labels(&held)) && labelled(labels(&held), WorkloadLabel::Ingress) == Some(&name);
    let is_stopped = is_stopped(&held);
    let retained = held.id.filter(|_| is_ours).map(|id| Retained { proxy: serving(docker, &id), is_stopped });
    retained.map(Some).ok_or_else(|| DeploymentError::Destination { name, reason: "the native ingress identity could not be confirmed".to_owned() })
}

pub(super) async fn running_proxy<'docker>(docker: &'docker Docker, project: &Project) -> Result<Option<Proxy<ProxyContainer<'docker>>>, DeploymentError> {
    Ok(retained_proxy(docker, project).await?.filter(|held| !held.is_stopped).map(|held| held.proxy))
}

fn is_stopped(held: &ContainerInspectResponse) -> bool { held.state.as_ref().and_then(|state| state.running) == Some(false) }

pub(super) fn serving<'docker>(docker: &'docker Docker, container: &str) -> Proxy<ProxyContainer<'docker>> {
    Proxy { host: ProxyContainer { docker, container: container.to_owned() }, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}
