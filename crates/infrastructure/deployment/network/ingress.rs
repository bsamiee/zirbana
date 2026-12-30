use core::num::NonZero;
use core::{iter, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use secrecy::SecretSlice;
use tokio::time::sleep;
use zirbana::decoding::read;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::hosting::ResourceKind;
use zirbana::names::{Hostname, Name, RoutePath};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Addressed, Edge, Ingress, Issuance, Route, Visibility};
use zirbana_docker::containers::health;
use zirbana_docker::projects::{Observation, plan::Policy};
use zirbana_docker::{Docker, Label, Project};
use zirbana_placement::catalog::instance;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::EntryPoint;
use zirbana_reverse_proxy::traefik::{self, Expected, HttpBackend, HttpRoute, LoadedConfiguration, Proxies, Proxy};
use zirbana_service_manager::supervision::Check;
use zirbana_state::Scope;

use self::publications::Unserved;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership;
use crate::machines::connections;
use crate::services;
use crate::state::work::routes::{Carrier, Entrance, Exposure, Publication, Routes};
use crate::state::{Claim, Snapshot, claimed};

// --- [MODULES] -------------------------------------------------------------------------

mod attendance;
mod clusters;
pub(crate) mod dns;
pub(crate) mod edge;
mod exposure;
mod gateway;
pub(crate) mod moves;
mod publications;
mod tls;
mod withdrawal;

// --- [VALUES] --------------------------------------------------------------------------

const LOADS_WITHIN: Duration = Duration::from_mins(1);
const IDLE_WITHIN: Duration = Duration::from_secs(2);

pub(crate) const PROBE_INTERVAL: Duration = Duration::from_secs(5);
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROUTES]

#[derive(Debug, Clone, Copy)]
pub(crate) struct LedRoute<'route> {
    pub hostname: &'route Hostname,
    pub route: &'route Route,
    pub edge: Option<&'route Edge>,
}

impl<'route> From<&'route Addressed> for LedRoute<'route> {
    fn from(Addressed { hostname, route, .. }: &'route Addressed) -> Self { Self { hostname, route, edge: route.edge.as_ref() } }
}

impl<'route> LedRoute<'route> {
    pub(crate) const fn entry(self, certified: bool) -> Entry {
        match (self.route.visibility, self.edge) {
            (Visibility::Private, _) => Entry::PrivateTls,
            (Visibility::Public, Some(_)) => Entry::Edge,
            (Visibility::Public, None) if certified => Entry::Tls,
            (Visibility::Public, None) => Entry::Public,
        }
    }

    fn entries<'former>(self, certified: bool, former: &'former BTreeMap<&Hostname, Vec<Entry>>) -> impl Iterator<Item = Entry> + use<'former> {
        let previous = former.get(self.hostname).filter(|_| self.route.visibility == Visibility::Public);
        iter::once(self.entry(certified)).chain(previous.into_iter().flatten().copied())
    }

    pub(crate) fn address(self) -> (&'route Hostname, Visibility, Vec<Cow<'route, [u8]>>) {
        let segments = self.route.path.iter().flat_map(RoutePath::segments).filter(|segment| !segment.is_empty());
        (self.hostname, self.route.visibility, segments.collect())
    }

    fn path(self) -> Option<&'route str> { self.route.path.as_ref().map(AsRef::as_ref) }

    fn http(self, entry_point: EntryPoint<'route>, revisions: BTreeMap<&'route str, traefik::Revision<HttpBackend>>) -> HttpRoute<'route> {
        HttpRoute { entry_point, host: Some(self.hostname.as_ref()), path: self.path(), response_timeout: self.route.timeout.map(Into::into), revisions, .. }
    }
}

impl Routes {
    pub(crate) fn led(&self) -> impl Iterator<Item = LedRoute<'_>> {
        self.hostnames.iter().flat_map(|(hostname, routes)| {
            let edge = |route: &Route| self.edges.get(hostname).filter(|_| route.visibility == Visibility::Public);
            routes.iter().map(move |route| LedRoute { hostname, route, edge: edge(route) })
        })
    }
}

