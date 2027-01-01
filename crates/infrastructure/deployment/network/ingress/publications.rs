use core::{fmt::Display, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::api;
use zirbana::errors::grouped;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::Addressed;
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::graph::Interruption;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{self, Check, Endpoint, Expected, Failure, LoadedConfiguration, Probe, Proxies, Proxy, Route, RouteError, RouteState, Routes, SwitchError};
use zirbana_state::Scope;
use zirbana_state::records::Revision;

use super::exposure::front_route;
use super::{Entrances, LOADS_WITHIN, LedRoute, PROBE_INTERVAL, PROBE_TIMEOUT, former_entries, readiness};
use crate::errors::class::FailureClass;
use crate::errors::refused;
use crate::host::each;
use crate::host::ownership::named_version;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Context, Operator};
use crate::state::Snapshot;
use crate::state::work::routes::{self, Carrier, Publication, Version};
use crate::{Classified, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Backend {
    pub identity: String,
    pub on: ComputeTarget,
    pub endpoints: BTreeMap<ComputeTarget, BTreeSet<Endpoint>>,
    pub protocol: api::Protocol = api::Protocol::Http1,
    pub ready: Option<Check> = None,
}

impl Backend {
    pub(crate) async fn located(
        docker: &ProjectClient,
        (copy, on): (&str, &Id<{ Kind::Machine }>),
        (port, protocol): (NonZero<u16>, api::Protocol),
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<Self, DeploymentError> {
        let container = docker.current(copy).await?.filter(|current| docker.project.matches(current.labels()) && current.is_running()).ok_or_else(|| DockerError::missing(copy))?;
        let network = connectivity.project.network().name;
        let endpoints = reached(places, connectivity, |place| {
            let endpoint = match connectivity.backend_addresses(place, on)? {
                Some(addresses) => addresses.iter().find_map(|ip| container.endpoint(port, |address| *address == ip.to_canonical())).map(Endpoint::Socket),
                None => Container::endpoint(&container, &network, port),
            };
            Ok(endpoint.into_iter().collect())
        });
        Ok(Self { identity: container.id.clone(), on: on.clone().into(), endpoints: endpoints?, protocol, ready: readiness(container.labels(), port)? })
    }

    pub(crate) async fn clustered(
        namespace: &Namespace,
        (copy, on): (&str, &Id<{ Kind::Cluster }>),
        (port, protocol): (NonZero<u16>, api::Protocol),
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<Self, DeploymentError> {
        let version = named_version(namespace, copy).ok_or_else(|| refused(&on.into(), format!("runs no version with the name {copy}")))?;
        let (within, backends) = (ComputeTarget::from(on.clone()), version.backends().await?);
        let endpoints = reached(places, connectivity, |place| {
            if *place == within {
                Ok([Endpoint::Name { host: copy.to_owned(), port }].into())
            } else {
                Ok(connectivity.node_sockets(place, on, &backends.nodes)?.into_iter().map(Endpoint::Socket).collect())
            }
        });
        Ok(Self { identity: copy.to_owned(), on: within, endpoints: endpoints?, protocol, .. })
    }

    fn upstream(&self, place: &ComputeTarget, path: Option<&str>, answered: &dyn Display) -> Result<Vec<traefik::Backend>, DeploymentError> {
        let endpoints = self.endpoints.get(place).ok_or_else(|| refused(&place.into(), format!("has no private network to {}, where a copy answers for {answered}", self.on)))?;
        let check = self.ready.clone().unwrap_or_else(|| Check::Http { path: path.unwrap_or("/").to_owned(), expected: Expected::Answer });
        let probe = Probe { check, interval: PROBE_INTERVAL, timeout: PROBE_TIMEOUT };
        let protocol = match self.protocol {
            api::Protocol::Http1 => traefik::Protocol::Http1,
            api::Protocol::Http2 => traefik::Protocol::Http2,
        };
        Ok(endpoints.iter().map(|endpoint| traefik::Backend { endpoint: endpoint.clone(), protocol, probe: Some(probe.clone()) }).collect())
    }
}

#[derive(Debug, derive_more::Display)]
pub(crate) enum Unserved {
    #[display("no proxy runs on its machine")]
    Absent,
    #[display("{_0}")]
    Unserving(String),
    #[display("this computer cannot reach it, and nobody confirmed that it is lost: {_0}")]
    Unreached(DeploymentError),
}

impl From<Result<String, DockerError>> for Unserved {
    fn from(outage: Result<String, DockerError>) -> Self { outage.map_or_else(|error| Self::Unreached(error.into()), Self::Unserving) }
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
}

impl Classified for PublishError {
    fn class(&self) -> FailureClass {
        match self {
            Self::Unattended => FailureClass::Refused,
            Self::Unserved { .. } => FailureClass::Unavailable,
            Self::Switch(error) => error.failure().kind().into(),
            Self::Refused(failure) => failure.class(),
        }
    }

    fn raised(self) -> DeploymentError {
        match self {
            Self::Refused(refusal) => refusal,
            error => Arc::new(error).into(),
        }
    }
}

#[derive(Clone)]
pub(super) struct SharedRoute<'split> {
    pub led: LedRoute<'split>,
    pub timeout: Option<Duration>,
    pub versions: BTreeMap<Revision, &'split Version>,
}

struct Transition<'split> {
    workload: &'split Address,
    carriers: BTreeSet<Carrier>,
    earlier: Publication,
    next: Publication,
}

impl Transition<'_> {
    fn published(&self, routes: RouteState<Carrier>) -> Publication {
        let is_kept = routes == self.earlier.routes;
        if is_kept && !self.next.clusters.is_switching() {
            return Publication { split: self.next.split.clone(), ..self.earlier.clone() };
        }
        Publication { routes: if is_kept { routes.settled() } else { routes }, ..self.next.clone() }
    }

    fn saved(&self, routes: &RouteState<Carrier>) -> Publication {
        if routes.is_settled() { Publication { routes: routes.clone(), ..self.earlier.clone().settled() } } else { self.published(routes.clone()) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

// --- [LIFECYCLE]

impl Entrances<'_> {
    pub(crate) async fn publish(&self, splits: &BTreeMap<Address, BTreeMap<Revision, Version>>, backends: &BTreeMap<String, Backend>, connectivity: &Connectivity<'_>) -> Result<(), PublishError> {
        let publishing = self.in_service(splits.keys(), async |state| {
            let building = splits.iter().map(async |(workload, versions)| {
                let clusters = self.traffic(workload, versions, backends, connectivity).await.map_err(|error| error.at(workload.clone()))?;
                let is_routed = versions.values().any(|version| !version.routes.is_empty());
                let is_carried = is_routed || !clusters.serving.is_empty() || !state.fronting(workload).is_empty() || state.publication(workload).is_some();
                let earlier = state.publication(workload).cloned().unwrap_or_else(|| Publication::new(self.file(state, workload)));
                let carriers = Self::carriers(state, workload, is_routed || earlier.is_entered());
                let next = Publication { split: versions.clone(), former: Some(earlier.split.clone()), clusters, ..earlier.clone() };
                Ok(is_carried.then_some(Transition { workload, carriers, earlier, next }))
            });
            let transitions = DeploymentError::settled::<_, Vec<_>>(building).await?.into_iter().flatten().collect_vec();
            let is_attended = state.serving().next().is_some();
            let is_led = |routed: &&Addressed| transitions.iter().any(|transition| !transition.next.split.is_empty() && routed.route.target.declared() == Some(transition.workload));
            let shown = self.routed().filter(|routed| is_attended && is_led(routed));
            state.exposure().refusals(self.public_ingress(), shown).next().map_or(Ok(()), |(_, refusal)| Err(refusal))?;
            self.switch(state, transitions, backends).await
        });
        publishing.await
    }

    pub(crate) async fn restore(&self, workloads: &BTreeSet<Address>) -> Result<(), PublishError> { self.in_service(workloads.iter(), async |state| self.go_back(state, workloads).await).await }

    pub(crate) async fn settle(&self, workloads: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let routes = workloads.iter().map(|workload| workload.child(Segment::Ingress).operation());
        let settling = self.beside(routes, async |claimed| {
            let state = claimed.state();
            let settled = workloads.iter().filter_map(|workload| Some((workload.clone(), state.publication(workload)?.clone().settled())));
            Entrances::new(claimed).record(settled).await
        });
        settling.await
    }

    async fn record(&self, publications: impl IntoIterator<Item = (Address, Publication)>) -> Result<(), DeploymentError> {
        let state = self.state();
        let changed = publications.into_iter().filter(|(workload, publication)| state.publication(workload) != Some(publication)).collect::<BTreeMap<_, _>>();
        if changed.is_empty() { Ok(()) } else { Ok(self.claim.record_publications(&changed).await?) }
    }

    fn file(&self, state: &Snapshot, workload: &Address) -> String {
        let stem = iter::chain(self.preview().map(ToString::to_string), [workload.to_string().replace(':', "_").replace('/', ".")]).join(".");
        let is_taken = state.publications.values().any(|publication| publication.file == stem);
        iter::chain([stem], is_taken.then(|| Uuid::new_v4().simple().to_string())).join(".")
    }
}

// --- [SWITCHING]

impl Entrances<'_> {
    pub(super) async fn go_back(&self, state: &Snapshot, workloads: impl IntoIterator<Item = &Address>) -> Result<(), PublishError> {
        let recorded = workloads.into_iter().filter_map(|workload| Some((workload, state.publication(workload)?)));
        let returning = recorded.filter(|(_, publication)| !(publication.routes.is_settled() && publication.clusters.is_settled()));
        let returning = returning.map(|(workload, publication)| (workload.clone(), Publication { clusters: publication.clusters.clone().reversed(), ..publication.clone() }));
        let returning = returning.collect::<BTreeMap<_, _>>();
        if returning.is_empty() {
            return Ok(());
        }
        let left = returning.values().flat_map(|publication| moves(&publication.clusters)).map(|(cluster, (previous, next))| (cluster, (next, previous)));
        let clusters = self.clusters(left).await?;
        self.record(returning.clone()).await?;

        let restoring = async {
            let changed = || returning.iter().filter(|(_, publication)| !publication.routes.is_settled());
            let carriers = changed().flat_map(|(workload, publication)| Self::carriers(state, workload, publication.routes.serving.keys().any(Carrier::is_entrance)));
            let group = self.group(carriers.collect(), state).await?;
            let earlier = changed().map(|(_, publication)| (publication.file.clone(), within(&group, publication.routes.clone()))).collect();
            let save = async |states: &BTreeMap<String, RouteState<Carrier>>| {
                let restored = returning.iter().filter_map(|(workload, publication)| Some((workload.clone(), Publication { routes: states.get(&publication.file)?.clone(), ..publication.clone() })));
                self.record(restored).await.map_err(unsaved)
            };
            match Box::pin(group.restore(&earlier, save)).await {
                Ok(states) => Ok(states),
                Err(restoring) => Err(explained(&group, SwitchError::Unrestored { failure: None, restoring }).await),
            }
        };
        let (restored, led) = (restoring.await, clusters.publish().await);
        let restored = restored?;
        led.map_err(|failure| failure.during("return to the former version in every cluster"))?;
        let returned = returning.into_iter().map(|(workload, publication)| {
            let routes = restored.get(&publication.file).cloned().unwrap_or(publication.routes);
            (workload, Publication { routes, ..publication }.returned())
        });
        Ok(self.record(returned).await?)
    }

    async fn switch(&self, state: &Snapshot, transitions: Vec<Transition<'_>>, backends: &BTreeMap<String, Backend>) -> Result<(), PublishError> {
        let leads_to_gateway = |next: &Publication| next.clusters.clone().completed().serving.values().any(|traffic| !traffic.routes.is_empty());
        let needs_entrances = |Transition { next, .. }: &Transition<'_>| next.split.values().any(|version| !version.routes.is_empty()) && !leads_to_gateway(next);
        (state.serving().next().is_some() || !transitions.iter().any(needs_entrances)).ok_or(PublishError::Unattended)?;
        let clusters = self.clusters(transitions.iter().flat_map(|transition| moves(&transition.next.clusters))).await?;
        let group = self.prepared(transitions.iter().flat_map(|transition| &transition.carriers).cloned().collect(), state).await?;
        let present = |earlier: Publication| Publication { routes: within(&group, earlier.routes), ..earlier };
        let transitions = transitions.into_iter().map(|transition| Transition { earlier: present(transition.earlier), ..transition }).collect_vec();
        let desired = group.loaded.iter().map(|(carrier, loaded)| {
            let carried = transitions.iter().filter(|transition| transition.carriers.contains(carrier));
            let carried = carried.map(|Transition { workload, next, .. }| Ok((next.file.clone(), self.carried(state, (carrier, loaded), (workload, &next.split), backends)?)));
            Ok((carrier.clone(), carried.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?))
        });
        let desired = desired.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let save = async |states: &BTreeMap<String, RouteState<Carrier>>| {
            let saved = transitions.iter().filter_map(|transition| Some((transition.workload.clone(), transition.saved(states.get(&transition.earlier.file)?))));
            self.record(saved).await.map_err(unsaved)
        };
        let earlier = transitions.iter().map(|Transition { earlier, .. }| (earlier.file.clone(), earlier.routes.clone())).collect();
        let states = match Box::pin(group.switch(|carrier| desired.get(carrier).cloned().unwrap_or_default(), &earlier, save)).await {
            Ok(states) => states,
            Err(error) => return Err(explained(&group, error).await),
        };
        let published = transitions.iter().map(|transition| (transition.workload, transition.published(states.get(&transition.earlier.file).cloned().unwrap_or_default()))).collect_vec();
        if transitions.iter().any(|transition| transition.next.clusters.is_switching()) {
            self.record(published.iter().map(|(workload, publication)| ((*workload).clone(), publication.clone()))).await?;
            if let Err(failure) = clusters.publish().await {
                let failure = failure.during("put the next version into service in every cluster, so the former one was called back");
                let moved = iter::zip(&transitions, &published).filter(|(transition, (_, publication))| *publication != transition.earlier).map(|(transition, _)| transition.workload);
                return match Box::pin(self.go_back(&self.state(), moved)).await {
                    Err(unserved @ PublishError::Unserved { .. }) => Err(unserved),
                    returned => Ok(DeploymentError::cleaned(Err(failure), returned.map_err(DeploymentError::from))?),
                };
            }
        }
        let completed = published.into_iter().map(|(workload, publication)| (workload.clone(), Publication { clusters: publication.clusters.completed(), ..publication }));
        self.record(completed).await.map_err(|error| PublishError::Switch(SwitchError::Unsaved(Failure::Storage(unsaved(error)))))
    }

    async fn prepared(&self, carriers: BTreeSet<Carrier>, state: &Snapshot) -> Result<Proxies<'_, Carrier, Container>, PublishError> {
        let group = self.group(carriers, state).await?;
        at_each(&group, async |carrier, proxy| self.install_certificates(carrier, proxy, group.loaded.get(carrier), Interruption::None).await).await.map(|()| group)
    }
}

