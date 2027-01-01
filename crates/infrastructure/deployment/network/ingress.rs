use core::borrow::Borrow;
use core::num::NonZero;
use core::{iter, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretSlice;
use zirbana::decoding::read;
use zirbana::errors::grouped;
use zirbana::hosting::ResourceKind;
use zirbana::names::{Hostname, Name, RoutePath};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{self, Addressed, Ingress, Issuance, Route, Visibility};
use zirbana_docker::containers::health;
use zirbana_docker::{Label, Project, ProjectClient};
use zirbana_placement::catalog::instance;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Interruption;
use zirbana_provisioning::outputs::Outputs;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{self, Expected, Http, LoadedConfiguration, Proxies, Proxy};
use zirbana_service_manager::supervision::Check;

use self::exposure::front_route;
use self::gateway::Gateway;
use self::publications::Unserved;
use self::withdrawal::look;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::{boxed, ownership};
use crate::operator::{Claimed, Operator};
use crate::state::work::Infrastructure;
use crate::state::work::routes::{Carrier, Entrance, Exposure, Publication, Routes, WithdrawalCause};
use crate::state::{Snapshot, claimed};

// --- [MODULES] -------------------------------------------------------------------------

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

pub(crate) const PROBE_INTERVAL: Duration = Duration::from_secs(5);
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

const LOADS_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct LedRoute<'route> {
    pub hostname: &'route Hostname,
    pub route: &'route Route,
    pub exposure: &'route route::Exposure,
}

impl<'route> LedRoute<'route> {
    pub(crate) const fn is_direct(self) -> bool { matches!(self.exposure, route::Exposure::Public) }

    pub(crate) fn entry(self, ingress: Option<&Ingress>) -> Entry {
        match self.exposure {
            route::Exposure::Private => Entry::PrivateTls,
            route::Exposure::Tunnel(_) => Entry::Edge,
            route::Exposure::Public => ingress.and_then(|ingress| ingress.certificates.as_ref()).map_or(Entry::Public, |_| Entry::Tls),
        }
    }

    pub(crate) fn address(self) -> (&'route Hostname, Visibility, Vec<Cow<'route, [u8]>>) {
        let segments = self.route.path.iter().flat_map(RoutePath::segments).filter(|segment| !segment.is_empty());
        (self.hostname, self.route.visibility(), segments.collect())
    }

    fn path(self) -> Option<&'route str> { self.route.path.as_ref().map(AsRef::as_ref) }

    fn routes(self, ingress: Option<&Ingress>, former: &BTreeMap<&Hostname, Vec<Entry>>, response_timeout: Option<Duration>) -> impl Iterator<Item = traefik::Route> {
        let previous = former.get(self.hostname).filter(|_| self.route.visibility() == Visibility::Public);
        iter::chain([self.entry(ingress)], previous.into_iter().flatten().copied()).map(move |entry| {
            let http = Http { host: Some(self.hostname.to_string()), path: self.path().map(str::to_owned), response_timeout, .. };
            traefik::Route { entry_point: entry.opened(ingress).into(), http: Some(http), revisions: BTreeMap::new() }
        })
    }
}

impl<'route> From<&'route Addressed> for LedRoute<'route> {
    fn from(Addressed { hostname, route, .. }: &'route Addressed) -> Self { Self { hostname, route, exposure: &route.exposure } }
}

#[derive(derive_more::Deref)]
pub(crate) struct Entrances<'run>(Claimed<'run>);