impl Publication {
    pub(crate) fn carries(&self, led: LedRoute<'_>) -> bool { self.serving().flat_map(|version| version.routes.led()).any(|own| own.address() == led.address()) }
}

// --- [ENTRANCES]

pub(crate) struct Entrances<'run> {
    connections: &'run connections::Connections<'run>,
    claim: &'run Claim,
    routes: BTreeMap<Address, Vec<Addressed>>,
    visitors: [EntryPoint<'run>; 3],
}

impl<'run> Entrances<'run> {
    pub(crate) async fn claimed<'subjects, T>(
        connections: &connections::Connections<'_>,
        deployment: &Claim,
        subjects: impl IntoIterator<Item = &'subjects Address>,
        work: impl AsyncFnOnce(&Entrances<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let operator = connections.operator;
        let records = subjects.into_iter().map(|subject| subject.child(Segment::Ingress).operation()).collect::<BTreeSet<_>>();
        if records.iter().all(|record| deployment.writes(record)) {
            deployment.current().await?;
            return work(&Entrances::new(connections, deployment)).await;
        }
        let holder = operator.host.claimant(format_args!("route {}", records.iter().filter_map(|record| record.subject().parent()).format(" ")));
        let claim = operator.store().await?.open_until(&operator.name(), Scope::write(&records), &holder, sleep(2 * LOADS_WITHIN)).await?;
        let worked = work(&Entrances::new(connections, &claim)).await;
        claim.finish(worked).await
    }

    pub(crate) fn new(connections: &'run connections::Connections<'run>, claim: &'run Claim) -> Self {
        let (routes, _) = connections.environment.addressed_routes(&connections.operator.document.apps);
        let routes = grouped(routes.into_iter().filter_map(|(_, routed)| Some((routed.route.target.declared()?.clone(), [routed]))));
        Self { connections, claim, routes, visitors: Entry::VISITORS.map(|entry| entry.opened(connections.environment.ingress.as_ref())) }
    }

    pub(crate) fn state(&self) -> Arc<Snapshot> { self.claim.state() }

    fn routed(&self) -> impl Iterator<Item = &Addressed> + Clone { self.routes.values().flatten() }

    fn public_ingress(&self) -> Option<&'run Ingress> { self.connections.environment.public_ingress(self.routed()) }

    fn preview(&self) -> Option<&'run str> { preview(self.connections.project) }

    // --- [CARRIERS]

    fn is_declared(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.connections.environment.ingress.iter().flat_map(Ingress::machines).any(|declared| declared == machine) }

    async fn engine(&self, id: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<Docker, DeploymentError> {
        let machine = self.connections.declared(id, state).ok_or_else(|| DeploymentError::Unplanned { name: id.name().clone() })?;
        Ok(self.claim.fenced(self.connections.docker(machine, state).await?))
    }

    async fn engines(&self, machines: &BTreeSet<Id<{ Kind::Machine }>>, state: &Snapshot) -> (BTreeMap<Id<{ Kind::Machine }>, Docker>, BTreeMap<Id<{ Kind::Machine }>, DeploymentError>) {
        let opening = machines.iter().map(async |id| (id.clone(), self.engine(id, state).await));
        join_all(opening).await.into_iter().partition_map(|(machine, opened)| match opened {
            Ok(docker) => Either::Left((machine, docker)),
            Err(error) => Either::Right((machine, error)),
        })
    }

    fn carriers(state: &Snapshot, workload: &Address, is_entered: bool) -> BTreeSet<Carrier> {
        let entrances = state.serving_machines().filter(|_| is_entered).map(Carrier::Entrance);
        entrances.chain(state.fronting(workload).into_keys().map(Carrier::ServiceProxy)).collect()
    }

    async fn running<'docker>(&self, carrier: &Carrier, docker: &'docker Docker, state: &Snapshot) -> Result<Option<Proxy<Container<'docker>>>, DeploymentError> {
        let retained = retained(docker, self.connections.project, (carrier, state), self.connections.operator.parallel).await?;
        Ok(retained.filter(|(_, is_stopped)| !is_stopped).map(|(proxy, _)| proxy))
    }