pub(super) async fn at_each(group: &Proxies<'_, Carrier, Container>, work: impl AsyncFn(&Carrier, &Proxy<Container>) -> Result<(), RouteError>) -> Result<(), PublishError> {
    let (_, failed) = group.each(work).await;
    if failed.is_empty() { Ok(()) } else { Err(explained(group, SwitchError::Refused(Failure::Proxies(failed))).await) }
}

fn within(group: &Proxies<'_, Carrier, Container>, routes: RouteState<Carrier>) -> RouteState<Carrier> { routes.filter(|carrier| carrier.is_entrance() || group.members.contains_key(carrier)) }

fn moves(clusters: &RouteState<Id<{ Kind::Cluster }>, Traffic>) -> impl Iterator<Item = (Id<{ Kind::Cluster }>, (Traffic, Traffic))> {
    clusters.next.iter().filter_map(|(cluster, next)| Some((cluster.clone(), (clusters.serving.get(cluster)?.clone(), next.clone()))))
}

async fn explained(group: &Proxies<'_, Carrier, Container>, error: SwitchError<Carrier>) -> PublishError {
    let carriers = group.outages(error.failure()).await.into_iter().map(|(carrier, outage)| (carrier, outage.into())).collect::<BTreeMap<_, _>>();
    if carriers.is_empty() { PublishError::Switch(error) } else { PublishError::Unserved { carriers, outcome: Some(error) } }
}

fn unsaved(error: DeploymentError) -> io::Error { io::Error::new(ErrorKind::from(error.class()), error) }

// --- [COMPLETION]

impl Entrances<'_> {
    pub(crate) async fn publish_recorded(&self, splits: &BTreeMap<Address, BTreeMap<Revision, Version>>, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let locating = splits.iter().map(async |(workload, versions)| {
            let copies = versions.values().flat_map(|version| &version.backends);
            self.locate(workload, copies, &connectivity.places(workload), connectivity).await
        });
        let backends = DeploymentError::settled::<_, Vec<_>>(locating).await?.into_iter().flatten().collect();
        Ok(Box::pin(self.publish(splits, &backends, connectivity)).await?)
    }

    pub(crate) async fn install_fronts(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, carrier) = (self.state(), Carrier::ServiceProxy(machine.clone()));
        let recorded = state.recorded_routes(&carrier).collect_vec();
        if recorded.is_empty() {
            return Ok(());
        }
        let Some(proxy) = self.proxy(&carrier, &state).await? else { return Ok(()) };
        Ok(proxy.install(&proxy.answering(LOADS_WITHIN).await?, recorded, LOADS_WITHIN).await?)
    }

    async fn locate<'split>(
        &self,
        workload: &Address,
        copies: impl IntoIterator<Item = (&'split String, &'split ComputeTarget)>,
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<BTreeMap<String, Backend>, DeploymentError> {
        let state = self.state();
        let locating = copies.into_iter().collect::<BTreeMap<_, _>>().into_iter().map(async |(identity, on)| {
            let (port, protocol) = self.listener(connectivity.placement, workload)?;
            let recorded = state.replicas_of(workload).members.iter().find(|(name, member)| member.container(name) == identity);
            let served = (recorded.and_then(|(_, member)| member.ports.keys().next().copied()).unwrap_or(port), protocol);
            let backend = match on {
                ComputeTarget::Machine(machine) => Backend::located(&self.engine(machine, &state).await.map_err(|error| error.at(machine))?, (identity, machine), served, places, connectivity).await,
                ComputeTarget::Cluster(cluster) => Backend::clustered(&self.namespace(cluster).await?, (identity, cluster), served, places, connectivity).await,
            };
            Ok((identity.clone(), backend.map_err(|error| error.at(on))?))
        });
        DeploymentError::settled(locating).await
    }

    fn listener(&self, placement: &Placement, workload: &Address) -> Result<(NonZero<u16>, api::Protocol), DeploymentError> {
        let process = placement.run(workload).and_then(|run| Some((run.port?, self.document.process(&run.process)?.protocol())));
        process.or_else(|| Some((placement.container(workload)?.port?, api::Protocol::Http1))).ok_or_else(|| refused(workload, "listens on no port a route could lead to"))
    }

    async fn complete(&self, workload: &Address, connectivity: &Connectivity<'_>, renews: impl Fn(&Publication) -> bool) -> Result<(), DeploymentError> {
        if !self.state().publication(workload).is_some_and(renews) {
            self.join(workload, connectivity).await?;
            if self.state().is_named(workload, connectivity) {
                return Ok(());
            }
        }
        let state = self.state();
        let split = state.publication(workload).map_or_else(|| standing(&state, workload), |publication| publication.split.clone());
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
        let is_unshared = |routed: &&Addressed| routed.route.target.declared() == Some(workload) && publication.hostnames().any(|host| *host == routed.hostname) && self.is_uncertified(&state, routed);
        let unshared = self.routed().filter(|_| joining.iter().any(Carrier::is_entrance)).find(is_unshared);
        unshared.map_or(Ok(()), |routed| Err(refused(workload, format!("answers at {}, which has no certificate yet that several entrances share", routed.hostname))))?;
        let places = joining.iter().map(Carrier::place).collect();
        let former = publication.former.as_ref().filter(|_| publication.routes.former.values().any(|routes| !routes.is_empty()));
        let copies = iter::chain(publication.split.values(), former.into_iter().flat_map(BTreeMap::values)).flat_map(|version| &version.backends);
        let backends = self.locate(workload, copies, &places, connectivity).await?;

        let group = self.prepared(joining, &state).await?;
        let sides = group.loaded.iter().map(|(carrier, loaded)| {
            let side = |versions| self.carried(&state, (carrier, loaded), (workload, versions), &backends);
            let previous = publication.routes.is_returnable().then(|| former.map_or_else(|| Ok(Routes::default()), side)).transpose()?;
            Ok((carrier.clone(), (side(&publication.split)?, previous)))
        });
        let sides = sides.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let next = |carrier: &Carrier| sides.get(carrier).map(|(next, _)| (publication.file.clone(), next.clone())).into_iter().collect::<BTreeMap<_, _>>();
        let earlier = BTreeMap::from([(publication.file.clone(), publication.routes.clone())]);
        let serving = match Box::pin(group.switch(next, &earlier, async |_| Ok(()))).await {
            Ok(mut states) => states.remove(&publication.file).unwrap_or_default().serving,
            Err(error) => return Err(explained(&group, error).await.into()),
        };
        let joined = sides.into_iter().filter(|(carrier, _)| serving.contains_key(carrier)).filter_map(|(carrier, (_, previous))| Some((carrier, previous?)));
        let former = publication.routes.former.clone().into_iter().chain(joined).collect();
        let routes = RouteState { serving, former, ..RouteState::default() };
        self.record([(workload.clone(), Publication { routes, ..publication.clone() })]).await
    }
}

