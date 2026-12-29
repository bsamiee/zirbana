use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use async_trait::async_trait;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ExecConfig, HostConfig, Mount, MountType, NetworkConnectRequest, NetworkDisconnectRequest, VolumeCreateRequest};
use futures::future::OptionFuture;
use http::StatusCode;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::reference::{Id, Kind};
use zirbana::route::{Addressed, Ingress, Visibility};
use zirbana::{environment::Environment, errors::Subject};
use zirbana_accounts::Observation;
use zirbana_compute::machines::Machine;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports::{PublishedPort, publish};
use zirbana_docker::containers::{is_running, labels, name_of, ports, temporary};
use zirbana_docker::networks;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::projects::replacement::{Handover, Retention};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Label, Project, projects};
use zirbana_docker::{containers::exec::Limits, containers::files::Upload};
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::{catalog::ServiceEngine, network::private_address, placement::Placement};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_reverse_proxy::traefik::configuration::Endpoint;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};
use zirbana_reverse_proxy::traefik::{Host, LoadedConfiguration, Proxy};
use zirbana_terminal::process::line;

use super::liveness;
use super::{LOADS_WITHIN, refused};
use crate::DeploymentError;
use crate::changes::{ObservedState, ResourceObservation};
use crate::containers::{pinned, write_file};
use crate::host::paths::RESOURCE_PREFIX;
use crate::inventory::{demand, ssh};
use crate::ownership::{NAMESPACE, WorkloadLabel, ingress_project, labelled};
use crate::services::traefik::{ADMINISTRATION, USER};
use crate::state::{Snapshot, claimed};

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/var/lib/traefik";

pub(super) const RESOLVER: &str = "public";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Entry {
    Private,
    Edge,
    Public,
    Tls,
}

impl Entry {
    pub(crate) const fn port(self) -> u16 {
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

// --- [EXPOSURE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Exposure {
    pub machine: Id<{ Kind::Machine }>,
    pub public: BTreeSet<IpAddr>,
    pub private: BTreeSet<IpAddr>,
}

impl Exposure {
    pub(crate) fn of(
        (environment, placement): (&Environment, &Placement),
        machine: &Id<{ Kind::Machine }>,
        (host, peers): (&ssh::Observation, &[Observation<Peer>]),
        (server, connected): (Option<&Observation<Machine>>, &str),
        reserved: Option<BTreeSet<IpAddr>>,
    ) -> Option<Self> {
        let addresses = BTreeMap::from([(machine.name().clone(), host.addresses()?)]);
        let mesh = demand::overlay_addresses(&addresses, peers).remove(machine.name()).unwrap_or_default();
        let active = addresses.into_values().next()?;
        let public = match environment.public_ingress(&placement.routes).map(|ingress| ingress.addresses.as_slice()) {
            None => BTreeSet::new(),
            Some([]) => {
                let reserved = reserved?;
                let supplied = server.map_or_else(|| connected.parse().into_iter().collect(), |server| server.observed.public.clone());
                let own = active.iter().copied().chain(supplied).map(|address| address.to_canonical()).filter(IpAddr::is_global);
                own.filter(|address| reserved.iter().all(|held| held.is_ipv4() != address.is_ipv4())).chain(reserved.iter().copied()).collect()
            }
            Some(stated) => stated.iter().copied().collect(),
        };
        let subnets = environment.subnets_for(machine).map(|(_, subnet)| subnet.cidr).collect::<Vec<_>>();
        let has_private = placement.routes.iter().any(|route| route.route.visibility == Visibility::Private);
        let is_joined = |address: &IpAddr| private_address(*address) && (mesh.contains(address) || subnets.iter().any(|subnet| subnet.contains(address)));
        Some(Self { machine: machine.clone(), public, private: active.into_iter().filter(|address| has_private && is_joined(address)).collect() })
    }