    async fn proxies<'group, 'engines>(
        &'group self,
        engines: &'engines BTreeMap<Id<{ Kind::Machine }>, Docker>,
        unreached: BTreeMap<Id<{ Kind::Machine }>, DeploymentError>,
    ) -> Result<Proxies<'group, Carrier, Container<'engines>>, PublishError> {
        let entrances = iter::chain(engines.keys(), unreached.keys()).cloned().map(Carrier::Entrance).collect();
        self.group(&entrances, engines, unreached).await
    }

    async fn group<'group, 'engines>(
        &'group self,
        carriers: &BTreeSet<Carrier>,
        engines: &'engines BTreeMap<Id<{ Kind::Machine }>, Docker>,
        unreached: BTreeMap<Id<{ Kind::Machine }>, DeploymentError>,
    ) -> Result<Proxies<'group, Carrier, Container<'engines>>, PublishError> {
        let state = self.claim.state();
        let reached = carriers.iter().filter_map(|carrier| Some((carrier, engines.get(carrier.machine())?)));
        let locating = reached.map(async |(carrier, docker)| (carrier.clone(), self.running(carrier, docker, &state).await));
        let (proxies, absent): (BTreeMap<_, _>, Vec<_>) = join_all(locating).await.into_iter().partition_map(|(carrier, located)| match located {
            Ok(Some(proxy)) => Either::Left((carrier, proxy)),
            Ok(None) => Either::Right((carrier, Unserved::Unserving("no proxy runs on it".to_owned()))),
            Err(error) => Either::Right((carrier, Unserved::Unreached(error))),
        });
        let (starting, absent): (Vec<_>, Vec<_>) = absent.into_iter().partition(|(carrier, unserved)| !carrier.is_entrance() && matches!(unserved, Unserved::Unserving(_)));
        starting.iter().for_each(|(carrier, unserved)| tracing::warn!(%carrier, %unserved, "programs beside it reach the present copies once it runs"));
        let unreached = unreached.into_iter().filter_map(|(machine, error)| Some((carriers.iter().find(|carrier| *carrier.machine() == machine)?.clone(), Unserved::Unreached(error))));
        let unserved = absent.into_iter().chain(unreached).collect::<BTreeMap<_, _>>();
        let is_unattended = proxies.is_empty() && starting.is_empty();
        match (unserved.is_empty(), is_unattended) {
            (false, _) => Err(PublishError::Unserved { carriers: unserved, outcome: None }),
            (true, true) => Err(PublishError::Unattended),
            (true, false) => Ok(Proxies { members: proxies, loads_within: LOADS_WITHIN, interchangeable: &self.visitors, .. }),
        }
    }

    // --- [STEPS]

    pub(crate) async fn open(&self, gateway: &Gateway<'_>, observed: (&Observation, &Policy), settings: Settings<'_>, account: Option<&SecretSlice<u8>>) -> Result<bool, DeploymentError> {
        let is_relieved = Box::pin(self.relieve(gateway.docker, gateway.owner)).await?;
        let state = self.claim.state();
        let public = self.routed().filter(|routed| routed.route.visibility == Visibility::Public);
        let keeps = self.public_ingress().is_none() && (!dns::former(public, &state).is_empty() || state.answered_directly().next().is_some());
        let (proxy, loaded) = gateway.open(observed, &settings, account, keeps, self.connections.operator.parallel).await?;
        let is_back = returnable(self.connections.operator, &self.claim.state()).await?.contains(gateway.owner);
        let exposure = match state.entrance(gateway.owner).filter(|_| keeps) {
            Some(Entrance { exposure: former, .. }) => Exposure { public: &former.public | &settings.exposure.public, ..settings.exposure },
            None => settings.exposure,
        };
        self.enter((&proxy, &loaded), gateway.owner, exposure, is_back).await.map(|()| is_relieved)
    }

