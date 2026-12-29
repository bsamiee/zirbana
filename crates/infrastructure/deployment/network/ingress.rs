use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as};
use tokio::sync::Mutex;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::hosting::ResourceKind;
use zirbana::names::{Domain, Name};
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Edge, Hostname, Visibility};
use zirbana_docker::containers::{id_of, is_running, labels, ports};
use zirbana_docker::{Docker, Project, projects::Observation};
use zirbana_placement::catalog::instance;
use zirbana_placement::placement::{Addressed, Intent, Placement};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Request;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{Backend, Drain, Endpoint, Expected, LoadedConfiguration, Probe, Proxy, Release, Route, RouteError, Routes, Switch, SwitchError, Switched, revision};
use zirbana_service_manager::supervision::Stop;
use zirbana_state::records::Revision;

use self::gateway::RESOLVER;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::host::ownership;
use crate::network::connectivity::Paths;
use crate::state::release::{Running, evidence};
use crate::state::{Claim, Snapshot, claimed};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dns;
pub(crate) mod edge;
mod exposure;
mod gateway;
pub(crate) mod liveness;

// --- [VALUES] --------------------------------------------------------------------------

const LOADS_WITHIN: Duration = Duration::from_mins(1);

pub(crate) const ROUTES: &str = "routes";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    pub gateway: Id<{ Kind::Machine }>,
    pub proxy: String,
    pub switch: Switch,
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    pub backends: BTreeMap<Name, BTreeSet<String>>,
}

impl Publication {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let backends = crate::state::renames::rekey(self.backends, |name| renames.name::<{ Kind::Machine }>(name))?;
        Ok(Self { gateway: self.gateway.renamed(renames), backends, ..self })
    }

    pub(crate) fn is_empty(&self) -> bool { self.switch.routes.is_empty() }

    pub(crate) fn settled(self) -> Self { Self { switch: self.switch.settled(), ..self } }

    // --- [REVISIONS]

    fn label(Revision { at, id }: Revision) -> String { format!("{id}_{}", at.as_microsecond()) }

    pub(crate) fn revision(route: &str, service: &str) -> Option<Revision> {
        let (id, micros) = revision(route, service)?.split_once('_')?;
        Some(Revision { at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?, id: id.parse().ok()? })
    }

    // --- [TRAFFIC]

    async fn proxy<'docker>(&self, docker: &'docker Docker, project: &Project) -> Result<Proxy<Container<'docker>>, DeploymentError> {
        running_proxy(docker, project).await?.ok_or_else(|| refused(self.gateway.name(), "the recorded ingress proxy is not running"))
    }

    pub(crate) async fn withdraw(&self, docker: &Docker, project: &Project) -> Result<(), DeploymentError> {
        let proxy = self.proxy(docker, project).await?;
        concluded(&self.switch.file, proxy.withdraw([&self.switch], LOADS_WITHIN).await)
    }

    pub(crate) async fn restore(&self, docker: &Docker, project: &Project) -> Result<(), DeploymentError> {
        let proxy = self.proxy(docker, project).await?;
        let Switched { drain, .. } = proxy.restore(&self.switch, LOADS_WITHIN).await?;
        drained(&self.switch.file, drain.map_err(DeploymentError::from))
    }

    pub(crate) async fn resume(&self, docker: &Docker, project: &Project) -> Result<(), DeploymentError> { Ok(self.proxy(docker, project).await?.resume([&self.switch], LOADS_WITHIN).await?) }
}

#[derive(Debug, Default)]
pub(crate) struct Published {
    pub standing: Option<Publication>,
    pub open: Option<Publication>,
}

#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub workload: Address,
    pub machine: Name,
    pub container: String,
    pub port: NonZero<u16>,
}