    pub(super) fn refusal(&self, Addressed { address, route }: &Addressed) -> Option<DeploymentError> {
        let reason = match (route.visibility, &route.edge) {
            (Visibility::Private, _) if self.private.is_empty() => "is private, and its ingress machine holds no address in a declared subnet or in the mesh, so nobody could reach it",
            (Visibility::Public, None) if self.public.is_empty() => "is public, and its ingress machine shows no public address. State the one that leads to it in `ingress.addresses`",
            _ => return None,
        };
        Some(refused(self.machine.name(), format!("the route {} {reason}", address.fqdn)))
    }

    pub(crate) fn refusals(&self, placement: &Placement) -> impl Iterator<Item = (Subject, DeploymentError)> {
        placement.routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?).into(), self.refusal(route)?)))
    }
}

impl fmt::Display for Exposure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, public, private } = self;
        write!(f, "routes enter at {machine}")?;
        (!public.is_empty()).then(|| write!(f, ", for everyone at {}", public.iter().format(", "))).transpose()?;
        (!private.is_empty()).then(|| write!(f, ", for its private networks at {} on port {}", private.iter().format(", "), Entry::Private.port())).transpose().map(drop)
    }
}

// --- [PROXY]

pub(crate) struct ProxyContainer<'docker> {
    pub docker: &'docker Docker,
    pub container: String,
}

impl ProxyContainer<'_> {
    async fn run<const COUNT: usize>(&self, command: [&str; COUNT]) -> Result<Vec<u8>, DeploymentError> {
        let command = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
        Ok(self.docker.output(&self.container, command).await?)
    }

    async fn account(&self) -> Result<Option<Vec<u8>>, DeploymentError> { Ok(self.read(&account_file()).await?.filter(|account| !account.trim_ascii().is_empty())) }
}

#[async_trait]
impl Host for ProxyContainer<'_> {
    type Error = DeploymentError;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, DeploymentError> { Ok(self.docker.read_file(&NAMESPACE, &self.container, path, Limits { .. }).await?) }

    async fn write(&self, path: &str, contents: Option<&[u8]>) -> Result<(), DeploymentError> {
        match contents {
            Some(contents) => Ok(write_file(self.docker, &self.container, path, USER, contents).await?),
            None => self.run(["rm", "-f", path]).await.map(drop),
        }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, DeploymentError> { self.run(["wget", "-qO", "-", url]).await }

    async fn resolve(&self, host: &str, port: NonZero<u16>) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
        let (id, bridge) = host.split_once('.').ok_or_else(|| DockerError::Missing { subject: host.to_owned() })?;
        let held = self.docker.container(id).await?.filter(is_running);
        Ok(held.iter().flat_map(|held| networks::addresses(held, bridge)).map(|ip| (ip, port.get()).into()).collect())
    }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
        match self.docker.container(&self.container).await? {
            Some(proxy) if !is_stopped(&proxy) => Ok(self.docker.tcp_peers(&self.container).await?),
            _ => Ok(BTreeSet::new()),
        }
    }

    async fn log(&self) -> Result<Vec<u8>, DeploymentError> { Ok(self.docker.tail_logs(&self.container, 1_000, Limits { within: LOADS_WITHIN, bytes: 1 << 20, .. }).await?.into_bytes()) }
}

pub(crate) struct Gateway<'deployment> {
    pub docker: &'deployment Docker,
    pub project: &'deployment Project,
    pub owner: &'deployment Id<{ Kind::Machine }>,
    pub name: String,
    frontend: Cow<'deployment, Project>,
}

impl<'deployment> Gateway<'deployment> {
    pub(crate) fn new(docker: &'deployment Docker, project: &'deployment Project, owner: &'deployment Id<{ Kind::Machine }>) -> Self {
        let frontend = ingress_project(project);
        Self { docker, project, owner, name: proxy_name(&frontend), frontend }
    }