    async fn enter(&self, (proxy, loaded): (&Proxy<Container<'_>>, &LoadedConfiguration), machine: &Id<{ Kind::Machine }>, exposure: Exposure, is_back: bool) -> Result<(), DeploymentError> {
        Box::pin(self.replace_ordered(proxy, &self.claim.state())).await?;
        let (state, carrier) = (self.claim.state(), Carrier::Entrance(machine.clone()));
        self.install_certificates(&carrier, proxy, &state).await?;
        self.install_routes(proxy, &carrier, loaded, &state).await?;
        let returning = if is_back { self.recorded_tunnels(&state) } else { Vec::new() };
        let entering = self.claim.record_entrance(machine, |known| {
            let Entrance { connections, unconnected, withdrawal, .. } = known.unwrap_or_default();
            Some(Entrance { exposure, connections, unconnected: unconnected.into_iter().chain(returning).collect(), withdrawal: withdrawal.filter(|_| !is_back), ..Entrance::default() })
        });
        entering.await?;
        self.keep_ordered(machine, proxy).await;
        Ok(())
    }

    pub(crate) async fn close(&self, docker: &Docker, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (address, carrier) = (Address::from(machine).child(Segment::Ingress).operation(), Carrier::Entrance(machine.clone()));
        let within = self.claim.current().await?.drain_left(machine, Timestamp::now());
        let state = self.claim.state();
        let names = iter::chain(state.led(), state.names().map(|(host, _)| host)).filter_map(|host| host.as_ref().parse().ok()).collect();
        self.operating(&address, async |_| gateway::close(docker, self.connections.project, machine, &names, within, self.connections.operator.parallel).await).await?;
        let state = self.claim.current().await?;
        let named = state.published().filter(|(_, publication)| publication.knows(&carrier));
        let leaving = stream::iter(named).then(async |(workload, _)| {
            let address = workload.child(Segment::Ingress).operation();
            self.operating(&address, async |claim| Ok(claim.leave_out(&workload, &carrier).await?)).await
        });
        leaving.try_collect::<()>().await?;
        self.operating(&address, async |claim| Ok(claim.record_entrance(machine, |_| None).await?)).await
    }

    async fn install_routes(&self, proxy: &Proxy<Container<'_>>, carrier: &Carrier, loaded: &LoadedConfiguration, state: &Snapshot) -> Result<(), DeploymentError> {
        let (present, open) = (loaded.files().collect::<BTreeSet<_>>(), proxy.entry_points().await?);
        let declared = declared_routes(self.connections.environment, state, &self.routed().cloned().collect_vec(), Some(loaded))?;
        let [_, direct @ ..] = &self.visitors;
        let recorded = state.publications.iter().filter_map(|(address, publication)| {
            let routes = publication.routes.routes(carrier).filter(|routes| !routes.is_empty())?;
            let answered = declared.get(&address.parent()?).map_or_else(|| routes.clone(), |next| routes.reachable(next, &open, direct));
            (!present.contains(publication.file.as_str()) || answered != *routes).then_some((publication.file.as_str(), answered))
        });
        let known = state.publications.values().map(|publication| publication.file.as_str()).collect::<BTreeSet<_>>();
        let unknown = present.iter().filter(|file| !known.contains(**file) && is_own(self.preview(), file)).map(|file| (*file, traefik::Routes::default()));
        let files = recorded.chain(unknown).collect_vec();
        proxy.install(files.iter().map(|(file, routes)| (*file, routes)), LOADS_WITHIN).await?;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn declares(intent: &Intent, address: &Address) -> bool {
    match address.segments() {
        [Segment::Route(host)] => Addressed::published(&intent.routes).contains_key(host),
        _ => intent.dependencies.declares(address),
    }
}

pub(crate) fn routed(placement: &Placement) -> BTreeMap<Address, Vec<&Addressed>> { grouped(placement.routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?), [route])))) }

