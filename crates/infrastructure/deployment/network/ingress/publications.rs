use core::net::SocketAddr;
use core::{fmt::Display, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::StreamExt;
use futures::future::join_all;
use futures::stream;
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::api;
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::route::{Addressed, Edge, Visibility};
use zirbana_docker::containers;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_placement::placement::Placement;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{self, Check, Endpoint, Expected, Failure, Http, Probe, Protocol, Proxies, Proxy, Route, RouteError, RouteState, Routes, SwitchError};
use zirbana_state::Scope;
use zirbana_state::records::Revision;

use super::exposure::Entry;
use super::{Entrances, IDLE_WITHIN, LOADS_WITHIN, LedRoute, PROBE_INTERVAL, PROBE_TIMEOUT, former_entries, readiness};
use crate::DeploymentError;
use crate::clusters::named_version;
use crate::errors::class::FailureClass;
use crate::errors::refused;
use crate::host::each;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Context, Operator};
use crate::services::traefik::{entry_point, front};
use crate::state::Snapshot;
use crate::state::replicas::Replicas;
use crate::state::work::routes::{self, Carrier, Publication, Version};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [BACKENDS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Backend {
    pub identity: String,
    pub on: ComputeTarget,
    pub endpoints: BTreeMap<ComputeTarget, BTreeSet<Endpoint>>,
    pub protocol: Protocol = Protocol::Http1,
    pub ready: Option<Check> = None,
}

impl Backend {
    pub(crate) fn located(
        container: &containers::Container,
        on: &Id<{ Kind::Machine }>,
        (port, protocol): (NonZero<u16>, Protocol),
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<Self, DeploymentError> {
        let network = connectivity.project.network().name;
        let endpoints = reached(places, connectivity, |place| {
            let endpoint = match connectivity.backend_addresses(place, on)? {
                Some(addresses) => addresses.iter().find_map(|ip| container.endpoint(port, |address| *address == ip.to_canonical())).map(Endpoint::Socket),
                None => Container::endpoint(container, &network, port),
            };
            Ok(endpoint.into_iter().collect())
        });
        Ok(Self { identity: container.id.clone(), on: on.clone().into(), endpoints: endpoints?, protocol, ready: readiness(container.labels(), port)? })
    }

    pub(crate) fn clustered(
        version: &str,
        on: &Id<{ Kind::Cluster }>,
        (port, protocol): (NonZero<u16>, Protocol),
        nodes: &BTreeMap<String, BTreeSet<SocketAddr>>,
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<Self, DeploymentError> {
        let within = ComputeTarget::from(on.clone());
        let endpoints = reached(places, connectivity, |place| {
            if *place == within { Ok([Endpoint::Name { host: version.to_owned(), port }].into()) } else { Ok(connectivity.node_sockets(place, on, nodes)?.into_iter().map(Endpoint::Socket).collect()) }
        });
        let endpoints = endpoints?;
        Ok(Self { identity: version.to_owned(), on: within, endpoints, protocol, .. })
    }

    fn upstream(&self, place: &ComputeTarget, path: Option<&str>, answered: &dyn Display) -> Result<Vec<traefik::Backend>, DeploymentError> {
        let endpoints = self.endpoints.get(place).ok_or_else(|| refused(&place.into(), format!("has no private network to {}, where a copy answers for {answered}", self.on)))?;
        let check = self.ready.clone().unwrap_or_else(|| Check::Http { path: path.unwrap_or("/").to_owned(), expected: Expected::Answer });
        let probe = Probe { check, interval: PROBE_INTERVAL, timeout: PROBE_TIMEOUT };
        Ok(endpoints.iter().map(|endpoint| traefik::Backend { endpoint: endpoint.clone(), protocol: self.protocol, probe: Some(probe.clone()), .. }).collect())
    }
}

fn reached(
    places: &BTreeSet<ComputeTarget>,
    connectivity: &Connectivity<'_>,
    endpoints: impl Fn(&ComputeTarget) -> Result<BTreeSet<Endpoint>, DeploymentError>,
) -> Result<BTreeMap<ComputeTarget, BTreeSet<Endpoint>>, DeploymentError> {
    let serving = connectivity.state.serving_machines().map(ComputeTarget::from).collect::<BTreeSet<_>>();
    let is_closed = |place: &ComputeTarget| place.try_as_machine_ref().is_some() && !serving.contains(place);
    let reached = places.iter().filter_map(|place| match endpoints(place) {
        Err(_) if is_closed(place) => None,
        Ok(endpoints) if endpoints.is_empty() => None,
        endpoints => Some(endpoints.map(|endpoints| (place.clone(), endpoints))),
    });
    reached.collect()
}

#[derive(Clone)]
pub(super) struct SharedRoute<'split> {
    pub led: LedRoute<'split>,
    pub timeout: Option<Duration>,
    pub versions: BTreeMap<Revision, &'split Version>,
}

// --- [FAILURES]

#[derive(Debug, derive_more::Display)]
pub(crate) enum Unserved {
    #[display("no proxy runs on its machine")]
    Absent,
    #[display("{_0}")]
    Unserving(String),
    #[display("this computer cannot reach it, and nobody confirmed that it is lost: {}", Report::new(_0))]
    Unreached(DeploymentError),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PublishError {
    #[error("no entrance of this environment serves yet")]
    Unattended,
    #[error(transparent)]
    Refused(#[from] DeploymentError),
    #[error("{}", carriers.iter().format_with("\n", |(carrier, unserved), out| out(&format_args!("{carrier} cannot take new routes. {unserved}"))))]
    Unserved {
        carriers: BTreeMap<Carrier, Unserved>,
        #[source]
        outcome: Option<SwitchError<Carrier>>,
    },
    #[error(transparent)]
    Switch(SwitchError<Carrier>),
    #[error("the next version did not go into service in every cluster, and the former one serves everywhere again")]
    Returned(#[source] DeploymentError),
    #[error("the former version did not return in every cluster{}", failure.iter().format_with("", |failure, out| out(&format_args!(", after {}", Report::new(failure)))))]
    Unreturned {
        failure: Option<Box<DeploymentError>>,
        #[source]
        restoring: DeploymentError,
    },
}

impl From<PublishError> for DeploymentError {
    fn from(error: PublishError) -> Self {
        let class = match &error {
            PublishError::Refused(_) | PublishError::Unattended => FailureClass::Refused,
            PublishError::Unserved { .. } => FailureClass::Unavailable,
            PublishError::Switch(error) => error.failure().kind().into(),
            PublishError::Returned(failure) | PublishError::Unreturned { restoring: failure, .. } => failure.class(),
        };
        match error {
            PublishError::Refused(refusal) => refusal,
            error => Self::foreign(class, error),
        }
    }
}

// --- [TRANSITIONS]

struct Transition<'split> {
    workload: &'split Address,
    carriers: BTreeSet<Carrier>,
    earlier: Publication,
    next: BTreeMap<Revision, Version>,
    clusters: RouteState<Id<{ Kind::Cluster }>, Traffic>,
}

impl Transition<'_> {
    fn published(&self, routes: RouteState<Carrier>, is_moving: bool) -> Publication {
        let is_kept = routes == self.earlier.routes;
        if is_kept && !self.clusters.is_switching() {
            return Publication { split: self.next.clone(), ..self.earlier.clone() };
        }
        let routes = if is_kept { routes.settled() } else { routes };
        let clusters = if is_moving { self.clusters.clone() } else { self.clusters.clone().completed() };
        Publication { split: self.next.clone(), former: Some(self.earlier.split.clone()), routes, clusters, ..self.earlier.clone() }
    }

    fn saved(&self, routes: &RouteState<Carrier>) -> Publication {
        let is_returned = !(routes.is_switching() || routes.is_returnable());
        if is_returned { Publication { routes: routes.clone(), ..self.earlier.clone().settled() } } else { self.published(routes.clone(), true) }
    }
}

type Transitions<'split> = BTreeMap<String, Transition<'split>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Entrances<'_> {
    // --- [PUBLISHING]

    pub(crate) async fn publish(&self, splits: &BTreeMap<Address, BTreeMap<Revision, Version>>, backends: &BTreeMap<String, Backend>, connectivity: &Connectivity<'_>) -> Result<(), PublishError> {
        let publishing = self.in_service(splits.keys(), async |state| {
            let building = splits.iter().map(async |(workload, versions)| {
                let clusters = self.traffic(workload, versions, backends, connectivity).await.map_err(|error| error.at(workload.clone()))?;
                let is_routed = versions.values().any(|version| !version.routes.is_empty());
                let is_carried = is_routed || !clusters.serving.is_empty() || !state.fronting(workload).is_empty() || state.publication(workload).is_some();
                Ok(is_carried.then(|| self.transition(state, workload, versions.clone(), clusters)))
            });
            let transitions = DeploymentError::collected(join_all(building).await)?.into_iter().flatten().collect::<Transitions<'_>>();
            let has_gateway = self.public_ingress().is_some_and(|ingress| ingress.gateways().next().is_some());
            let routed = transitions.values().filter_map(|transition| self.routes.get(transition.workload)).flatten();
            let (routed, exposure) = (routed.filter(|routed| !(has_gateway && routed.route.visibility == Visibility::Public)), state.exposure());
            let refusal = routed.map(LedRoute::from).find_map(|led| exposure.refusal(led)).filter(|_| state.serving().next().is_some());
            refusal.map_or(Ok(()), Err)?;
            self.switch(state, transitions, backends).await
        });
        publishing.await
    }

    pub(crate) async fn withdraw(&self, workloads: &BTreeSet<Address>) -> Result<(), PublishError> {
        let withdrawing = self.in_service(workloads.iter(), async |state| {
            let published = workloads.iter().filter_map(|workload| Some((workload, state.publication(workload)?)));
            let transitions = published.map(|(workload, publication)| {
                let left = publication.clusters.serving.iter().map(|(cluster, traffic)| (cluster.clone(), [traffic.clone(), Traffic::default()]));
                self.transition(state, workload, BTreeMap::new(), proposed(left))
            });
            self.switch(state, transitions.collect(), &BTreeMap::new()).await
        });
        withdrawing.await
    }

    pub(crate) async fn restore(&self, workloads: &BTreeSet<Address>) -> Result<(), PublishError> { self.in_service(workloads.iter(), async |state| self.go_back(state, workloads).await).await }

    pub(crate) async fn settle(&self, workloads: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let state = self.state();
        let settled = workloads.iter().filter_map(|workload| Some((workload.clone(), state.publication(workload)?.clone().settled())));
        self.record(&settled.collect()).await
    }

    async fn record(&self, publications: &BTreeMap<Address, Publication>) -> Result<(), DeploymentError> {
        let state = self.state();
        let changed = publications.iter().filter(|(workload, publication)| state.publication(workload) != Some(*publication));
        let changed = changed.map(|(workload, publication)| (workload.clone(), publication.clone())).collect::<BTreeMap<_, _>>();
        if changed.is_empty() { Ok(()) } else { Ok(self.claim.record_publications(&changed).await?) }
    }

    fn transition<'split>(&self, state: &Snapshot, workload: &'split Address, next: BTreeMap<Revision, Version>, clusters: RouteState<Id<{ Kind::Cluster }>, Traffic>) -> (String, Transition<'split>) {
        let earlier = state.publication(workload).cloned().unwrap_or_else(|| {
            let stem = iter::chain(self.preview().map(str::to_owned), [workload.to_string().replace(':', "_").replace('/', ".")]).join(".");
            let is_taken = state.publications.values().any(|publication| publication.file == stem);
            Publication::new(iter::chain([stem], is_taken.then(|| Uuid::new_v4().simple().to_string())).join("."))
        });
        let is_entered = earlier.is_entered() || next.values().any(|version| !version.routes.is_empty());
        (earlier.file.clone(), Transition { workload, carriers: Self::carriers(state, workload, is_entered), earlier, next, clusters })
    }

    // --- [SWITCHING]

    async fn switch(&self, state: &Snapshot, transitions: Transitions<'_>, backends: &BTreeMap<String, Backend>) -> Result<(), PublishError> {
        let leads_to_gateway = |transition: &Transition<'_>| transition.clusters.clone().completed().serving.values().any(|traffic| !traffic.routes.is_empty());
        let needs_entrances = |transition: &Transition<'_>| transition.next.values().any(|version| !version.routes.is_empty()) && !leads_to_gateway(transition);
        (state.serving().next().is_some() || !transitions.values().any(needs_entrances)).ok_or(PublishError::Unattended)?;
        let clusters = self.clusters(transitions.values().flat_map(|transition| moves(&transition.clusters))).await?;
        let group = self.prepared(transitions.values().flat_map(|transition| &transition.carriers).cloned().collect(), state).await?;
        let present = |Transition { earlier, .. }: &Transition<'_>| Publication { routes: within(&group, earlier.routes.clone()), ..earlier.clone() };
        let transitions = transitions.into_iter().map(|(file, transition)| (file, Transition { earlier: present(&transition), ..transition })).collect::<Transitions<'_>>();
        let desired = group.loaded.iter().map(|(carrier, loaded)| {
            let former = former_entries(self.routed(), state, loaded);
            let carried = transitions.iter().filter(|(_, transition)| transition.carriers.contains(carrier));
            let carried = carried.map(|(file, Transition { workload, next, .. })| Ok((file.clone(), self.carried(state, carrier, workload, next, backends, &former)?)));
            Ok((carrier.clone(), carried.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?))
        });
        let desired = desired.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let save = async |states: &BTreeMap<String, RouteState<Carrier>>| {
            let saved = states.iter().filter_map(|(file, routes)| transitions.get(file).map(|transition| (transition.workload.clone(), transition.saved(routes))));
            self.record(&saved.collect()).await.map_err(unsaved)
        };
        let earlier = transitions.iter().map(|(file, transition)| (file.clone(), transition.earlier.routes.clone())).collect();
        let states = match Box::pin(group.switch(|carrier| desired.get(carrier).cloned().unwrap_or_default(), &earlier, save)).await {
            Ok(states) => states,
            Err(error) => return Err(explained(&group, error).await),
        };
        let published = |is_moving: bool| {
            let published = transitions.iter().map(|(file, transition)| (transition.workload.clone(), transition.published(states.get(file).cloned().unwrap_or_default(), is_moving)));
            published.collect::<BTreeMap<_, _>>()
        };
        if transitions.values().any(|transition| transition.clusters.is_switching()) {
            let moving = published(true);
            self.record(&moving).await?;
            if let Err(failure) = clusters.publish().await {
                let moved = transitions.values().filter(|transition| moving.get(transition.workload) != Some(&transition.earlier)).map(|transition| transition.workload);
                return Err(match Box::pin(self.go_back(&self.state(), moved)).await {
                    Ok(()) => PublishError::Returned(failure),
                    Err(PublishError::Unreturned { restoring, .. }) => PublishError::Unreturned { failure: Some(Box::new(failure)), restoring },
                    Err(error) => error,
                });
            }
        }
        self.record(&published(false)).await.map_err(|error| PublishError::Switch(SwitchError::Unsaved(Failure::Storage(unsaved(error)))))
    }

    pub(super) async fn go_back(&self, state: &Snapshot, workloads: impl IntoIterator<Item = &Address>) -> Result<(), PublishError> {
        let recorded = workloads.into_iter().filter_map(|workload| Some((workload, state.publication(workload)?)));
        let returning = recorded.filter(|(_, publication)| publication.is_switching() || publication.routes.is_returnable() || publication.clusters.is_returnable());
        let returning = returning.map(|(workload, publication)| {
            let clusters = publication.clusters.clone().reversed();
            (publication.file.clone(), (workload.clone(), Publication { clusters, ..publication.clone() }))
        });
        let returning = returning.collect::<BTreeMap<_, _>>();
        if returning.is_empty() {
            return Ok(());
        }
        let left = returning.values().flat_map(|(_, publication)| moves(&publication.clusters)).map(|(cluster, (previous, next))| (cluster, (next, previous)));
        let clusters = self.clusters(left).await?;
        self.record(&returning.values().cloned().collect()).await?;

        let restoring = async {
            let changed = || returning.iter().filter(|(_, (_, publication))| publication.routes.is_switching() || publication.routes.is_returnable());
            let carriers = changed().flat_map(|(_, (workload, publication))| Self::carriers(state, workload, publication.routes.serving.keys().any(Carrier::is_entrance)));
            let group = self.group(carriers.collect(), state).await?;
            let earlier = changed().map(|(file, (_, publication))| (file.clone(), within(&group, publication.routes.clone()))).collect();
            let save = async |states: &BTreeMap<String, RouteState<Carrier>>| {
                let restored =
                    states.iter().filter_map(|(file, routes)| returning.get(file).map(|(workload, publication)| (workload.clone(), Publication { routes: routes.clone(), ..publication.clone() })));
                self.record(&restored.collect()).await.map_err(unsaved)
            };
            match Box::pin(group.restore(&earlier, save)).await {
                Ok(states) => Ok(states),
                Err(restoring) => Err(explained(&group, SwitchError::Unrestored { failure: None, restoring }).await),
            }
        };
        let (restored, led) = (restoring.await, clusters.publish().await);
        let restored = restored?;
        led.map_err(|restoring| PublishError::Unreturned { failure: None, restoring })?;
        let returned = returning.iter().map(|(file, (workload, publication))| {
            let routes = restored.get(file).unwrap_or(&publication.routes).clone();
            (workload.clone(), Publication { routes, ..publication.clone() }.returned())
        });
        Ok(self.record(&returned.collect()).await?)
    }

    async fn prepared(&self, carriers: BTreeSet<Carrier>, state: &Snapshot) -> Result<Proxies<'_, Carrier, Container>, PublishError> {
        let group = self.group(carriers, state).await?;
        let certifying = at_each(&group, async |carrier, proxy| match carrier {
            Carrier::Entrance(_) => self.install_certificates(carrier, proxy, state).await,
            Carrier::ServiceProxy(_) => Ok(()),
        });
        certifying.await.map(|()| group)
    }

    // --- [COMPLETION]

    pub(crate) async fn publish_recorded(&self, splits: &BTreeMap<Address, BTreeMap<Revision, Version>>, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let locating = splits.iter().map(async |(workload, versions)| {
            let copies = versions.values().flat_map(|version| &version.backends);
            self.locate(workload, copies, &connectivity.places(workload), connectivity).await
        });
        let backends = DeploymentError::collected(join_all(locating).await)?.into_iter().flatten().collect();
        Ok(Box::pin(self.publish(splits, &backends, connectivity)).await?)
    }

    async fn locate<'split>(
        &self,
        workload: &Address,
        copies: impl IntoIterator<Item = (&'split String, &'split ComputeTarget)>,
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<BTreeMap<String, Backend>, DeploymentError> {
        let (state, copies) = (self.state(), copies.into_iter().collect::<BTreeMap<_, _>>());
        let hosts = copies.values().filter_map(|on| on.try_as_machine_ref()).cloned().collect::<BTreeSet<_>>();
        let engines = self.on_engines(hosts, &state, async |machine, docker| Ok((machine.clone(), docker.clone()))).await;
        let engines = DeploymentError::collected(engines)?.into_iter().collect::<BTreeMap<_, _>>();
        let locating = copies.into_iter().map(async |(identity, on)| {
            let (port, protocol) = self.listener(connectivity.placement, workload)?;
            let gone = || refused(workload, format!("has a copy {identity} on {on} that no longer runs"));
            let recorded = state.replicas.get(workload).into_iter().flat_map(|replicas| &replicas.members).find(|(name, member)| member.container(name) == identity);
            let served = (recorded.and_then(|(_, member)| member.ports.keys().next().copied()).unwrap_or(port), protocol);
            let backend = match on {
                ComputeTarget::Machine(machine) => {
                    let container = engines.get(machine).ok_or_else(gone)?.container(identity).await?;
                    let container = container.filter(|container| self.project.owns(container.labels()) && container.is_running()).ok_or_else(gone)?;
                    Backend::located(&container, machine, served, places, connectivity)?
                }
                ComputeTarget::Cluster(cluster) => {
                    let namespace = self.namespace(cluster).await?;
                    let backends = named_version(&namespace, identity).ok_or_else(gone)?.backends().await?.ok_or_else(gone)?;
                    Backend::clustered(identity, cluster, served, &backends.nodes, places, connectivity)?
                }
            };
            Ok((identity.clone(), backend))
        });
        Ok(DeploymentError::collected(join_all(locating).await)?.into_iter().collect())
    }

    fn listener(&self, placement: &Placement, workload: &Address) -> Result<(NonZero<u16>, Protocol), DeploymentError> {
        let process = placement.run(workload).and_then(|run| Some((run.port?, self.find(&run.process.app)?.process(&run.process.process)?.protocol())));
        let (port, protocol) = process.or_else(|| Some((placement.container(workload)?.port?, api::Protocol::Http1))).ok_or_else(|| refused(workload, "listens on no port a route could lead to"))?;
        let protocol = match protocol {
            api::Protocol::Http1 => Protocol::Http1,
            api::Protocol::Http2 => Protocol::Http2,
        };
        Ok((port, protocol))
    }

    async fn complete(&self, workload: &Address, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        self.join(workload, connectivity).await?;
        let state = self.state();
        let publication = state.publication(workload);
        if connectivity.names(workload) == publication.map_or_default(Publication::names) && !state.lacks_fronts(workload) {
            return Ok(());
        }
        let split = publication.map_or_else(|| standing(&state, workload), |publication| publication.split.clone());
        self.publish_recorded(&BTreeMap::from([(workload.clone(), split)]), connectivity).await
    }

    async fn join(&self, workload: &Address, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(publication) = state.publication(workload) else { return Ok(()) };
        (!publication.is_switching()).ok_or_else(|| refused(workload, "changes its routes, and an entrance that joins gets them once that is over"))?;
        let exposure = state.exposure();
        let lacks = |carrier: &Carrier| match carrier {
            Carrier::Entrance(_) => publication.lacks(carrier, &exposure),
            Carrier::ServiceProxy(_) => !publication.is_answered_by(carrier),
        };
        let joining = Self::carriers(&state, workload, true).into_iter().filter(lacks).collect::<BTreeSet<_>>();
        if joining.is_empty() {
            return Ok(());
        }
        let is_unshared = |routed: &&Addressed| publication.leads(&routed.hostname) && self.is_uncertified(&state, routed);
        let unshared = self.routes.get(workload).into_iter().flatten().filter(|_| joining.iter().any(Carrier::is_entrance)).find(is_unshared);
        unshared.map_or(Ok(()), |routed| Err(refused(workload, format!("answers at {}, which has no certificate yet that several entrances share", routed.hostname))))?;
        let places = joining.iter().map(Carrier::place).collect();
        let former = publication.former.as_ref().filter(|_| publication.is_returnable());
        let copies = iter::chain(publication.split.values(), former.into_iter().flat_map(BTreeMap::values)).flat_map(|version| &version.backends);
        let backends = self.locate(workload, copies, &places, connectivity).await?;

        let group = self.prepared(joining, &state).await?;
        let sides = group.loaded.iter().map(|(carrier, loaded)| {
            let entries = former_entries(self.routed(), &state, loaded);
            let side = |versions| self.carried(&state, carrier, workload, versions, &backends, &entries);
            let previous = publication.routes.is_returnable().then(|| former.map_or_else(|| Ok(Routes::default()), side)).transpose()?;
            Ok((carrier.clone(), (side(&publication.split)?, previous)))
        });
        let sides = sides.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let next = |carrier: &Carrier| sides.get(carrier).map(|(next, _)| (publication.file.clone(), next.clone())).into_iter().collect::<BTreeMap<_, _>>();
        let installed = match Box::pin(group.switch(next, &BTreeMap::new(), async |_| Ok(()))).await {
            Ok(mut states) => states.remove(&publication.file).unwrap_or_default().serving,
            Err(error) => return Err(explained(&group, error).await.into()),
        };
        let former = sides.into_iter().filter(|(carrier, _)| installed.contains_key(carrier)).filter_map(|(carrier, (_, previous))| Some((carrier, previous?))).collect();
        let joined = publication.clone().joined(RouteState { serving: installed, former, ..RouteState::default() });
        self.record(&BTreeMap::from([(workload.clone(), joined)])).await
    }

    pub(crate) async fn install_fronts(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, carrier) = (self.state(), Carrier::ServiceProxy(machine.clone()));
        let recorded = state.publications.values().filter_map(|publication| Some((publication.file.as_str(), publication.routes.serving.get(&carrier).filter(|routes| !routes.is_empty())?)));
        let recorded = recorded.collect_vec();
        if recorded.is_empty() {
            return Ok(());
        }
        let Some(proxy) = self.proxy(&carrier, &state).await? else { return Ok(()) };
        Ok(proxy.install(recorded, LOADS_WITHIN).await?)
    }

    // --- [ROUTES]

    fn edge<'route>(&'route self, led: LedRoute<'route>) -> Option<&'route Edge> {
        let declared = self.routed().find(|routed| routed.route.visibility == Visibility::Public && routed.hostname == *led.hostname);
        declared.map_or(led.edge, |routed| routed.route.edge.as_ref()).filter(|_| led.route.visibility == Visibility::Public)
    }

    pub(super) fn shared<'split>(&'split self, versions: &'split BTreeMap<Revision, Version>) -> impl Iterator<Item = SharedRoute<'split>> {
        let led = versions.iter().flat_map(|(revision, version)| version.routes.led().map(move |led| (led.address(), [(led, (*revision, version))])));
        grouped::<_, _, Vec<_>>(led).into_values().filter_map(|routes| {
            let (led, versions): (Vec<_>, BTreeMap<_, _>) = routes.into_iter().unzip();
            let limits = led.iter().map(|led| led.route.timeout).collect::<Option<Vec<_>>>();
            let led = *led.first()?;
            Some(SharedRoute { led: LedRoute { edge: self.edge(led), ..led }, timeout: limits.into_iter().flatten().max().map(Into::into), versions })
        })
    }

    fn carried(
        &self,
        state: &Snapshot,
        carrier: &Carrier,
        workload: &Address,
        versions: &BTreeMap<Revision, Version>,
        backends: &BTreeMap<String, Backend>,
        former: &BTreeMap<&Hostname, Vec<Entry>>,
    ) -> Result<Routes, DeploymentError> {
        let (place, exposure) = (carrier.place(), state.exposure());
        let revisions = |versions: &BTreeMap<Revision, &Version>, path: Option<&str>, answered: &dyn Display| {
            let revisions = versions.iter().map(|(revision, version)| {
                let upstreams = version.backends.keys().filter_map(|identity| backends.get(identity)).map(|backend| backend.upstream(&place, path, answered));
                Ok((Publication::label(*revision), traefik::Revision { weight: version.weight, backends: upstreams.flatten_ok().collect::<Result<_, DeploymentError>>()? }))
            });
            revisions.collect::<Result<BTreeMap<_, _>, DeploymentError>>()
        };
        let routes = match carrier {
            Carrier::ServiceProxy(machine) => {
                let port = state.fronting(workload).remove(machine).filter(|_| !versions.is_empty());
                let versions = versions.iter().map(|(revision, version)| (*revision, version)).collect();
                let fronting =
                    port.map(|port| Ok::<_, DeploymentError>(Route { entry_point: entry_point(&front(port), port).into(), http: Some(Http { .. }), revisions: revisions(&versions, None, workload)? }));
                fronting.transpose()?.into_iter().collect()
            }
            Carrier::Entrance(_) => {
                let entered = self.shared(versions).filter(|shared| exposure.refusal(shared.led).is_none()).map(|SharedRoute { led, timeout, versions }| {
                    let revisions = revisions(&versions, led.path(), led.hostname)?;
                    Ok(led.routes(self.environment.ingress.as_ref(), former, timeout).map(|route| Route { revisions: revisions.clone(), ..route }).collect_vec())
                });
                entered.collect::<Result<Vec<_>, DeploymentError>>()?.concat()
            }
        };
        Ok(Routes::new(routes)?)
    }

    // --- [VISITORS]

    pub(crate) async fn idle(&self, copies: &BTreeMap<String, ComputeTarget>) -> BTreeSet<String> {
        let state = self.state();
        let routed = state.routed(Timestamp::now());
        let unrouted = copies.iter().filter(|(identity, _)| !routed.contains(identity.as_str())).filter_map(|(identity, place)| Some((place.try_as_machine_ref()?.clone(), [identity])));
        let unrouted = grouped::<_, _, Vec<_>>(unrouted);
        let looking = self.on_engines(unrouted.keys().cloned(), &state, async |machine, docker| {
            let copies = unrouted.get(machine).into_iter().flatten();
            let looking = each(copies, docker.concurrency, async |identity| {
                let connections = docker.drain(identity, IDLE_WITHIN).await;
                connections.is_ok_and(|connections| connections.is_empty()).then(|| (*identity).clone())
            });
            Ok(looking.await)
        });
        looking.await.into_iter().flatten().flatten().flatten().collect()
    }
}