    async fn observed<'seen>(&self, observed: &'seen projects::Observation, bound: NonZero<usize>) -> Result<Cow<'seen, projects::Observation>, DeploymentError> {
        match &self.frontend {
            Cow::Borrowed(_) => Ok(Cow::Borrowed(observed)),
            Cow::Owned(project) => Ok(Cow::Owned(projects::Observation { retain_others: true, ..self.docker.observe_project(project, bound).await? })),
        }
    }

    // --- [CONTAINERS]

    pub(super) async fn listening(
        &self,
        observed: &projects::Observation,
        exposure: &Exposure,
        public: Option<&Ingress>,
        account: Option<&[u8]>,
        keeps: bool,
        bound: NonZero<usize>,
    ) -> Result<(Proxy<ProxyContainer<'deployment>>, LoadedConfiguration), DeploymentError> {
        let observed = self.observed(observed, bound).await?;
        let observed = observed.as_ref();
        let shared = matches!(self.frontend, Cow::Owned(_));
        let held = self.held(observed);
        let keeps = keeps || public.is_none() && self.has_peers(held);
        let converged = match held.filter(|held| keeps && is_running(held)).and_then(|held| held.id.clone()) {
            Some(running) => Ok(running),
            None => Box::pin(self.container(observed, exposure, public, bound)).await,
        };
        let rollback = converged.as_ref().ok().or_else(|| held?.id.as_ref()).cloned();
        let answered = async {
            let proxy = serving(self.docker, converged?);
            if let Some(account) = account.filter(|_| !shared && public.is_some_and(|public| public.certificates.is_some()))
                && proxy.host.account().await?.is_none()
            {
                let (uid, gid) = USER;
                self.docker.restart_with(&proxy.host.container, vec![Upload { path: account_file(), uid, gid, bytes: account.to_vec().into(), .. }]).await?;
            }
            let current = held.filter(|held| held.id.as_ref() == Some(&proxy.host.container));
            let network = shared.then(|| self.project.network()).filter(|network| current.is_none_or(|container| !bridges(container, &self.frontend).contains(network.name.as_str())));
            if let Some(network) = network {
                let id = self.docker.ensure_network(&self.project.namespace, network).await?;
                self.docker.api().connect_network(&id, NetworkConnectRequest { container: proxy.host.container.clone(), endpoint_config: None }).await?;
            }
            let loaded = proxy.answering(LOADS_WITHIN).await?;
            Ok((proxy, loaded))
        };
        match Box::pin(answered).await {
            Ok((proxy, loaded)) => Ok(self.docker.settle(&self.frontend, &proxy.host.container, Handover::Complete).await.map(|()| (proxy, loaded))?),
            Err(error) => {
                let undone = OptionFuture::from(rollback.as_deref().map(|id| Box::pin(self.docker.settle(&self.frontend, id, Handover::RollBack)))).await.transpose();
                DeploymentError::cleaned(Err(error), undone.map(drop).map_err(DeploymentError::from))
            }
        }
    }

    fn held<'observed>(&self, observed: &'observed projects::Observation) -> Option<&'observed ContainerInspectResponse> { observed.containers.iter().find(|held| name_of(held) == Some(&self.name)) }

    fn has_peers(&self, held: Option<&ContainerInspectResponse>) -> bool {
        matches!(self.frontend, Cow::Owned(_)) && held.is_some_and(|held| bridges(held, &self.frontend).iter().any(|name| *name != self.project.network().name))
    }

    async fn container(&self, observed: &projects::Observation, exposure: &Exposure, public: Option<&Ingress>, bound: NonZero<usize>) -> Result<String, DeploymentError> {
        let volume = state_volume(&self.name);
        if !observed.volumes.iter().any(|held| held.name == volume && self.frontend.owns_volume(held, None) && labelled(Some(&held.labels), WorkloadLabel::Ingress) == Some(&self.name)) {
            self.held(observed).is_none().ok_or_else(|| refused(self.owner.name(), format!("retained ingress state {volume} is missing")))?;
            let marks = [NAMESPACE.key(Label::Name), NAMESPACE.key(WorkloadLabel::Ingress)].map(|label| (label, self.name.clone()));
            let labels = self.frontend.labels().into_iter().chain(marks).collect();
            self.docker.ensure_volume(&self.project.namespace, VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        }
        let plan = self.plan(observed, exposure, public)?;
        self.docker
            .apply_plan(&self.frontend, plan, bound)
            .await?
            .remove(&projects::plan::Resource::Container(self.name.clone()))
            .ok_or_else(|| refused(self.owner.name(), format!("proxy {} did not start", self.name)))
    }

    fn plan(&self, observed: &projects::Observation, exposure: &Exposure, public: Option<&Ingress>) -> Result<Plan, DeploymentError> {
        let plan = Plan::new(&self.frontend, &[self.spec(exposure, public)], &[], observed)?;
        let conflicts = self.has_peers(self.held(observed)) && plan.steps.iter().any(|step| matches!(step.change, Change::Install(_)));
        (!conflicts)
            .then_some(plan)
            .ok_or_else(|| refused(self.owner.name(), "the active previews on this machine use a different ingress configuration. Keep the same ports and ACME account or retire them first"))
    }

    pub(crate) async fn planned(&self, observed: &projects::Observation, exposure: &Exposure, public: Option<&Ingress>, bound: NonZero<usize>) -> Result<ResourceObservation, DeploymentError> {
        let observed = self.observed(observed, bound).await?;
        let observed = observed.as_ref();
        let held = self.held(observed);
        let reuse = public.is_none() && self.has_peers(held) && held.is_some_and(is_running);
        let plan = (!reuse).then(|| self.plan(observed, exposure, public)).transpose()?;
        let replacing = plan.into_iter().flat_map(|plan| plan.steps).find_map(|step| if let Change::Install(members) = step.change { Some(members) } else { None });
        let (status, interruption) = match (held, replacing) {
            (None, _) => (ObservedState::Absent, Interruption::None),
            (Some(held), _) if !is_running(held) => (ObservedState::Differs(BTreeSet::from(["State.Status".to_owned()])), Interruption::None),
            (Some(_), Some(members)) => (ObservedState::Differs(members.iter().flat_map(|member| &member.reasons).map(ToString::to_string).collect()), Interruption::Service),
            (Some(held), None) if matches!(self.frontend, Cow::Owned(_)) && !bridges(held, &self.frontend).contains(self.project.network().name.as_str()) =>
                (ObservedState::Absent, Interruption::None),
            (Some(_), None) => (ObservedState::Same, Interruption::None),
        };
        Ok(ResourceObservation { status, effects: (interruption, DataEffect::Retained), shown: Value::Null, .. })
    }

    fn spec(&self, Exposure { public: addresses, private, .. }: &Exposure, public: Option<&Ingress>) -> ContainerSpec {
        let certificates = public.and_then(|public| public.certificates.as_ref());
        let open = [public.map(|_| Entry::Public), certificates.map(|_| Entry::Tls)].into_iter().flatten();
        let families = [Some(Ipv4Addr::UNSPECIFIED.into()), addresses.iter().any(IpAddr::is_ipv6).then_some(Ipv6Addr::UNSPECIFIED.into())];
        let ports = private.iter().map(|&address| (Entry::Private, address)).chain(open.clone().cartesian_product(families.into_iter().flatten()));
        let ports = ports.filter_map(|(entry, address)| {
            let port = NonZero::new(entry.port())?;
            Some(PublishedPort::tcp(port, address, Some(port)))
        });
        let directory = certificates.and_then(|account| account.directory.as_ref()).map(|directory| directory.as_ref().to_string());
        let startup = Startup {
            administration: ADMINISTRATION,
            routes: DIRECTORY,
            entry_points: &[Entry::Private, Entry::Edge].into_iter().chain(open).map(EntryPoint::from).collect::<Vec<_>>(),
            ping: None,
            resolver: certificates.map(|account| Resolver { name: RESOLVER, email: account.email.as_ref(), directory: directory.as_deref(), http: Entry::Public.into(), https: Entry::Tls.into() }),
        };
        let body = ContainerCreateBody {
            cmd: Some(core::iter::once("traefik".to_owned()).chain(startup.arguments()).chain(Startup::metrics_arguments()).collect()),
            host_config: Some(HostConfig {
                mounts: Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(state_volume(&self.name)), target: Some(DIRECTORY.to_owned()), ..Mount::default() }]),
                port_bindings: Some(publish(ports)),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        let probe = Probe { check: Some(Check::Command(startup.healthcheck())), within: LOADS_WITHIN, .. };
        let service = Self::service(&self.frontend, &self.name, ServiceEngine::Traefik, probe, body);
        ContainerSpec { retention: Retention::Keep, allow_extra_networks: matches!(self.frontend, Cow::Owned(_)), ..service }
    }

    pub(super) fn service(project: &Project, name: &str, engine: ServiceEngine, probe: Probe, body: ContainerCreateBody) -> ContainerSpec {
        let labels = Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Ingress), name.to_owned()), (NAMESPACE.key(Label::Manager), "ingress".to_owned())]));
        let service = ContainerSpec::service(project, name, pinned(engine.image()), &[], ContainerCreateBody { labels, ..body });
        ContainerSpec { name: name.to_owned(), probe, ..service }
    }

    // --- [BACKENDS]

    pub(super) async fn endpoint(&self, (docker, origin): (&Docker, Option<IpAddr>), id: &str, port: NonZero<u16>) -> Result<(Endpoint, String, Option<String>), DeploymentError> {
        let (held, bridge) = (docker.container(id).await?, self.project.network().name);
        let held = held.filter(|held| self.project.owns(labels(held)) && is_running(held));
        let probe = held.as_ref().map(liveness::Probe::recorded).transpose()?.flatten();
        let located = held.and_then(|held| {
            let socket = match origin {
                Some(ip) => ports::endpoint(&held, port, |address| *address == ip.to_canonical()).map(Endpoint::Socket),
                None => {
                    let attached = held.network_settings.as_ref()?.networks.as_ref()?.get(&bridge)?;
                    let inspected = held.id.as_deref()?;
                    let short = attached.dns_names.as_ref()?.iter().find(|name| inspected.starts_with(name.as_str()) && name.len() == 12)?;
                    Some(Endpoint::Name { host: format!("{short}.{bridge}"), port })
                }
            };
            socket.zip(held.id)
        });
        located
            .map(|(endpoint, inspected)| (endpoint, inspected, probe.as_ref().and_then(|probe| probe.on(port)).map(str::to_owned)))
            .ok_or_else(|| refused(self.owner.name(), format!("backend {id} has no running ingress socket on {}", origin.map_or(bridge, |ip| ip.to_string()))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROBES]

pub(super) async fn status(helper: &temporary::Container, backend: &Endpoint, host: &str, path: &str) -> Result<StatusCode, DeploymentError> {
    let seconds = liveness::TIMEOUT.as_secs().to_string();
    let url = format!("http://{backend}{path}");
    let header = format!("Host: {host}");
    let command =
        ["curl", "--noproxy", "*", "--globoff", "--path-as-is", "--silent", "--show-error", "--output", "/dev/null", "--max-time", &seconds, "--write-out", "%{http_code}", "--header", &header, &url];
    let answer = helper.run(command.map(str::to_owned).into(), Limits { within: liveness::INTERVAL, .. }).await?;
    let code = answer.success(|| line(command)).map_err(DockerError::exited(helper.id()))?;
    StatusCode::from_bytes(&code).map_err(|error| DeploymentError::Reported(format!("backend {backend} at {host}{path}: {error}")))
}

// --- [CERTIFICATES]

fn account_file() -> String { format!("{DIRECTORY}/{}", Startup::CERTIFICATES) }

pub(crate) async fn account(docker: &Docker, project: &Project) -> Result<Option<Vec<u8>>, DeploymentError> {
    let Some((proxy, _)) = retained_proxy(docker, project).await? else { return Ok(None) };
    proxy.host.account().await
}

// --- [PROXIES]

fn bridges<'held>(held: &'held ContainerInspectResponse, frontend: &Project) -> BTreeSet<&'held str> {
    let primary = frontend.network().name;
    held.network_settings.iter().flat_map(|settings| &settings.networks).flat_map(HashMap::keys).map(String::as_str).filter(|name| *name != primary).collect()
}

