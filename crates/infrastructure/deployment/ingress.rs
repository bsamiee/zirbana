use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use backon::{BackoffBuilder, ConstantBuilder};
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, EndpointSettings, ExecConfig, HostConfig, Mount, MountType, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, VolumeCreateRequest,
};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout_at};
use validated::Validated;
use zirbana::catalog::Member;
use zirbana::definition::Document;
use zirbana::dns::Zone;
use zirbana::environment::{Environment, Target, Visibility};
use zirbana::errors::grouped;
use zirbana::host::paths::RESOURCE_PREFIX;
use zirbana::identity::{Id, Kind, ProcessReference};
use zirbana::names::{Domain, Name};
use zirbana::process::Ready;
use zirbana_build::acquisition::Image;
use zirbana_docker::DockerError;
use zirbana_docker::archive::{read, written};
use zirbana_docker::container::Wanted;
use zirbana_docker::endpoint::{Daemon, Docker, Reach};
use zirbana_docker::project::{Label, Project, belongs, config_hash, labelled, labels, network};
use zirbana_docker::rollout::{Change, gone, inspect_container};
use zirbana_placement::placement::Placement;
use zirbana_shares::traefik::{Certificate, Listener, Observed, Route, Routes};
use zirbana_ssh::connection::Connection;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_vendors::account::Accounts;

use crate::DeploymentError;
use crate::network::connectivity::Paths;

// --- [MODEL] ----------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Backend {
    pub process: ProcessReference,
    pub id: String,
    pub port: NonZero<u16>,
}

#[derive(Clone, Copy)]
pub(crate) struct ContainerScope<'release> {
    pub origin: Option<IpAddr>,
    pub routed: &'release BTreeSet<Id<{ Kind::Container }>>,
    pub retained: Option<&'release BTreeSet<String>>,
}