impl Claimed<'_> {
    pub(crate) async fn complete_routes_of(&self, workloads: &BTreeSet<&Address>, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let incomplete = incomplete(&Context::state(self).await?, connectivity).into_iter().filter(|workload| workloads.contains(workload));
        let completing = stream::iter(incomplete).then(async |workload| {
            let completing =
                self.briefly([workload.operation()], format!("lead every entrance and every cluster to {workload}"), async |claimed| claimed.complete_route(&workload, connectivity).await);
            Box::pin(completing).await.err().map(|error| error.at(workload.clone()))
        });
        DeploymentError::all(completing.collect::<Vec<_>>().await.into_iter().flatten())
    }

    async fn complete_route(&self, workload: &Address, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let refused = self.rule_copies(connectivity, workload, zirbana_firewall::Change::Open, |_| true).await;
        DeploymentError::all(refused.into_iter().map(|(_, error)| error))?;
        Box::pin(Entrances::new(self).complete(workload, connectivity)).await
    }
}

impl Operator<'_> {
    pub(crate) async fn complete_routes(&self, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let incomplete = incomplete(&self.state().await?, connectivity);
        self.lead_each(incomplete, "every cluster", async |claimed, workload| claimed.complete_route(workload, connectivity).await).await
    }

    pub(crate) async fn republish(&self, connectivity: &Connectivity<'_>, cluster: &Id<{ Kind::Cluster }>) -> Result<(), DeploymentError> {
        let (state, place) = (self.state().await?, ComputeTarget::from(cluster.clone()));
        let led = state.published().filter(|(_, publication)| publication.runs_on(&place)).map(|(workload, _)| workload);
        let renewing = self.lead_each(led, format!("the nodes of {cluster}"), async |claimed, workload| {
            let splits = claimed.state().publication(workload).map(|publication| (workload.clone(), publication.split.clone())).into_iter().collect();
            Box::pin(Entrances::new(claimed).publish_recorded(&splits, connectivity)).await
        });
        renewing.await
    }

    async fn lead_each(
        &self,
        workloads: impl IntoIterator<Item = Address>,
        others: impl Display,
        work: impl AsyncFn(&Claimed<'_>, &Address) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let leading = stream::iter(workloads).then(async |workload| {
            let (scope, command) = (Scope::write([&workload.operation()]), format!("lead every entrance and {others} to {workload}"));
            Box::pin(self.claimed(scope, command, async |claimed| work(claimed, &workload).await)).await.err().map(|error| error.at(workload.clone()))
        });
        DeploymentError::all(leading.collect::<Vec<_>>().await.into_iter().flatten())
    }
}