pub(crate) async fn close(docker: &Docker, project: &Project, machine: &Id<{ Kind::Machine }>, state: &Snapshot, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let frontend = ingress_project(project);
    let name = proxy_name(&frontend);
    let remove = async |owner: &Project| {
        let listed = docker.project_containers(owner).await?;
        let ours = listed.iter().filter(|held| labelled(held.labels.as_ref(), WorkloadLabel::Ingress).is_some()).filter_map(|held| held.id.as_deref());
        Ok::<_, DeploymentError>(docker.remove_each(owner, ours, bound).await?)
    };
    let other = if matches!(frontend, Cow::Owned(_))
        && let Some(held) = docker.container(&name).await?
    {
        let attached = bridges(&held, &frontend);
        let network = project.network().name;
        let others = attached.iter().any(|bridge| *bridge != network);
        let owner = frontend.owns(labels(&held)) && labelled(labels(&held), WorkloadLabel::Ingress) == Some(&name);
        owner.ok_or_else(|| refused(machine.name(), format!("cannot identify preview proxy {name}")))?;
        if others && !is_running(&held) {
            docker.restart(&name).await?;
        }
        others.then(|| (attached.contains(network.as_str()), network, held.id.clone()))
    } else {
        None
    };
    super::detach(project, docker, machine, state).await?;
    remove(project).await?;
    if let Some((attached, network, container)) = other {
        if attached {
            let container = container.ok_or_else(|| refused(machine.name(), format!("cannot identify preview proxy {name}")))?;
            docker.api().disconnect_network(&network, NetworkDisconnectRequest { container, force: None }).await?;
        }
        return Ok(());
    }
    if let Cow::Owned(shared) = &frontend {
        remove(shared).await?;
        docker.remove_owned_network(shared, &shared.network().name).await?;
    }
    let volume = state_volume(&name);
    if let Some(held) = docker.volume(&volume).await? {
        (frontend.owns_volume(&held, None) && labelled(Some(&held.labels), WorkloadLabel::Ingress) == Some(&name))
            .ok_or_else(|| refused(machine.name(), format!("the proxy does not own volume {volume}")))?;
        docker.remove_volume(&volume).await?;
    }
    Ok(())
}