impl<'run> Entrances<'run> {
    pub(crate) const fn new(claimed: &Claimed<'run>) -> Self { Self(*claimed) }

    pub(crate) async fn holding<T>(&self, subjects: impl IntoIterator<Item: Borrow<Address>>, work: impl AsyncFnOnce(&Entrances<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let entering = async |claimed: &Claimed<'_>| {
            claimed.claim.current().await?;
            work(&Entrances::new(claimed)).await
        };
        self.beside(subjects.into_iter().map(|subject| subject.borrow().child(Segment::Ingress).operation()), entering).await
    }

    fn routed(&self) -> impl Iterator<Item = &Addressed> + Clone { self.view.routes().filter(|routed| routed.route.target.declared().is_some()) }

    // --- [CARRIERS]

    async fn engine(&self, id: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<ProjectClient, DeploymentError> {
        let machine = self.declared_machine(id, state).ok_or_else(|| DeploymentError::unplanned(id.name()))?;
        Ok(self.claim.fenced(self.docker(machine, state).await?))
    }

    async fn on_engines<T>(
        &self,
        machines: impl IntoIterator<Item = Id<{ Kind::Machine }>>,
        state: &Snapshot,
        work: impl AsyncFn(&Id<{ Kind::Machine }>, &ProjectClient) -> Result<T, DeploymentError>,
    ) -> Vec<Result<T, DeploymentError>> {
        let working = machines.into_iter().map(async |machine| {
            let working = async { work(&machine, &self.engine(&machine, state).await?).await };
            working.await.map_err(|error| error.at(&machine))
        });
        join_all(working).await
    }

    fn carriers(state: &Snapshot, workload: &Address, is_entered: bool) -> BTreeSet<Carrier> {
        let entrances = state.serving_machines().filter(|_| is_entered).map(Carrier::Entrance);
        entrances.chain(state.fronting(workload).into_keys().map(Carrier::ServiceProxy)).collect()
    }

    async fn proxy(&self, carrier: &Carrier, state: &Snapshot) -> Result<Option<Proxy<Container>>, DeploymentError> {
        carrier.proxy(&self.engine(carrier.machine(), state).await?, &self.entrance(), state).await
    }

    async fn group(&self, carriers: BTreeSet<Carrier>, state: &Snapshot) -> Result<Proxies<'_, Carrier, Container>, PublishError> {
        let looking = carriers.into_iter().map(async |carrier| match look(self.proxy(&carrier, state).await).await {
            Ok((proxy, loaded)) => Some(Ok(((carrier.clone(), proxy), (carrier, loaded)))),
            Err(Unserved::Absent) if !carrier.is_entrance() => {
                tracing::warn!(%carrier, "its proxy does not run, and programs beside it reach the present copies once it does");
                None
            }
            Err(unserved) => Some(Err((carrier, unserved))),
        });
        let (present, carriers): (Vec<_>, BTreeMap<_, _>) = join_all(looking).await.into_iter().flatten().partition_result();
        carriers.is_empty().ok_or(PublishError::Unserved { carriers, outcome: None })?;
        let (members, loaded) = present.into_iter().unzip();
        Ok(Proxies { members, loaded, loads_within: LOADS_WITHIN, interchangeable: &Entry::VISITORS })
    }

    // --- [STEPS]

    pub(crate) async fn open(&self, docker: &ProjectClient, machine: &Id<{ Kind::Machine }>, exposure: Exposure, account: Option<&SecretSlice<u8>>) -> Result<bool, DeploymentError> {
        let opening = async || {
            let observed = docker.observe().await?;
            let gateway = self.gateway(docker, machine, &observed, exposure).await?;
            self.holding([Address::from(machine)], async |entrances| Box::pin(entrances.converge(gateway, account)).await).await
        };
        self.with_preview_ingress(opening).await
    }

    pub(crate) async fn retire(&self, docker: &ProjectClient, machine: &Id<{ Kind::Machine }>, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.claim.current().await?;
        dns::await_expiry(step, &state, |_| true).await?;
        let leave = async || self.holding([Address::from(machine)], async |entrances| boxed(|| entrances.leave(machine, WithdrawalCause::Undeclared)).await).await;
        while let Some(reason) = DeploymentError::waited(step.bounded(Box::pin(leave())).await?)? {
            step.pause(PROBE_INTERVAL, &reason.to_string()).await?;
        }
        self.close(docker, machine).await.map(|()| Outputs::default())
    }

    pub(crate) async fn close(&self, docker: &ProjectClient, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let closing = async || {
            let (address, carrier, state) = (Address::from(machine), Carrier::Entrance(machine.clone()), self.claim.current().await?);
            let within = state.drain_left(machine, Timestamp::now());
            let names = iter::chain(state.led(), state.names().map(|(host, _)| host)).filter_map(|host| host.as_ref().parse().ok()).collect();
            self.holding([&address], async |_| gateway::close(self, docker, machine, &names, within).await).await?;
            let state = self.claim.current().await?;
            let named = state.published().filter(|(_, publication)| publication.knows(&carrier)).map(|(workload, _)| workload).collect_vec();
            self.holding(&named, async |entrances| Ok(entrances.claim.leave_out(&named, &carrier).await?)).await?;
            self.holding([&address], async |entrances| Ok(entrances.claim.record_entrance(machine, |_| None).await?)).await
        };
        self.with_preview_ingress(closing).await
    }

    async fn converge(&self, gateway: Gateway<'_>, account: Option<&SecretSlice<u8>>) -> Result<bool, DeploymentError> {
        let is_relieved = Box::pin(self.relieve(gateway.owner, None)).await?;
        let state = self.state();
        let public = self.routed().filter(|routed| routed.route.visibility() == Visibility::Public);
        let keeps = self.public_ingress().is_none() && (!dns::former(public, &state).is_empty() || state.answered_directly().next().is_some());
        let (proxy, loaded) = gateway.open(account, keeps).await?;
        let Gateway { owner, exposure, .. } = gateway;
        let is_back = self.returnable_entrances(&self.state()).await?.contains(owner);
        let exposure = match state.entrance(owner).filter(|_| keeps) {
            Some(Entrance { exposure: former, .. }) => Exposure { public: &former.public | &exposure.public, ..exposure },
            None => exposure,
        };
        self.enter(&proxy, &loaded, owner, exposure, is_back).await.map(|()| is_relieved)
    }

    async fn enter(&self, proxy: &Proxy<Container>, loaded: &LoadedConfiguration, machine: &Id<{ Kind::Machine }>, exposure: Exposure, is_back: bool) -> Result<(), DeploymentError> {
        let (state, carrier) = (self.state(), Carrier::Entrance(machine.clone()));
        Box::pin(self.install_certificates(&carrier, proxy, Some(loaded), Interruption::Service)).await?;
        self.install_routes(proxy, &carrier, loaded, &state).await?;
        let returning = is_back.then(|| self.recorded_tunnels(&state));
        if let Some(known) = &returning {
            edge::end_connectors(&proxy.host.docker, |tunnel, _| !known.contains(tunnel), edge::GRACE_PERIOD).await?;
        }
        let entering = self.claim.record_entrance(machine, |known| {
            let known = known.unwrap_or_default();
            Some(Entrance { exposure, unconnected: returning.unwrap_or(known.unconnected), withdrawal: known.withdrawal.filter(|_| !is_back), ..known })
        });
        entering.await?;
        self.keep_ordered(&carrier, proxy).await;
        Ok(())
    }

    async fn install_routes(&self, proxy: &Proxy<Container>, carrier: &Carrier, loaded: &LoadedConfiguration, state: &Snapshot) -> Result<(), DeploymentError> {
        let declared = self.declared_routes(state, self.routed(), Some(loaded))?;
        let [_, direct @ ..] = &Entry::VISITORS;
        let recorded = state.publications.iter().filter_map(|(address, publication)| {
            let routes = publication.routes.serving.get(carrier).filter(|routes| !routes.is_empty())?;
            let answered = declared.get(&address.parent()?).map_or_else(|| routes.clone(), |next| routes.reachable(next, &loaded.entry_points, direct));
            Some((publication.file.as_str(), answered))
        });
        let known = state.publications.values().map(|publication| publication.file.as_str()).collect::<BTreeSet<_>>();
        let unknown = loaded.files().filter(|file| !known.contains(file) && is_own(self.preview(), file)).map(|file| (file, traefik::Routes::default()));
        let files = recorded.chain(unknown).collect_vec();
        Ok(proxy.install(loaded, files.iter().map(|(file, routes)| (*file, routes)), LOADS_WITHIN).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn declares(intent: &Intent, address: &Address) -> bool {
    match address.segments() {
        [Segment::Route(host)] => Addressed::published(&intent.routes).any(|routed| routed.hostname == *host),
        _ => intent.dependencies.declares(address),
    }
}

pub(crate) fn routed(placement: &Placement) -> BTreeMap<Address, Vec<&Addressed>> { grouped(placement.routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?), [route])))) }