pub(crate) struct Ingress<'deployment> {
    gateway: Gateway<'deployment>,
    claim: &'deployment Claim,
    observed: &'deployment Observation,
    environment: &'deployment Environment,
    placement: &'deployment Placement,
    exposure: Exposure,
    proxy: Proxy<Container<'deployment>>,
    former: BTreeMap<&'deployment Domain, Vec<Entry>>,
    is_certified: bool,
    tunnels: Mutex<BTreeMap<Address, String>>,
    bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn declares(intent: &Intent, address: &Address) -> bool {
    match address.segments() {
        [Segment::Route(host)] => intent.routes.iter().any(|route| route.route.visibility == Visibility::Public && route.address.fqdn == *host),
        _ => intent.dependencies.declares(address),
    }
}

pub(crate) fn routed(placement: &Placement) -> BTreeMap<Address, Vec<&Addressed>> { grouped(placement.routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?), [route])))) }

pub(crate) fn served<'placement>(placement: &'placement Placement, workload: &Address) -> Option<(Vec<&'placement Id<{ Kind::Machine }>>, Duration)> {
    let containers = placement.resources.containers.iter().filter(|held| Address::from(&held.id) == *workload).map(|held| (vec![&held.on], &held.keep));
    let processes = placement.processes.iter().filter(|run| Address::from(&run.process) == *workload).map(|run| (run.on.keys().into_iter().collect(), &run.keep));
    containers.chain(processes).next().map(|(on, keep)| (on, keep.stop.within.into()))
}

pub(crate) fn unreachable(environment: &Environment, placement: &Placement) -> Vec<(Subject, DeploymentError)> {
    let Some(gateway) = &placement.ingress else { return Vec::new() };
    let is_reachable = |machine: &Id<{ Kind::Machine }>| machine == gateway || placement.path(gateway, machine).is_some();
    let unplaced = placement.routes.iter().filter_map(|route| {
        let Some(address) = route.route.target.declared() else {
            let reason = format!("no identity provider runs to answer at {}. Leave its route out, or lead it to an app that signs users in", route.address.fqdn);
            return Some((Segment::Instance(instance(ResourceKind::Identity.into())).into(), refused(environment.id.name(), reason)));
        };
        let is_placed = served(placement, address).is_some_and(|(on, _)| on.into_iter().all(is_reachable));
        let refusal = || refused(gateway.name(), format!("no durable private network from the ingress machine to all backends of {}", route.address.fqdn));
        (!is_placed).then(|| (claimed(address).into(), refusal()))
    });
    unplaced.collect()
}

pub(crate) fn origin(paths: &Paths<'_>, machine: &Id<{ Kind::Machine }>) -> Result<Option<IpAddr>, DeploymentError> {
    let mut serving = paths.placement.routes.iter().filter_map(|route| served(paths.placement, route.route.target.declared()?));
    let gateway = paths.placement.ingress.as_ref().filter(|gateway| *gateway != machine && serving.any(|(on, _)| on.contains(&machine)));
    Ok(gateway.map(|gateway| paths.between(gateway, machine)).transpose()?.map(|addresses| *addresses.first()))
}

pub(crate) fn owner(placement: &Placement, state: &Snapshot) -> Result<Option<Id<{ Kind::Machine }>>, DeploymentError> {
    match &placement.ingress {
        None => Ok(publications(state)?.into_iter().find(|(_, held)| !held.is_empty()).map(|(_, held)| held.gateway)),
        assigned => Ok(assigned.clone()),
    }
}

// --- [ENTRANCE]

pub(crate) const fn entry(Addressed { route, .. }: &Addressed, certified: bool) -> Entry {
    match (route.visibility, &route.edge) {
        (Visibility::Private, _) => Entry::Private,
        (Visibility::Public, Some(_)) => Entry::Edge,
        (Visibility::Public, None) if certified => Entry::Tls,
        (Visibility::Public, None) => Entry::Public,
    }
}

fn former_entries<'routes>(placement: &'routes Placement, leaving: &BTreeSet<&Domain>, loaded: &LoadedConfiguration) -> BTreeMap<&'routes Domain, Vec<Entry>> {
    let former = placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public && leaving.contains(&stated.address.fqdn));
    former
        .map(|Addressed { address: Hostname { fqdn, .. }, route }| {
            let entries: &[Entry] = match &route.edge {
                Some(Edge::Tunnel(_)) => &[Entry::Public, Entry::Tls],
                None => &[Entry::Edge],
            };
            (fqdn, entries.iter().copied().filter(|entry| loaded.routes_host(entry.point(), fqdn.as_ref())).collect())
        })
        .collect()
}