fn state_volume(proxy: &str) -> String { format!("{proxy}.state") }

pub(super) fn proxy_name(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.ingress.proxy") }

pub(crate) async fn retained_proxy<'docker>(docker: &'docker Docker, project: &Project) -> Result<Option<(Proxy<ProxyContainer<'docker>>, bool)>, DeploymentError> {
    let project = ingress_project(project);
    let name = proxy_name(&project);
    let Some(held) = docker.container(&name).await? else { return Ok(None) };
    let is_ours = project.owns(labels(&held)) && labelled(labels(&held), WorkloadLabel::Ingress) == Some(&name);
    let is_stopped = is_stopped(&held);
    let retained = held.id.filter(|_| is_ours).map(|id| (serving(docker, id), is_stopped));
    retained.map(Some).ok_or_else(|| DeploymentError::Destination { name, reason: "the native ingress identity could not be confirmed".to_owned() })
}

pub(crate) async fn running_proxy<'docker>(docker: &'docker Docker, project: &Project) -> Result<Option<Proxy<ProxyContainer<'docker>>>, DeploymentError> {
    Ok(retained_proxy(docker, project).await?.filter(|(_, is_stopped)| !is_stopped).map(|(proxy, _)| proxy))
}

fn is_stopped(held: &ContainerInspectResponse) -> bool { held.state.as_ref().and_then(|state| state.running) == Some(false) }

fn serving(docker: &Docker, container: String) -> Proxy<ProxyContainer<'_>> { Proxy { host: ProxyContainer { docker, container }, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() } }