fn incomplete(state: &Snapshot, connectivity: &Connectivity<'_>) -> BTreeSet<Address> {
    let known = connectivity.placement.processes.iter().map(|run| Address::from(&run.process)).chain(state.published().map(|(workload, _)| workload));
    let renamed = known.filter(|workload| state.lacks_fronts(workload) || connectivity.names(workload) != state.publication(workload).map_or_default(Publication::names));
    renamed.chain(state.incomplete()).collect()
}

fn standing(state: &Snapshot, workload: &Address) -> BTreeMap<Revision, Version> {
    let serving = state.replicas.get(workload).into_iter().flat_map(Replicas::serving).map(|(name, member)| (member.release, [(member.container(name).to_owned(), member.on.clone())]));
    let versions = grouped::<_, _, BTreeMap<_, _>>(serving).into_iter().map(|(release, backends)| {
        let revision = state.releases.find(release).map_or(Revision { at: Timestamp::UNIX_EPOCH, id: release }, |identity| identity.revision);
        (revision, Version { weight: NonZero::<u32>::MIN, backends, routes: routes::Routes::default() })
    });
    versions.collect()
}

fn within(group: &Proxies<'_, Carrier, Container>, routes: RouteState<Carrier>) -> RouteState<Carrier> { routes.filter(|carrier| carrier.is_entrance() || group.members.contains_key(carrier)) }

pub(super) fn proposed(sides: impl IntoIterator<Item = (Id<{ Kind::Cluster }>, [Traffic; 2])>) -> RouteState<Id<{ Kind::Cluster }>, Traffic> {
    let sides = sides.into_iter().map(|(cluster, [previous, next])| (Some((cluster.clone(), next)).filter(|(_, next)| *next != previous), (cluster, previous)));
    let (next, serving): (Vec<_>, BTreeMap<_, _>) = sides.unzip();
    RouteState { serving, next: next.into_iter().flatten().collect(), ..RouteState::default() }
}

fn moves(clusters: &RouteState<Id<{ Kind::Cluster }>, Traffic>) -> impl Iterator<Item = (Id<{ Kind::Cluster }>, (Traffic, Traffic))> {
    clusters.next.iter().filter_map(|(cluster, next)| Some((cluster.clone(), (clusters.serving.get(cluster)?.clone(), next.clone()))))
}

// --- [EVIDENCE]

pub(super) async fn at_each(group: &Proxies<'_, Carrier, Container>, work: impl AsyncFn(&Carrier, &Proxy<Container>) -> Result<(), RouteError>) -> Result<(), PublishError> {
    let (_, failed) = group.each(work).await;
    if failed.is_empty() { Ok(()) } else { Err(explained(group, SwitchError::Refused(Failure::Proxies(failed))).await) }
}

async fn explained(group: &Proxies<'_, Carrier, Container>, error: SwitchError<Carrier>) -> PublishError {
    let failures = if let Failure::Proxies(failures) = error.failure() { Some(failures) } else { None };
    let seeing = failures.into_iter().flatten().filter(|(_, failure)| is_unserving(failure)).map(async |(carrier, failure)| {
        let is_cut_off = matches!(failure, RouteError::Host(_) | RouteError::Docker(_));
        let unserved = match group.members.get(carrier) {
            Some(proxy) if is_cut_off && proxy.answering(LOADS_WITHIN).await.is_ok() => return None,
            Some(proxy) => seen(proxy, failure).await,
            None => Unserved::Unserving(failure.to_string()),
        };
        Some((carrier.clone(), unserved))
    });
    let carriers = join_all(seeing).await.into_iter().flatten().collect::<BTreeMap<_, _>>();
    if carriers.is_empty() { PublishError::Switch(error) } else { PublishError::Unserved { carriers, outcome: Some(error) } }
}

const fn is_unserving(failure: &RouteError) -> bool {
    match failure {
        RouteError::Decode(_) | RouteError::Unloaded { .. } | RouteError::Unanswered { .. } | RouteError::Host(_) | RouteError::Docker(_) | RouteError::LeftOut => true,
        RouteError::Path { .. }
        | RouteError::Duplicate { .. }
        | RouteError::Revision { .. }
        | RouteError::Unready(_)
        | RouteError::Uncertified { .. }
        | RouteError::Overlapping { .. }
        | RouteError::ResolverAbsent => false,
    }
}

pub(super) async fn seen(proxy: &Proxy<Container>, failure: &RouteError) -> Unserved {
    match proxy.host.docker.container(&proxy.host.id).await {
        Ok(Some(container)) if container.is_running() => Unserved::Unserving(Report::new(failure).to_string()),
        Ok(_) => Unserved::Unserving("its container does not run".to_owned()),
        Err(error) => Unserved::Unreached(error.into()),
    }
}

fn unsaved(error: DeploymentError) -> io::Error { io::Error::new(ErrorKind::from(error.class()), error) }