pub(crate) fn declared_routes(
    environment: &Environment,
    state: &Snapshot,
    placement: Option<&Placement>,
    routes: &[Addressed],
    loaded: Option<&LoadedConfiguration>,
) -> Result<BTreeMap<Address, Routes>, DeploymentError> {
    let former = placement.zip(loaded).map(|(placement, loaded)| dns::former(placement, state).map(|leaving| former_entries(placement, &leaving, loaded))).transpose()?.unwrap_or_default();
    let certified = environment.public_ingress(routes).is_some_and(|public| public.certificates.is_some());
    let declared = routes.iter().filter_map(|stated| {
        let entered = entries(stated, certified, &former).map(|entry| route(stated, entry, Vec::new()));
        Some((claimed(stated.route.target.declared()?), entered.collect::<Vec<_>>()))
    });
    grouped::<_, _, Vec<_>>(declared).into_iter().map(|(owner, routes)| Ok((owner, Routes::new(routes)?))).collect()
}

fn route(Addressed { address, route }: &Addressed, entry: Entry, backends: Vec<Backend>) -> Route<'_> {
    let (path, response_timeout) = (route.path.as_ref().map(AsRef::as_ref), route.timeout.map(Duration::from));
    Route { entry_point: entry.point(), host: Some(address.fqdn.as_ref()), path, response_timeout, backends, .. }
}

fn entries<'former>(stated: &Addressed, certified: bool, former: &'former BTreeMap<&Domain, Vec<Entry>>) -> impl Iterator<Item = Entry> + use<'former> {
    let previous = former.get(&stated.address.fqdn).filter(|_| stated.route.visibility == Visibility::Public);
    iter::once(entry(stated, certified)).chain(previous.into_iter().flatten().copied())
}

impl<'deployment> Ingress<'deployment> {
    pub(crate) async fn open(
        gateway: Gateway<'deployment>,
        claim: &'deployment Claim,
        observed: &'deployment Observation,
        (environment, placement): (&'deployment Environment, &'deployment Placement),
        exposure: Exposure,
        account: Option<&[u8]>,
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
        let (public, leaving) = (environment.public_ingress(&placement.routes), dns::former(placement, &claim.state())?);
        let (proxy, loaded) = gateway.open(observed, &exposure, public, account, public.is_none() && !leaving.is_empty(), bound).await?;
        let (former, is_certified) = (former_entries(placement, &leaving, &loaded), public.is_some_and(|public| public.certificates.is_some()));
        Ok(Self { gateway, claim, observed, environment, placement, exposure, proxy, former, is_certified, tunnels: Mutex::default(), bound })
    }

    // --- [ROUTES]