pub(crate) fn served<'placement>(placement: &'placement Placement, workload: &Address) -> Option<(Vec<&'placement Id<{ Kind::Machine }>>, Duration)> {
    let containers = placement.resources.containers.iter().filter(|held| Address::from(&held.id) == *workload).map(|held| (vec![&held.on], &held.keep));
    let processes = placement.processes.iter().filter(|run| Address::from(&run.process) == *workload).map(|run| (run.on.hosts().collect(), &run.keep));
    containers.chain(processes).next().map(|(on, keep)| (on, keep.drains_within().into()))
}

pub(crate) fn entrances(placement: &Placement, state: &Snapshot) -> BTreeSet<Id<{ Kind::Machine }>> {
    if placement.entrances.is_empty() { state.entered().map(|(machine, _)| machine).collect() } else { placement.entrances.clone() }
}

pub(crate) fn unreachable(environment: &Environment, placement: &Placement, is_down: impl Fn(&Name) -> bool) -> Vec<(Subject, DeploymentError)> {
    let unreached = |workload: &Address| {
        let on = placement.allocations().filter(|held| held.workload == workload).map(|held| held.machine).collect::<BTreeSet<_>>();
        let ways = placement.entrances.iter().cartesian_product(on.iter().copied());
        let mut ways = ways.filter(|(entrance, machine)| entrance != machine && ![entrance.name(), machine.name()].into_iter().any(&is_down));
        ways.find(|(entrance, machine)| placement.links.between(&(*entrance).into(), &(*machine).into()).is_empty())
    };
    let unplaced = placement.routes.iter().filter_map(|Addressed { hostname, route, .. }| {
        let Some(workload) = route.target.declared() else {
            let reason = format!("no identity provider runs to answer at {hostname}. Leave its route out, or lead it to an app that signs users in");
            return Some((Segment::Instance(instance(ResourceKind::Identity.into())).into(), refused(&(&environment.id).into(), reason)));
        };
        let (entrance, machine) = unreached(workload)?;
        Some((claimed(workload).into(), refused(&entrance.into(), format!("has no durable private network to {machine}, where a copy answers for {hostname}"))))
    });
    unplaced.collect()
}

pub(crate) fn declared_routes(environment: &Environment, state: &Snapshot, routes: &[Addressed], loaded: Option<&LoadedConfiguration>) -> Result<BTreeMap<Address, traefik::Routes>, DeploymentError> {
    let former = loaded.map_or_default(|loaded| former_entries(routes.iter(), &dns::former(routes.iter(), state), loaded));
    let ingress = environment.ingress.as_ref();
    let is_certified = environment.public_ingress(routes).is_some_and(|public| public.certificates.is_some());
    let declared = routes.iter().filter_map(|routed| {
        let led = LedRoute::from(routed);
        let entered = led.entries(is_certified, &former).map(|entry| led.http(entry.opened(ingress), BTreeMap::new()).into());
        Some((routed.route.target.declared()?.clone(), entered.collect_vec()))
    });
    grouped::<_, _, Vec<_>>(declared).into_iter().map(|(workload, routes)| Ok((workload, traefik::Routes::new(routes)?))).collect()
}