impl Claimed<'_> {
    pub(crate) async fn complete_routes_of(&self, workloads: &BTreeSet<&Address>, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let incomplete = incomplete(&Context::state(self).await?, connectivity).into_iter().filter(|workload| workloads.contains(workload));
        let completing = incomplete.map(async |workload| {
            let completing = self.briefly([workload.operation()], async |claimed| claimed.complete_route(&workload, connectivity, |_| false).await);
            Box::pin(completing).await.map_err(|error| error.at(workload.clone()))
        });
        DeploymentError::in_turn(completing).await
    }

    async fn complete_route(&self, workload: &Address, connectivity: &Connectivity<'_>, renews: impl Fn(&Publication) -> bool) -> Result<(), DeploymentError> {
        let refused = self.rule_copies(workload, zirbana_firewall::Change::Open, connectivity.unruled(workload, zirbana_firewall::Change::Open)).await;
        DeploymentError::all(refused.into_iter().map(|(_, error)| error))?;
        Box::pin(Entrances::new(self).complete(workload, connectivity, renews)).await
    }
}

impl Operator<'_> {
    pub(crate) async fn complete_routes(&self, connectivity: &Connectivity<'_>, renews: impl Fn(&Publication) -> bool) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let renewed = state.published().filter(|(_, publication)| renews(publication)).map(|(workload, _)| workload);
        let leading = incomplete(&state, connectivity).into_iter().chain(renewed).collect::<BTreeSet<_>>().into_iter().map(async |workload| {
            let (scope, command) = (Scope::write([&workload.operation()]), format!("lead every entrance and cluster to {workload}"));
            let leading = self.claimed(scope, command, async |claimed| claimed.complete_route(&workload, connectivity, &renews).await);
            Box::pin(leading).await.map_err(|error| error.at(workload.clone()))
        });
        DeploymentError::in_turn(leading).await
    }
}