    pub(crate) async fn publish(
        &self,
        (file, version): (&str, Revision),
        routes: &[&Addressed],
        engines: impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        launched: impl IntoIterator<Item = Candidate>,
        Published { standing, open }: Published,
        mut record: impl AsyncFnMut(&Publication) -> Result<(), DeploymentError>,
    ) -> Result<Publication, DeploymentError> {
        let Self { gateway, placement, exposure, proxy, .. } = self;
        routes.iter().find_map(|stated| exposure.refusal(stated)).map_or(Ok(()), Err)?;
        let targets = routes.iter().filter_map(|stated| stated.route.target.declared()).collect::<BTreeSet<_>>();
        let containers = placement.resources.containers.iter().filter_map(|container| {
            let (workload, machine) = (Address::from(&container.id), container.on.name().clone());
            Some(Candidate { workload, machine, container: gateway.project.container_name(container.id.name()), port: container.port? })
        });
        let candidates = containers.chain(launched).filter(|candidate| targets.contains(&candidate.workload)).collect::<Vec<_>>();
        let locating = stream::iter(candidates).map(async |candidate| {
            let (backend, id) = self.locate(engines(&candidate.machine)?, &candidate).await?;
            Ok::<_, DeploymentError>(((candidate.workload, [backend]), (candidate.machine, [id])))
        });
        let (located, backends): (Vec<_>, Vec<_>) = locating.buffer_unordered(self.bound.get()).try_collect::<Vec<_>>().await?.into_iter().unzip();
        let (located, backends) = (grouped::<_, _, BTreeSet<_>>(located), grouped(backends));
        let missing = targets.iter().find(|target| !located.contains_key(**target));
        missing.map_or(Ok(()), |target| Err(refused(gateway.owner.name(), format!("{target} has no ready backend"))))?;

        let is_same_file = |publication: &Publication| publication.gateway == *gateway.owner && publication.switch.file == file;
        let standing = standing.filter(is_same_file);
        let verified = standing.as_ref().filter(|publication| open.is_none() && publication.proxy == proxy.host.id && publication.backends == backends);
        let earlier = open.as_ref().filter(|publication| is_same_file(publication)).or(standing.as_ref()).map(|publication| &publication.switch);
        let desired = routes.iter().flat_map(|&stated| {
            let upstreams = probed(stated, stated.route.target.declared().and_then(|target| located.get(target)));
            entries(stated, self.is_certified, &self.former).map(move |entry| route(stated, entry, upstreams.clone()))
        });
        let label = Publication::label(version);
        let drain_timeout = targets.iter().filter_map(|target| served(placement, target)).map(|(_, stops_within)| stops_within).max().unwrap_or(<Stop>::GRACE);
        let release =
            Release { file, routes: desired.collect(), drain_timeout, revision: Some(&label), verified: verified.map(|publication| &publication.switch.routes), interchangeable: &Entry::VISITORS };
        let publication = |switch: Switch| Publication { gateway: gateway.owner.clone(), proxy: proxy.host.id.clone(), switch, backends: backends.clone() };
        let save = async |switch: &Switch| {
            let current = match (&switch.previous, &standing) {
                (Some(_), _) => publication(switch.clone()),
                (None, Some(earlier)) => Publication { switch: switch.clone(), ..earlier.clone() },
                (None, None) => Publication { backends: BTreeMap::new(), ..publication(switch.clone()) },
            };
            record(&current).await
        };
        let switching = Box::pin(proxy.switch(release, earlier, LOADS_WITHIN, save));
        let Switched { switch, drain } = switching.await.map_err(|error| failed(file, error))?;
        drained(file, drain).map(|()| publication(switch))
    }

    async fn locate(&self, (docker, origin): (&Docker, Option<IpAddr>), Candidate { container, port, .. }: &Candidate) -> Result<((Endpoint, Option<String>), String), DeploymentError> {
        let Gateway { project, owner, .. } = &self.gateway;
        let network = project.network().name;
        let running = docker.container(container).await?.filter(|running| project.owns(labels(running)) && is_running(running));
        let endpoint = running.as_ref().and_then(|running| match origin {
            Some(ip) => ports::endpoint(running, *port, |address| *address == ip.to_canonical()).map(Endpoint::Socket),
            None => Container::endpoint(running, &network, *port),
        });
        let (running, endpoint) = running.zip(endpoint).ok_or_else(|| {
            let entrance = origin.map_or(network, |ip| ip.to_string());
            refused(owner.name(), format!("backend {container} has no running ingress socket on {entrance}"))
        })?;
        let probe = liveness::Probe::recorded(&running)?;
        let path = probe.as_ref().and_then(|probe| probe.on(*port)).map(str::to_owned);
        Ok(((endpoint, path), id_of(&running)?.to_owned()))
    }

    // --- [NAMES]