pub(crate) fn declared_fronts(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<BTreeMap<Address, traefik::Routes>, DeploymentError> {
    let recorded = state.services.proxy(machine).into_iter().flat_map(|proxy| &proxy.member.fronts);
    let declared = recorded.map(|(process, port)| {
        let front = services::traefik::front(process);
        let route = HttpRoute { entry_point: services::traefik::entry_point(&front, *port), revisions: BTreeMap::new(), .. };
        Ok((process.clone(), traefik::Routes::new([route.into()])?))
    });
    declared.collect()
}

fn is_uncertified(environment: &Environment, state: &Snapshot, routed: &Addressed) -> bool {
    let issuance = environment.certificates([routed]).remove(&routed.hostname);
    matches!(issuance, Some(Ok(Issuance::Dns(..) | Issuance::Private))) && state.certified(&routed.hostname).is_none()
}

pub(crate) fn answerable<'routed>(environment: &Environment, state: &Snapshot, routes: impl IntoIterator<Item = &'routed Addressed>) -> Routes {
    let answerable = routes.into_iter().filter(|routed| state.leads(&routed.hostname) || !is_uncertified(environment, state, routed)).collect_vec();
    answerable.as_slice().into()
}

// --- [ENTRIES]

fn former_entries<'routes>(routes: impl Iterator<Item = &'routes Addressed>, leaving: &BTreeSet<&Hostname>, loaded: &LoadedConfiguration) -> BTreeMap<&'routes Hostname, Vec<Entry>> {
    let former = routes.filter(|routed| routed.route.visibility == Visibility::Public && leaving.contains(&routed.hostname));
    let former = former.map(|Addressed { hostname, route, .. }| {
        let entries: &[Entry] = match &route.edge {
            Some(Edge::Tunnel(_)) => &[Entry::Public, Entry::Tls],
            None => &[Entry::Edge],
        };
        (hostname, entries.iter().copied().filter(|entry| loaded.routes_host(entry.point(), hostname.as_ref())).collect())
    });
    former.collect()
}

// --- [PROXIES]

pub(crate) async fn retained<'docker>(
    docker: &'docker Docker,
    project: &Project,
    (carrier, state): (&Carrier, &Snapshot),
    concurrency: NonZero<usize>,
) -> Result<Option<(Proxy<Container<'docker>>, bool)>, DeploymentError> {
    match carrier {
        Carrier::Entrance(_) => retained_proxy(docker, project).await,
        Carrier::ServiceProxy(machine) => {
            let Some(name) = state.services.proxy(machine).map(|proxy| project.container_name(proxy.name)) else { return Ok(None) };
            let container = docker.container(&name).await?.filter(|container| project.owns(container.labels()));
            Ok(container.map(|container| {
                let is_stopped = !container.is_running();
                (services::traefik::proxy(docker, container.id, concurrency), is_stopped)
            }))
        }
    }
}

// --- [PROBES]

pub(crate) fn readiness(labels: Option<&HashMap<String, String>>, port: NonZero<u16>) -> Result<Option<traefik::Check>, DeploymentError> {
    let recorded = ownership::labelled(labels, Label::Readiness).map(|recorded| read::<health::Probe>(recorded.as_bytes())).transpose()?;
    Ok(recorded.and_then(|probe| match probe.check? {
        Check::Http { port: probed, path } if probed == port => Some(traefik::Check::Http { path, expected: Expected::Success }),
        Check::Grpc { port: probed, service: service @ Some(_) } if probed == port => Some(traefik::Check::Grpc { service }),
        Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_) | Check::Command(_) => None,
    }))
}

// --- [PREVIEWS]

fn preview(project: &Project) -> Option<&str> { project.name.split_once(".preview.").map(|(_, preview)| preview) }

fn is_own(preview: Option<&str>, file: &str) -> bool { preview.is_none_or(|preview| file.strip_prefix(preview).is_some_and(|file| file.starts_with('.'))) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::attendance::tick;
pub(crate) use self::clusters::propose;
pub(crate) use self::exposure::Entry;
pub(crate) use self::gateway::{Gateway, Settings, account, detach, edge_network, finish, live_endpoints, retained_proxy, running_proxy};
pub(crate) use self::publications::{Backend, PublishError, Split, Version, complete, republish};
pub(crate) use self::tls::CertificateFiles;
pub(crate) use self::withdrawal::{readmit, returnable, vacate};