pub(crate) fn entrances(placement: &Placement, state: &Snapshot) -> BTreeSet<Id<{ Kind::Machine }>> {
    if placement.entrances.is_empty() { state.entered().map(|(machine, _)| machine).collect() } else { placement.entrances.clone() }
}

pub(crate) fn declared_fronts(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<BTreeMap<Address, traefik::Routes>, DeploymentError> {
    let recorded = state.services.proxy(machine).into_iter().flat_map(|proxy| &proxy.member.fronts);
    recorded.map(|(process, port)| Ok((process.clone(), traefik::Routes::new([front_route(*port, BTreeMap::new())])?))).collect()
}

impl Operator<'_> {
    pub(crate) fn is_entrance(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.environment.ingress.iter().flat_map(Ingress::machines).contains(machine) }

    pub(crate) fn unanswered_routes(&self, placement: &Placement) -> Vec<DeploymentError> {
        let unanswered = placement.routes.iter().filter(|routed| routed.route.target.declared().is_none()).map(|Addressed { hostname, .. }| {
            let reason = format!("no identity provider runs to answer at {hostname}. Leave its route out, or lead it to an app that signs users in");
            refused(&(&self.environment.id).into(), reason).at(Segment::Instance(instance(ResourceKind::Identity.into())))
        });
        unanswered.collect()
    }

    pub(crate) fn declared_routes<'routes>(
        &self,
        state: &Snapshot,
        routes: impl IntoIterator<Item = &'routes Addressed, IntoIter: Clone>,
        loaded: Option<&LoadedConfiguration>,
    ) -> Result<BTreeMap<Address, traefik::Routes>, DeploymentError> {
        let (routes, ingress) = (routes.into_iter(), self.environment.ingress.as_ref());
        let former = loaded.map_or_default(|loaded| former_entries(routes.clone(), state, loaded));
        let declared = routes.filter_map(|routed| Some((routed.route.target.declared()?.clone(), LedRoute::from(routed).routes(ingress, &former, routed.route.timeout.map(Into::into)).collect_vec())));
        grouped::<_, _, Vec<_>>(declared).into_iter().map(|(workload, routes)| Ok((workload, traefik::Routes::new(routes)?))).collect()
    }

    pub(crate) fn answerable<'routed>(&self, state: &Snapshot, routes: impl IntoIterator<Item = &'routed Addressed>) -> Routes {
        let answerable = routes.into_iter().filter(|routed| state.leads(&routed.hostname) || !self.is_uncertified(state, routed)).collect_vec();
        answerable.as_slice().into()
    }

    fn is_uncertified(&self, state: &Snapshot, routed: &Addressed) -> bool {
        matches!(self.issuance(&routed.hostname), Some(Issuance::Dns(..) | Issuance::Private)) && state.certified(&routed.hostname).is_none()
    }
}