impl Snapshot {
    fn is_named(&self, workload: &Address, connectivity: &Connectivity<'_>) -> bool {
        connectivity.names(workload) == self.publication(workload).map_or_default(Publication::names) && !self.lacks_fronts(workload)
    }
}

fn incomplete(state: &Snapshot, connectivity: &Connectivity<'_>) -> BTreeSet<Address> {
    let known = connectivity.placement.processes.iter().map(|run| Address::from(&run.process)).chain(state.published().map(|(workload, _)| workload));
    known.filter(|workload| !state.is_named(workload, connectivity)).chain(state.incomplete()).collect()
}

fn standing(state: &Snapshot, workload: &Address) -> BTreeMap<Revision, Version> {
    let serving = state.replicas_of(workload).serving().map(|(name, member)| (member.release, [(member.container(name).to_owned(), member.on.clone())]));
    let versions = grouped::<_, _, BTreeMap<_, _>>(serving)
        .into_iter()
        .map(|(release, backends)| (state.releases.revision(release), Version { weight: NonZero::<u32>::MIN, backends, routes: routes::Routes::default() }));
    versions.collect()
}

// --- [ROUTES]

impl Entrances<'_> {
    pub(super) fn shared<'split>(&'split self, versions: &'split BTreeMap<Revision, Version>) -> impl Iterator<Item = SharedRoute<'split>> {
        let led = versions.iter().flat_map(|(revision, version)| version.routes.led().map(move |led| (led.address(), [(led, (*revision, version))])));
        grouped::<_, _, Vec<_>>(led).into_values().filter_map(|routes| {
            let (led, versions): (Vec<_>, BTreeMap<_, _>) = routes.into_iter().unzip();
            let limits = led.iter().map(|led| led.route.timeout).collect::<Option<Vec<_>>>();
            let led = *led.first()?;
            let declared = self.routed().find(|routed| routed.route.visibility() == led.route.visibility() && routed.hostname == *led.hostname);
            let exposure = declared.map_or(led.exposure, |routed| &routed.route.exposure);
            Some(SharedRoute { led: LedRoute { exposure, ..led }, timeout: limits.into_iter().flatten().max().map(Into::into), versions })
        })
    }

    fn carried(
        &self,
        state: &Snapshot,
        (carrier, loaded): (&Carrier, &LoadedConfiguration),
        (workload, versions): (&Address, &BTreeMap<Revision, Version>),
        backends: &BTreeMap<String, Backend>,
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
                port.map(|port| Ok::<_, DeploymentError>(front_route(port, revisions(&versions, None, workload)?))).transpose()?.into_iter().collect()
            }
            Carrier::Entrance(_) => {
                let former = former_entries(self.routed(), state, loaded);
                let entered = self.shared(versions).filter(|shared| exposure.refusal(shared.led).is_none()).map(|SharedRoute { led, timeout, versions }| {
                    let revisions = revisions(&versions, led.path(), led.hostname)?;
                    Ok(led.routes(self.environment.ingress.as_ref(), &former, timeout).map(|route| Route { revisions: revisions.clone(), ..route }).collect_vec())
                });
                entered.collect::<Result<Vec<_>, DeploymentError>>()?.concat()
            }
        };
        Ok(Routes::new(routes)?)
    }
}

// --- [VISITORS]

impl Entrances<'_> {
    pub(crate) async fn idle(&self, copies: &BTreeMap<String, ComputeTarget>) -> BTreeSet<String> {
        const IDLE_WITHIN: Duration = Duration::from_secs(2);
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