    pub(crate) async fn announce(&self, host: &Domain, accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let owner = self.gateway.owner.name();
        let stated = self.placement.routes.iter().find(|stated| stated.route.visibility == Visibility::Public && stated.address.fqdn == *host);
        let Addressed { address: Hostname { zone: declared, .. }, route } = stated.ok_or_else(|| refused(owner, format!("no public route leads {host} here")))?;
        let zone = &accounts.zone_client(declared).await?;
        if let Some(Edge::Tunnel(tunnel)) = &route.edge {
            let hostname = self.tunnels.lock().await.get(&edge::tunnel_of(declared)).cloned().ok_or_else(|| refused(owner, format!("the tunnel of {host} is not connected")))?;
            if let Some(rules) = accounts.cache_rules(declared, zone.zone()).await? {
                step.admit().await?;
                let project = ownership::owner(self.gateway.project);
                if tunnel.cache { rules.respect_origin(host.as_ref(), project).await } else { rules.withdraw(host.as_ref(), project).await }?;
            }
            return Ok(self.publish_records((declared, zone), dns::tunnel(host, &hostname)?, step, state).await?.outputs()?);
        }
        let hosts = BTreeSet::from([host.to_string()]);
        if self.is_certified && self.former.contains_key(host) {
            let early = self.certify(&hosts, step.remaining()? / 8, step).await?;
            early.map_or_else(|error| tracing::warn!(%host, %error, "no certificate came through the tunnel, so another is ordered once the records lead here"), drop);
        }
        let published = self.publish_records((declared, zone), dns::addresses(self.environment, host, &self.exposure.public)?, step, state).await?;
        if self.is_certified
            && let Err(error) = self.certify(&hosts, step.remaining()? / 2, step).await?
        {
            let returned = match dns::standing(state, &step.change.address)? {
                none if none.is_empty() => Ok(()),
                earlier => self.publish_records((declared, zone), earlier, step, state).await.map(drop),
            };
            return DeploymentError::cleaned(Err(error.into()), returned);
        }
        Ok(published.outputs()?)
    }

    async fn certify(&self, hosts: &BTreeSet<String>, within: Duration, step: &Step<'_, Address, DeploymentError>) -> Result<Result<BTreeMap<String, String>, RouteError>, DeploymentError> {
        match step.unless_drained(Box::pin(self.proxy.certify(RESOLVER, hosts, within))).await {
            Ok(ordered) => Ok(ordered),
            Err(stopped) => DeploymentError::cleaned(Err(stopped.into()), self.proxy.cancel_order(hosts).await.map_err(DeploymentError::from)),
        }
    }
}

fn probed(stated: &Addressed, located: Option<&BTreeSet<(Endpoint, Option<String>)>>) -> Vec<Backend> {
    let located = located.into_iter().flatten();
    let shared = located.clone().map(|(_, path)| path.as_deref()).all_equal_value().ok().flatten();
    let expected = shared.map_or(Expected::Answer, |_| Expected::Success);
    let path = shared.unwrap_or_else(|| liveness::fallback(stated));
    let probe = Probe { path: path.to_owned(), interval: liveness::INTERVAL, timeout: liveness::TIMEOUT, expected };
    located.map(|(endpoint, _)| Backend { endpoint: endpoint.clone(), probe: Some(probe.clone()) }).collect()
}

// --- [TRAFFIC]

fn concluded(subject: &str, withdrawn: Result<Result<Drain, RouteError>, SwitchError<RouteError>>) -> Result<(), DeploymentError> {
    withdrawn.map_err(|error| failed(subject, error.map(DeploymentError::from))).and_then(|drain| drained(subject, drain.map_err(DeploymentError::from)))
}

fn failed(subject: &str, error: SwitchError<DeploymentError>) -> DeploymentError {
    let (failure, returned) = match error {
        SwitchError::Refused(failure) => (failure, Ok(())),
        SwitchError::Unsaved(failure) => (failure.during("record the new routes, which serve"), Ok(())),
        SwitchError::Returned { failure, drain } => (failure, drained(subject, drain)),
        SwitchError::Unrestored { failure, restoring } => (failure, Err(restoring)),
    };
    match returned {
        Ok(()) => failure,
        Err(restoring) => failure.cleanup(restoring),
    }
}

fn drained(subject: &str, drain: Result<Drain, DeploymentError>) -> Result<(), DeploymentError> {
    let Drain { routed, connected, .. } = drain.map_err(|failure| failure.during("see which connections the backends that left still hold"))?;
    routed.is_empty().ok_or_else(|| DeploymentError::Reported(format!("backends of {subject} still routed by the proxy: {routed:?}")))?;
    if !connected.is_empty() {
        tracing::warn!(%subject, ?connected, "backends still hold connections after the stop period of their app");
    }
    Ok(())
}