impl ContainerScope<'_> {
    pub(crate) fn protects(self, container: &ContainerInspectResponse) -> bool { self.retained.zip(container.id.as_ref()).is_some_and(|(ids, id)| ids.contains(id)) }

    pub(crate) fn declared(project: &Project, container: &ContainerInspectResponse) -> Option<Id<{ Kind::Container }>> {
        let labels = container.config.as_ref().and_then(|config| config.labels.as_ref());
        let owned = belongs(labels, project) && [Label::Application, Label::Ingress, Label::Session].into_iter().all(|key| labelled(labels, key).is_none());
        labelled(labels, Label::Name).filter(|_| owned)?.parse().ok()
    }

    pub(crate) async fn completed(self, docker: &Docker, project: &Project, desired: &BTreeSet<&Id<{ Kind::Container }>>) -> Result<(), DeploymentError> {
        let mut names = self.routed.iter().filter(|id| desired.contains(id)).cloned().collect::<BTreeSet<_>>();
        for id in self.retained.into_iter().flatten() {
            let Some(container) = inspect_container(docker, id).await? else { continue };
            let Some(owned) = Self::declared(project, &container) else { continue };
            if desired.contains(&owned) {
                names.insert(owned);
            } else {
                zirbana_docker::rollout::retire_container(docker, project, id).await?;
            }
        }
        for id in names {
            zirbana_docker::replacement::complete_handover(docker, project, &zirbana_docker::project::name(project, id.name())).await?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum Entry {
    Traefik,
    Private,
    Edge,
    Public,
    Tls,
}

impl Entry {
    const fn port(self) -> u16 {
        match self {
            Self::Traefik => zirbana::catalog::traefik::ADMIN_PORT.get(),
            Self::Private => 8081,
            Self::Edge => 8082,
            Self::Public => 80,
            Self::Tls => 443,
        }
    }

    fn flags(self) -> String {
        let name = <&str>::from(self);
        let port = self.port();
        let host = match self {
            Self::Traefik | Self::Private | Self::Edge | Self::Public | Self::Tls => "",
        };
        format!("--entryPoints.{name}.address={host}:{port}")
    }
}

#[derive(Deserialize, Serialize)]
struct Publication {
    proxy: String,
    previous: Option<Vec<u8>>,
    retired: BTreeSet<SocketAddr>,
    release: Release,
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Release {
    configuration: Vec<u8>,
    backends: BTreeMap<SocketAddr, BackendLocation>,
    names: BTreeSet<Domain>,
}

impl Release {
    fn configuration(&self) -> Result<Routes, DeploymentError> { Ok(Routes::read(&self.configuration)?) }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
struct BackendLocation {
    machine: Name,
    container: String,
    port: NonZero<u16>,
    origin: Option<IpAddr>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PublicationTarget<'route> {
    Direct(&'route Zone),
    Tunnel(&'route Zone, &'route zirbana::provider::cloudflare::Tunnel),
}

// --- [PROXY] ----------------------------------------------------------------------------

const DIRECTORY: &str = "/var/lib/traefik";
const RESOLVER: &str = "public";

struct Gateway<'deployment> {
    docker: &'deployment Docker,
    project: &'deployment Project,
    owner: &'deployment Id<{ Kind::Machine }>,
    bridge: String,
    name: String,
    file: String,
}

impl<'deployment> Gateway<'deployment> {
    fn new(docker: &'deployment Docker, project: &'deployment Project, owner: &'deployment Id<{ Kind::Machine }>) -> Self {
        Self { docker, project, owner, bridge: network(project).name, name: proxy_name(project), file: format!("{DIRECTORY}/routes.toml") }
    }

    async fn identity(&self) -> Result<Option<String>, DeploymentError> { retained_proxy(self.docker, self.project).await }

    fn ownership(&self, name: &str) -> HashMap<String, String> {
        let mut ownership = labels(self.project);
        ownership.insert(Label::Name.to_string(), name.to_owned());
        ownership.insert(Label::Ingress.to_string(), name.to_owned());
        ownership
    }

    async fn container(&self, daemon: &Daemon, (public, private): (&[IpAddr], &BTreeSet<IpAddr>), certificates: Option<&zirbana::environment::Acme>) -> Result<String, DeploymentError> {
        let identity = format!("{}.state", self.name);
        let ownership = self.ownership(&self.name);
        let held = self.identity().await?;
        let volume = gone(self.docker.inspect_volume(&identity).await)?;
        let volume = match (volume, held.as_ref()) {
            (Some(volume), _) => volume,
            (None, Some(_)) => return Err(refused(self.owner.name(), format!("retained ingress state {identity} is missing"))),
            (None, None) =>
                self.docker.create_volume(VolumeCreateRequest { name: Some(identity.clone()), labels: Some(ownership.clone()), ..VolumeCreateRequest::default() }).await.map_err(DockerError::from)?,
        };
        ownership
            .iter()
            .all(|(key, value)| volume.labels.get(key) == Some(value))
            .then_some(())
            .ok_or_else(|| refused(self.owner.name(), format!("foreign volume {identity} occupies ingress storage")))?;
        let public = public
            .iter()
            .map(|address| match address {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            })
            .collect::<BTreeSet<_>>();
        let entries = [Entry::Private, Entry::Edge, Entry::Traefik].into_iter().chain((!public.is_empty()).then_some(Entry::Public)).chain(certificates.map(|_| Entry::Tls));
        let ports = [(Entry::Private, private), (Entry::Public, &public)]
            .into_iter()
            .chain(certificates.map(|_| (Entry::Tls, &public)))
            .filter(|(_, addresses)| !addresses.is_empty())
            .map(|(entry, addresses)| {
                let port = entry.port().to_string();
                let bindings = addresses.iter().map(|host| PortBinding { host_ip: Some(host.to_string()), host_port: Some(port.clone()) }).collect();
                (format!("{port}/tcp"), Some(bindings))
            })
            .chain(core::iter::once((format!("{}/tcp", Entry::Traefik.port()), Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(String::new()) }]))))
            .collect::<HashMap<_, _>>();
        let exposed = ports.keys().cloned().collect();
        let args = [
            "traefik".to_owned(),
            "--api.insecure=true".to_owned(),
            "--api.dashboard=false".to_owned(),
            "--global.checkNewVersion=false".to_owned(),
            format!("--providers.file.directory={DIRECTORY}"),
        ];
        let acme = certificates.into_iter().flat_map(|account| {
            let path = format!("--certificatesResolvers.{RESOLVER}.acme");
            let entry = <&str>::from(Entry::Public);
            let https = <&str>::from(Entry::Tls);
            [
                format!("{path}.storage={DIRECTORY}/acme.json"),
                format!("{path}.email={}", account.email),
                format!("{path}.httpChallenge.entryPoint={entry}"),
                format!("--entryPoints.{entry}.http.redirections.entryPoint.to={https}"),
            ]
            .into_iter()
            .chain(account.directory.as_ref().map(move |directory| format!("{path}.caServer={directory}")))
        });
        let host = HostConfig {
            mounts: Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(identity), target: Some(DIRECTORY.to_owned()), ..Mount::default() }]),
            port_bindings: Some(ports),
            ..HostConfig::default()
        };
        let body = ContainerCreateBody {
            cmd: Some(args.into_iter().chain(entries.map(Entry::flags)).chain(acme).collect()),
            exposed_ports: Some(exposed),
            host_config: Some(host),
            ..ContainerCreateBody::default()
        };
        crate::application::ready_bridge(self.docker, self.project).await?;
        self.converge(daemon, &self.name, Member::Traefik, body).await?;
        self.identity().await?.ok_or_else(|| refused(self.owner.name(), "Docker did not return the ingress proxy identity"))
    }

    async fn converge(&self, daemon: &Daemon, name: &str, member: Member, mut body: ContainerCreateBody) -> Result<(), DeploymentError> {
        let image = Image::resolve(member);
        let wanted_image = image.selector();
        let host = body.host_config.get_or_insert_default();
        host.network_mode = Some(self.bridge.clone());
        host.restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() });
        body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(self.bridge.clone(), EndpointSettings::default())])) });
        body.image = Some(wanted_image.name.clone());
        let fingerprint = config_hash(&body)?;
        let mut ownership = self.ownership(name);
        ownership.insert(Label::ConfigHash.to_string(), fingerprint);
        let wanted = Wanted { name: name.to_owned(), body: ContainerCreateBody { labels: Some(ownership), ..body }, gate: None, started: true, image: wanted_image, uploads: Vec::new() };
        let change = match inspect_container(self.docker, name).await? {
            None => Change::Create(Box::new(wanted)),
            Some(held) => zirbana_docker::rollout::plan_container(self.docker, &wanted, &held).await?,
        };
        match change {
            Change::Create(_) | Change::Recreate { .. } => {
                image.acquire_for(self.docker, &daemon.platform).await?;
            }
            _ => {}
        }
        match member {
            Member::Traefik => Box::pin(zirbana_docker::rollout::stage_change(self.docker, change)).await?,
            _ => Box::pin(zirbana_docker::rollout::changed(self.docker, change)).await?,
        }
        Ok(())
    }

    async fn connector(&self, daemon: &Daemon, connector: &edge::Connector) -> Result<(), DeploymentError> {
        let name = format!("{}-{}", self.name, connector.tunnel.id);
        let body = ContainerCreateBody {
            cmd: Some(["tunnel", "--no-autoupdate", "run"].map(str::to_owned).into()),
            env: Some(vec![format!("TUNNEL_TOKEN={}", connector.token.expose_secret())]),
            ..ContainerCreateBody::default()
        };
        self.converge(daemon, &name, Member::Cloudflared, body).await
    }

    async fn endpoint(&self, (docker, origin): (&Docker, Option<IpAddr>), machine: &Name, id: &str, port: NonZero<u16>) -> Result<(SocketAddr, BackendLocation), DeploymentError> {
        inspect_container(docker, id)
            .await?
            .and_then(|held| {
                let socket = self.address(&held, origin, port)?;
                let container = held.id?;
                Some((socket, BackendLocation { machine: machine.clone(), container, port, origin }))
            })
            .ok_or_else(|| refused(self.owner.name(), format!("backend {id} has no running ingress socket on {}", origin.map_or_else(|| self.bridge.clone(), |ip| ip.to_string()))))
    }

    fn address(&self, held: &ContainerInspectResponse, origin: Option<IpAddr>, port: NonZero<u16>) -> Option<SocketAddr> {
        let ownership = held.config.as_ref()?.labels.as_ref();
        let state = held.state.as_ref()?;
        let running = belongs(ownership, self.project) && state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true);
        let network = held.network_settings.as_ref().filter(|_| running)?;
        match origin {
            Some(ip) => {
                let target = format!("{port}/tcp");
                zirbana_docker::network::bindings(network.ports.as_ref())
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

// --- [PLAN] -----------------------------------------------------------------------------

pub(crate) fn preflight(environment: &Environment, placement: &Placement) -> Result<(), DeploymentError> {
    let Some(owner) = placement.ingress.as_ref() else {
        return placement.routes.is_empty().then_some(()).ok_or_else(|| refused(environment.id.name(), "no ingress gateway has been assigned"));
    };
    let machines = environment.machines.iter().any(|machine| machine.id == *owner);
    machines.then_some(()).ok_or_else(|| refused(owner.name(), "the ingress machine is absent from the environment"))?;
    let reachable = |machine: &Id<{ Kind::Machine }>| machine == owner || placement.path(owner, machine).is_some();
    placement.routes.iter().try_for_each(|route| {
        let placed = match &route.route.target {
            Target::Process(reference) => placement.processes.iter().find(|run| run.process == *reference).is_some_and(|run| run.on.iter().all(|(machine, _)| reachable(machine))),
            Target::Container(id) => placement.resources.containers.iter().find(|container| container.id == *id).is_some_and(|container| reachable(&container.on)),
            Target::Identity => return Err(refused(owner.name(), "identity service routes require a deployed directory")),
        };
        placed.then_some(()).ok_or_else(|| refused(owner.name(), format!("no durable private network from the ingress machine to all backends of {}", route.zone.domain)))
    })
}

// --- [RELEASE] --------------------------------------------------------------------------

pub(crate) fn origins(paths: &Paths<'_>) -> Result<BTreeMap<Name, IpAddr>, DeploymentError> {
    let placement = paths.placement;
    let Some(gateway) = placement.ingress.as_ref() else { return Ok(BTreeMap::new()) };
    let processes = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            Target::Process(process) => Some(process),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let units = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            Target::Container(container) => Some(container),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    placement
        .processes
        .iter()
        .filter(|run| processes.contains(&run.process))
        .flat_map(|run| run.on.iter().map(|(machine, _)| machine))
        .chain(placement.resources.containers.iter().filter(|container| units.contains(&container.id)).map(|container| &container.on))
        .filter(|machine| *machine != gateway)
        .unique()
        .map(|machine| paths.between(gateway, machine).map(|addresses| (machine.name().clone(), *addresses.first())).map_err(DeploymentError::from))
        .collect()
}

pub(crate) async fn reconcile(
    (document, project): (&Document, &Project),
    (paths, origins): (&Paths<'_>, &BTreeMap<Name, IpAddr>),
    engines: &BTreeMap<Name, (Connection, Docker, Daemon)>,
    assigned_backends: &BTreeMap<Name, Vec<Backend>>,
    (claim, revision): (&mut Claim<'_>, Revision),
    accounts: &Accounts,
    bound: NonZero<usize>,
) -> Result<(), DeploymentError> {
    let (environment, placement) = (paths.environment, paths.placement);
    let (assigned, routes) = (placement.ingress.as_ref(), placement.routes.as_slice());
    let prior = claim
        .state()
        .journal()
        .iter()
        .filter_map(|(id, operation)| match &id.target {
            OperationTarget::Ingress(machine) => Some(((operation.at(), id.revision), machine)),
            _ => None,
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, machine)| machine.clone());
    let owner = match (assigned, prior.as_ref()) {
        (Some(assigned), Some(held)) if assigned != held =>
            return Err(refused(assigned.name(), format!("ingress is owned by {}; its listener and certificate state must move before changing the owner", held.name()))),
        (Some(assigned), _) => assigned,
        (None, Some(held)) if routes.is_empty() => held,
        (None, None) if routes.is_empty() => return Ok(()),
        (None, _) => return Err(refused(environment.id.name(), "no ingress gateway has been assigned")),
    };
    let (connection, docker, daemon) = engines.get(owner.name()).ok_or_else(|| refused(owner.name(), "the ingress machine has no running Docker engine"))?;
    let within = document.timeout.map_or_else(|| Duration::from(Ready::within()), Duration::from);
    if routes.is_empty() {
        return detach(project, docker, owner, claim, revision, within).await;
    }
    let gateway = Gateway::new(docker, project, owner);
    let engine = |machine: &Name| -> Result<(&Docker, Option<IpAddr>), DeploymentError> {
        match (machine == owner.name(), engines.get(machine), origins.get(machine).copied()) {
            (true, Some((_, engine, _)), _) => Ok((engine, None)),
            (false, Some((_, engine, _)), Some(origin)) => Ok((engine, Some(origin))),
            _ => Err(refused(machine, "the backend has no private route to the ingress gateway")),
        }
    };
    let targets = stream::iter(routes)
        .map(async |stated| {
            let domain = stated.fqdn.clone();
            let sources = match &stated.route.target {
                Target::Process(reference) => {
                    let candidates = assigned_backends.iter().flat_map(|(machine, ported)| ported.iter().filter(move |backend| backend.process == *reference).map(move |backend| (machine, backend)));
                    stream::iter(candidates)
                        .map(async |(machine, backend)| gateway.endpoint(engine(machine)?, machine, &backend.id, backend.port).await)
                        .buffer_unordered(bound.get())
                        .try_collect::<Vec<_>>()
                        .await?
                }
                Target::Container(id) => {
                    let container = placement.resources.containers.iter().find(|container| container.id == *id).ok_or_else(|| refused(owner.name(), format!("{id} has no deployment assignment")))?;
                    let port = container.port.ok_or_else(|| refused(container.on.name(), format!("{id} has no ingress port")))?;
                    vec![gateway.endpoint(engine(container.on.name())?, container.on.name(), &zirbana_docker::project::name(project, id.name()), port).await?]
                }
                Target::Identity => return Err(refused(owner.name(), "identity service routes require a deployed directory")),
            };
            let endpoints = NEBTreeSet::try_from_set(sources.iter().map(|(address, _)| *address).collect()).ok_or_else(|| refused(owner.name(), format!("{domain} has no ready backend")))?;
            Ok::<_, DeploymentError>((stated, domain, endpoints, sources))
        })
        .buffered(bound.get())
        .try_collect::<Vec<_>>()
        .await?;
    let zones = targets
        .iter()
        .filter_map(|(stated, domain, ..)| {
            let route = &stated.route;
            (route.visibility == Visibility::Public).then(|| {
                let zone = route
                    .zone
                    .as_ref()
                    .or(environment.zone.as_ref())
                    .filter(|zone| *zone.id() == stated.zone)
                    .ok_or_else(|| refused(owner.name(), format!("the DNS authority for {domain} is absent from the declaration")))?;
                let target = match route.edge.as_ref() {
                    None => PublicationTarget::Direct(zone),
                    Some(zirbana::provider::cloudflare::Edge::Tunnel(tunnel)) => PublicationTarget::Tunnel(zone, tunnel),
                };
                Ok::<_, DeploymentError>((domain, [target]))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let public = grouped::<_, _, Vec<_>>(zones)
        .into_iter()
        .map(|(host, values)| values.into_iter().all_equal_value().map(|target| (host, target)).map_err(|_| refused(owner.name(), format!("{host} has conflicting DNS or edge destinations"))))
        .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let direct = public
        .iter()
        .filter_map(|(&domain, target)| match target {
            PublicationTarget::Direct(zone) => Some((domain, *zone)),
            PublicationTarget::Tunnel(_, _) => None,
        })
        .collect::<Vec<_>>();
    let ingress = environment.ingress.as_ref();
    let certificate = ingress.and_then(|ingress| ingress.certificates.as_ref()).filter(|_| !direct.is_empty());
    let public_addresses = match (direct.is_empty(), ingress.map(|ingress| ingress.addresses.as_slice())) {
        (true, _) => Vec::new(),
        (false, Some(addresses @ [_, ..])) => addresses.to_vec(),
        (false, Some([]) | None) => vec![connection.host().parse::<IpAddr>().map_err(|_| refused(owner.name(), "public routes need a declared ingress address when SSH uses a name"))?],
    };
    let desired = Routes::new(targets.iter().map(|(route, host, backends, _)| {
        let listener = match (route.route.visibility, route.route.edge.as_ref(), certificate) {
            (Visibility::Private, _, _) => Listener::Http { entry_point: Entry::Private.into() },
            (Visibility::Public, Some(_), _) => Listener::Http { entry_point: Entry::Edge.into() },
            (Visibility::Public, None, None) => Listener::Http { entry_point: Entry::Public.into() },
            (Visibility::Public, None, Some(_)) => Listener::Https { entry_point: Entry::Tls.into(), resolver: RESOLVER },
        };
        Route { host, path: route.route.path.as_ref(), listener, backends, response_timeout: route.route.timeout.map(Duration::from) }
    }))?;
    let backends = backend_locations(owner.name(), targets.iter().flat_map(|(_, _, _, sources)| sources))?;
    let subnets = environment.subnets_for(owner).map(|(_, subnet)| subnet.cidr).collect::<Vec<_>>();
    let private = match subnets.as_slice() {
        [] => BTreeSet::new(),
        subnets => paths.active(owner)?.filter(|address| subnets.iter().any(|subnet| subnet.contains(address))).collect(),
    };
    let names = certificate.into_iter().flat_map(|_| direct.iter().map(|(host, _)| (*host).clone())).collect();
    let release = Release { configuration: desired.configuration()?, backends, names };
    let tunnels = public.into_iter().filter_map(|(host, target)| match target {
        PublicationTarget::Tunnel(zone, tunnel) => Some((host, zone, tunnel)),
        PublicationTarget::Direct(_) => None,
    });
    let id = OperationId { revision, target: OperationTarget::Ingress(owner.clone()), action: OperationAction::Publish };
    claim.intend(&id, Timestamp::now(), Some(owner.clone())).await?;
    let published = async {
        let proxy = gateway.container(daemon, (&public_addresses, &private), certificate).await?;
        gateway
            .switch(proxy, release, None, (claim, id.clone()), (within, bound), async |writer, deadline| {
                for &(domain, zone) in &direct {
                    let target = dns::Destination::Direct { origins: &public_addresses, ttl: ingress.and_then(|entry| entry.ttl) };
                    dns::published((project, owner), (domain, zone), target, writer, revision, accounts, deadline.saturating_duration_since(Instant::now())).await?;
                }
                let connectors = edge::prepare((project, owner), tunnels, (&gateway.name, Entry::Edge.port()), writer, revision, accounts).await?;
                for connector in &connectors {
                    gateway.connector(daemon, connector).await?;
                    edge::published(connector, (project, owner), writer, revision, accounts, deadline.saturating_duration_since(Instant::now())).await?;
                }
                Ok(())
            })
            .await
    }
    .await;
    match published {
        Ok(()) => Ok(zirbana_docker::replacement::complete_handover(docker, project, &gateway.name).await?),
        Err(error) if claim.state().journal().get(&id).is_some_and(|operation| operation.receipts().is_empty()) => {
            let restored = Box::pin(zirbana_docker::replacement::rollback_handover(docker, project, &gateway.name)).await.map_err(DeploymentError::from);
            DeploymentError::cleaned(Err(error), restored)
        }
        Err(error) => Err(error),
    }
}

fn backend_locations<'release>(machine: &Name, sources: impl Iterator<Item = &'release (SocketAddr, BackendLocation)>) -> Result<BTreeMap<SocketAddr, BackendLocation>, DeploymentError> {
    grouped::<_, _, Vec<_>>(sources.map(|(address, location)| (*address, [location])))
        .into_iter()
        .map(|(address, owners)| {
            owners.into_iter().all_equal_value().map(|location| (address, location.clone())).map_err(|_| refused(machine, format!("several backend containers share ingress socket {address}")))
        })
        .collect::<Validated<_, _>>()
        .ok()
        .map_err(DeploymentError::observations)
}

fn publication(operation: &Operation) -> Result<Option<Publication>, DeploymentError> {
    operation
        .receipts()
        .first()
        .map(|receipt| match receipt {
            NativeReceipt::Route { state } => Ok(serde_path_to_error::deserialize(state)?),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "the ingress journal has a different operation's receipt").into()),
        })
        .transpose()
}

fn active_publications(state: &Snapshot) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Operation)> {
    let active = state
        .releases()
        .map(|held| held.revision)
        .chain(state.journal().unsettled().filter_map(|(id, _)| (id.action == OperationAction::Drain && matches!(id.target, OperationTarget::Ingress(_))).then_some(id.revision)))
        .collect::<BTreeSet<_>>();
    state.journal().iter().filter_map(move |(id, operation)| match &id.target {
        OperationTarget::Ingress(owner) if id.action == OperationAction::Publish && (operation.outcome().is_none() || active.contains(&id.revision)) => Some((owner, operation)),
        _ => None,
    })
}

pub(crate) fn retained_backends(state: &Snapshot) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> {
    let receipts = active_publications(state).filter_map(|(_, operation)| publication(operation).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(grouped(receipts.into_iter().flat_map(|held| held.release.backends.into_values().map(|backend| (backend.machine, [backend.container])))))
}

pub(crate) fn occupied(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    for (owner, operation) in active_publications(state) {
        let found =
            publication(operation)?.is_some_and(|held| owner == machine && !held.release.backends.is_empty() || held.release.backends.values().any(|backend| &backend.machine == machine.name()));
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Gateway<'_> {
    async fn probe(&self, proxy: &str, endpoints: impl Iterator<Item = SocketAddr>, within: Duration, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        self.docker
            .reachable_from(proxy, &endpoints.collect(), bound, within)
            .await
            .into_iter()
            .try_for_each(|(endpoint, result)| result.map_err(|source| refused(self.owner.name(), format!("the ingress network cannot reach its backend {endpoint}: {source}"))))
    }

    async fn switch(
        &self,
        proxy: String,
        release: Release,
        expected: Option<&Routes>,
        (claim, id): (&mut Claim<'_>, OperationId),
        (within, bound): (Duration, NonZero<usize>),
        publish: impl AsyncFnOnce(&mut Claim<'_>, Instant) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let Self { docker, owner, .. } = self;
        let deadline = observation_deadline(within)?;
        claim.intend(&id, Timestamp::now(), Some((*owner).clone())).await?;
        let operation = claim.state().journal().get(&id).ok_or_else(|| refused(owner.name(), "the ingress publication has no recorded intent"))?;
        let settled = operation.outcome() == Some(&OperationOutcome::Applied);
        let ready = release.configuration()?;
        let installed = read(docker, &proxy, &self.file).await?.filter(|bytes| !bytes.is_empty());
        let publication = match publication(operation)? {
            Some(held) if held.proxy == proxy && held.release == release && (installed.as_deref() == Some(release.configuration.as_slice()) || !settled && installed == held.previous) => held,
            Some(_) => return Err(refused(owner.name(), "the native proxy changed after this publication was dispatched")),
            None => {
                let active = observe_until(deadline, async || observed(docker, &proxy).await.map(Some)).await?;
                if expected.is_some_and(|before| !before.loaded(&active)) {
                    return Err(refused(owner.name(), "the live ingress configuration drifted from the recorded release"));
                }
                let desired = release.backends.keys().copied().collect::<BTreeSet<_>>();
                let retired = &active.upstreams().collect::<BTreeSet<_>>() - &desired;
                let prepared = Publication { proxy, previous: installed.clone(), retired, release };
                claim.receive(&id, NativeReceipt::Route { state: serde_json::to_value(&prepared)? }).await?;
                prepared
            }
        };
        let target = publication.release.configuration.as_slice();
        if settled {
            Box::pin(publish(claim, deadline)).await?;
            observe_until(deadline, async || publication.active(docker, &ready).await).await?;
        } else {
            self.probe(&publication.proxy, ready.upstreams(), deadline.saturating_duration_since(Instant::now()), bound).await?;
            let converged = async {
                if installed.as_deref() != Some(target) {
                    self.install(&publication.proxy, Some(target)).await?;
                }
                observe_until(deadline, async || Ok(ready.loaded(&observed(docker, &publication.proxy).await?).then_some(()))).await?;
                Box::pin(publish(claim, deadline)).await?;
                observe_until(deadline, async || publication.active(docker, &ready).await).await
            }
            .await;
            match converged {
                Ok(certificates) => finish(claim, &id, certificates).await?,
                Err(error) => {
                    let restored = async {
                        let previous = publication.previous.as_deref();
                        self.install(&publication.proxy, previous).await?;
                        let routes = Routes::read(previous.unwrap_or_default())?;
                        await_observation(within, async || Ok(routes.loaded(&observed(docker, &publication.proxy).await?).then_some(()))).await
                    }
                    .await;
                    return DeploymentError::cleaned(Err(error), restored);
                }
            }
        }
        if !publication.retired.is_empty() {
            let drain = OperationId { action: OperationAction::Drain, ..id };
            if claim.state().journal().get(&drain).is_none_or(|prior| prior.outcome() != Some(&OperationOutcome::Applied)) {
                claim.intend(&drain, Timestamp::now(), Some((*owner).clone())).await?;
                observe_until(deadline, async || publication.drained(docker).await)
                    .await
                    .map_err(|error| refused(owner.name(), format!("traffic switched, but old backends have not drained ({error})")))?;
                finish(claim, &drain, &publication.retired).await?;
            }
        }
        Ok(())
    }

    async fn install(&self, proxy: &str, configuration: Option<&[u8]>) -> Result<(), DockerError> {
        written(self.docker, proxy, &self.file, zirbana::catalog::traefik::USER, configuration.unwrap_or_default()).await
    }
}

impl Publication {
    async fn active(&self, docker: &Docker, routes: &Routes) -> Result<Option<BTreeMap<String, String>>, DeploymentError> {
        match routes.loaded(&observed(docker, &self.proxy).await?) {
            false => Ok(None),
            true if self.release.names.is_empty() => Ok(Some(BTreeMap::new())),
            true => certificates_cover(docker, &self.proxy, self.release.names.iter()).await,
        }
    }

    async fn drained(&self, docker: &Docker) -> Result<Option<()>, DeploymentError> { Ok(self.retired.is_disjoint(&established(docker, &self.proxy).await?).then_some(())) }
}

async fn finish(claim: &mut Claim<'_>, id: &OperationId, evidence: impl Serialize) -> Result<(), DeploymentError> {
    Ok(claim.complete(id, NativeReceipt::Route { state: serde_json::to_value(evidence)? }, Timestamp::now()).await?)
}

pub(crate) async fn detach(project: &Project, docker: &Docker, owner: &Id<{ Kind::Machine }>, claim: &mut Claim<'_>, revision: Revision, within: Duration) -> Result<(), DeploymentError> {
    let gateway = Gateway::new(docker, project, owner);
    let Some(proxy) = gateway.identity().await? else { return Ok(()) };
    let release = Release { configuration: Routes::new([])?.configuration()?, backends: BTreeMap::new(), names: BTreeSet::new() };
    let id = OperationId { revision, target: OperationTarget::Ingress(owner.clone()), action: OperationAction::Publish };
    gateway.switch(proxy, release, None, (claim, id), (within, crate::host::processors()?), async |_, _| Ok(())).await
}

async fn retained_proxy(docker: &Docker, project: &Project) -> Result<Option<String>, DeploymentError> {
    let name = proxy_name(project);
    inspect_container(docker, &name)
        .await?
        .map(|held| {
            let owner = held.config.as_ref().and_then(|config| config.labels.as_ref());
            held.id
                .filter(|_| belongs(owner, project) && labelled(owner, Label::Ingress) == Some(&name))
                .ok_or_else(|| DeploymentError::Destination { name, reason: "the native ingress identity could not be confirmed".to_owned() })
        })
        .transpose()
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let (routes, sockets) = tokio::join!(observed(docker, &proxy), established(docker, &proxy));
    Validated::from(sockets).map2(Validated::from(routes), |sockets, routes| sockets.into_iter().chain(routes.upstreams()).collect()).ok().map_err(DeploymentError::observations)
}

pub(crate) async fn active_public(docker: &Docker, project: &Project, host: &Domain) -> Result<bool, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(false) };
    let active = observed(docker, &proxy).await?;
    Ok([Entry::Public, Entry::Tls, Entry::Edge].into_iter().any(|entry| active.routes_host(entry.into(), host)))
}

// --- [OBSERVATION] ----------------------------------------------------------------------

fn proxy_name(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.ingress.proxy") }

fn observation_deadline(duration: Duration) -> io::Result<Instant> {
    Instant::now().checked_add(duration).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ingress deadline exceeds the host clock range"))
}

async fn await_observation<T>(duration: Duration, observe: impl AsyncFn() -> Result<Option<T>, DeploymentError>) -> Result<T, DeploymentError> {
    observe_until(observation_deadline(duration)?, observe).await
}

async fn observe_until<T>(deadline: Instant, observe: impl AsyncFn() -> Result<Option<T>, DeploymentError>) -> Result<T, DeploymentError> {
    let mut pauses = ConstantBuilder::default().without_max_times().build();
    let mut failure = None;
    loop {
        if Instant::now() >= deadline {
            break Err(failure.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "ingress did not converge before the deadline").into()));
        }
        match timeout_at(deadline, observe()).await {
            Ok(Ok(Some(value))) => break Ok(value),
            Ok(Ok(None)) => failure = None,
            Ok(Err(error)) => failure = Some(error),
            Err(timeout) => break Err(failure.unwrap_or_else(|| io::Error::from(timeout).into())),
        }
        sleep(pauses.next().unwrap_or_default().min(deadline.saturating_duration_since(Instant::now()))).await;
    }
}

async fn observed(docker: &Docker, proxy: &str) -> Result<Observed, DeploymentError> { queried(docker, proxy, "/api/rawdata").await }

async fn certificates_cover<'name>(docker: &Docker, proxy: &str, names: impl Iterator<Item = &'name Domain>) -> Result<Option<BTreeMap<String, String>>, DeploymentError> {
    let certificates = queried::<Vec<Certificate>>(docker, proxy, &format!("/api/certificates?per_page={}", isize::MAX)).await?;
    Ok(Certificate::cover(certificates, names, Timestamp::now()))
}

async fn queried<T: serde::de::DeserializeOwned>(docker: &Docker, proxy: &str, query: &str) -> Result<T, DeploymentError> {
    let held = inspect_container(docker, proxy).await?.ok_or_else(|| DockerError::Unanswered { subject: proxy.to_owned() })?;
    let binding = held.network_settings.as_ref().and_then(|network| network.ports.as_ref()?.get(&format!("{}/tcp", Entry::Traefik.port()))?.as_ref()).and_then(|ports| {
        ports.iter().find_map(|binding| {
            let ip = binding.host_ip.as_deref()?.parse::<Ipv4Addr>().ok()?;
            let port = binding.host_port.as_deref()?.parse::<NonZero<u16>>().ok()?;
            (ip == Ipv4Addr::LOCALHOST).then_some(port)
        })
    });
    match binding {
        Some(port) => {
            static HTTP: tokio::sync::OnceCell<reqwest::Client> = tokio::sync::OnceCell::const_new();
            let client = HTTP.get_or_try_init(async || reqwest::Client::builder().no_proxy().build()).await.map_err(io::Error::other)?;
            let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
            let tunnel = match docker.reach() {
                Reach::Machine(connection) => Some(connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), target.into()).await?),
                Reach::Socket(_) | Reach::Lima(_) => None,
            };
            let port = tunnel.as_ref().map_or(port, zirbana_ssh::forward::Forward::port);
            let observed = async {
                let request = client.get(format!("http://{}:{port}{query}", Ipv4Addr::LOCALHOST));
                let request = match &tunnel {
                    Some(_) => request.header(reqwest::header::CONNECTION, "close"),
                    None => request,
                };
                let response = request.send().await.map_err(io::Error::other)?.error_for_status().map_err(io::Error::other)?.bytes().await.map_err(io::Error::other)?;
                Ok(zirbana::wire::read(&response)?)
            }
            .await;
            let closed = match tunnel {
                Some(tunnel) => tunnel.close().await.map_err(DeploymentError::from),
                None => Ok(()),
            };
            DeploymentError::cleaned(observed, closed)
        }
        None => Ok(local_query(docker, proxy, query).await?),
    }
}

async fn established(docker: &Docker, proxy: &str) -> Result<BTreeSet<SocketAddr>, DeploymentError> { Ok(docker.active_tcp_peers(proxy, None).await?) }

pub(crate) async fn local_query<T: serde::de::DeserializeOwned>(docker: &Docker, proxy: &str, query: &str) -> Result<T, crate::DriverError> {
    let listen = SocketAddr::from((Ipv4Addr::LOCALHOST, Entry::Traefik.port()));
    let command = ["wget", "-qO", "-", &format!("http://{listen}{query}")].map(str::to_owned);
    let response = docker.output(proxy, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
    Ok(zirbana::wire::read(&response).map_err(io::Error::other)?)
}

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

pub(crate) mod dns;
pub(crate) mod edge;
mod repair;
mod rollback;

pub(crate) use repair::repair;
pub(crate) use rollback::{rollback, rollback_machines, rollback_source};