fn former_entries<'routes>(routes: impl Iterator<Item = &'routes Addressed> + Clone, state: &Snapshot, loaded: &LoadedConfiguration) -> BTreeMap<&'routes Hostname, Vec<Entry>> {
    let leaving = dns::former(routes.clone(), state);
    let former = routes.filter(|routed| routed.route.visibility() == Visibility::Public && leaving.contains(&routed.hostname)).map(|Addressed { hostname, route, .. }| {
        let entries: &[Entry] = match route.tunnel() {
            Some(_) => &[Entry::Public, Entry::Tls],
            None => &[Entry::Edge],
        };
        (hostname, entries.iter().copied().filter(|entry| loaded.routes_host(entry.point(), hostname.as_ref())).collect())
    });
    former.collect()
}

// --- [ROUTES]

impl Routes {
    pub(crate) fn led(&self) -> impl Iterator<Item = LedRoute<'_>> {
        self.hostnames.iter().flat_map(|(hostname, routes)| routes.iter().map(move |route| LedRoute { hostname, route, exposure: &route.exposure }))
    }
}

impl Snapshot {
    pub(crate) fn answered_directly(&self) -> impl Iterator<Item = &Hostname> { self.led_routes().filter(|led| led.is_direct()).map(|led| led.hostname) }

    fn led_routes(&self) -> impl Iterator<Item = LedRoute<'_>> { self.publications.values().flat_map(Publication::led) }
}

impl Publication {
    pub(crate) fn led(&self) -> impl Iterator<Item = LedRoute<'_>> { self.serving().flat_map(|version| version.routes.led()) }
    pub(crate) fn carries(&self, led: LedRoute<'_>) -> bool { self.led().any(|own| own.address() == led.address()) }
}

// --- [PROXIES]

fn readiness(labels: Option<&HashMap<String, String>>, port: NonZero<u16>) -> Result<Option<traefik::Check>, DeploymentError> {
    let recorded = ownership::labelled(labels, Label::Readiness).map(|recorded| read::<health::Probe>(recorded.as_bytes())).transpose()?;
    Ok(recorded.and_then(|probe| match probe.check? {
        Check::Http { port: probed, path } if probed == port => Some(traefik::Check::Http { path, expected: Expected::Success }),
        Check::Grpc { port: probed, service: service @ Some(_) } if probed == port => Some(traefik::Check::Grpc { service }),
        Check::Http { .. } | Check::Grpc { .. } | Check::Tcp(_) | Check::Command(_) => None,
    }))
}

impl Carrier {
    pub(crate) async fn proxy(&self, docker: &ProjectClient, entrance: &Project, state: &Snapshot) -> Result<Option<Proxy<Container>>, DeploymentError> {
        let Self::ServiceProxy(machine) = self else { return running_proxy(docker, entrance).await };
        let Some(server) = state.services.proxy(machine) else { return Ok(None) };
        let container = docker.container(&docker.project.container_name(server.name)).await?;
        let running = container.filter(|container| docker.project.owns(container.labels()) && container.is_running());
        Ok(running.map(|container| serving(docker, container.id)))
    }
}

fn is_own(preview: Option<&Name>, file: &str) -> bool { preview.is_none_or(|preview| file.strip_prefix(AsRef::<str>::as_ref(preview)).is_some_and(|file| file.starts_with('.'))) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::exposure::{Entry, entry_point, front};
pub(crate) use self::gateway::{DIRECTORY, account, detach, edge_network, live_endpoints, running_proxy, serving};
pub(crate) use self::publications::{Backend, PublishError};