pub(crate) async fn detach(project: &Project, docker: &Docker, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
    let Some(proxy) = running_proxy(docker, project).await? else { return Ok(()) };
    let loaded = proxy.answering(LOADS_WITHIN).await?;
    let prefix = project.name.split_once(".preview.").map(|(_, preview)| format!("{preview}-"));
    let active = loaded.files().filter(|file| prefix.as_ref().is_some_and(|prefix| file.starts_with(prefix))).map(|file| (file.to_owned(), Switch::unrecorded(file.to_owned(), <Stop>::GRACE)));
    let recorded = publications(state)?
        .into_iter()
        .map(|(_, publication)| publication)
        .filter(|publication| publication.gateway == *machine && !publication.is_empty())
        .filter(|publication| prefix.as_ref().is_none_or(|prefix| publication.switch.file.starts_with(prefix)))
        .map(|publication| (publication.switch.file.clone(), publication.switch));
    let files = active.chain(recorded).collect::<BTreeMap<_, _>>();
    concluded(&project.name, Box::pin(proxy.withdraw(files.values(), LOADS_WITHIN)).await)
}

pub(crate) async fn recover(docker: &Docker, project: &Project, machine: &Name, state: &Snapshot, within: Duration) -> Result<(), DeploymentError> {
    let recorded = recorded_publications(state)?.into_iter().map(|(_, publication)| publication);
    let recorded = recorded.filter(|publication| publication.gateway.name() == machine && !publication.is_empty()).collect::<Vec<_>>();
    if recorded.is_empty() {
        return Ok(());
    }
    let proxy = running_proxy(docker, project).await?.ok_or_else(|| refused(machine, "the recorded ingress proxy is absent"))?;
    Ok(proxy.resume(recorded.iter().map(|publication| &publication.switch), within).await?)
}

// --- [RECORDS]

pub(crate) fn publications(state: &Snapshot) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let held = state.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request)));
    published(held)
}

pub(crate) fn recorded_publications(state: &Snapshot) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let held = state.records.iter().filter_map(|(address, record)| Some((address, record.current.as_ref()?)));
    published(held)
}

fn published<'state>(held: impl Iterator<Item = (&'state Address, &'state Request<Address>)>) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let publications = held.map(|(address, request)| {
        let publication = match address.segments() {
            [Segment::App(_), Segment::Release] => Running::read(request)?.and_then(|running| running.routes),
            [Segment::Container(_), Segment::Ingress] => evidence(request, ROUTES)?,
            _ => None,
        };
        Ok(address.parent().zip(publication))
    });
    publications.filter_map(Result::transpose).collect()
}

pub(crate) fn file(environment: &Environment, owner: &Address, published: &[(Address, Publication)]) -> String {
    published.iter().find(|(held, _)| held == owner).map_or_else(
        || {
            let stem = environment.preview.then_some(environment.id.name()).map_or_else(|| owner.to_string(), |preview| format!("{preview}-{owner}")).replace([':', '/'], "-");
            match published.iter().find(|(_, held)| held.switch.file == stem) {
                Some(_) => format!("{stem}-{}", Uuid::new_v4().simple()),
                None => stem,
            }
        },
        |(_, held)| held.switch.file.clone(),
    )
}

pub(crate) fn retained_backends(state: &Snapshot) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> { Ok(grouped(publications(state)?.into_iter().flat_map(|(_, held)| held.backends))) }

pub(crate) fn occupied(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    Ok(publications(state)?.into_iter().any(|(_, held)| held.gateway == *machine && !held.backends.is_empty() || held.backends.contains_key(machine.name())))
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = running_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    Ok(proxy.active_backends().await?)
}

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::exposure::Entry;
pub use self::exposure::Exposure;
pub(crate) use self::gateway::{Gateway, account, close, retained_proxy, running_proxy};
