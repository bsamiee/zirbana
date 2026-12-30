use core::{fmt::Display, iter, net::SocketAddr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use futures::StreamExt;
use futures::future::join_all;
use futures::stream;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::{App, api};
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::route::{Addressed, Edge, Visibility};
use zirbana_docker::{Docker, containers};
use zirbana_kubernetes::traffic::Traffic;
use zirbana_placement::placement::Placement;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{
    self, Change, Check, Endpoint, Expected, Failure, HttpBackend, HttpRoute, LoadedConfiguration, Probe, Protocol, Proxies, Proxy, Route, RouteError, RouteState, Routes, SwitchError,
};
use zirbana_state::Scope;
use zirbana_state::records::Revision;

use super::clusters::Changes;
use super::exposure::Entry;
use super::{Entrances, IDLE_WITHIN, LOADS_WITHIN, LedRoute, PROBE_INTERVAL, PROBE_TIMEOUT, dns, former_entries, is_uncertified, readiness};
use crate::DeploymentError;
use crate::clusters::named_version;
use crate::errors::class::FailureClass;
use crate::errors::refused;
use crate::host::Run;
use crate::machines::configuration;
use crate::network::connectivity::{Connectivity, PathError};
use crate::operator::Operator;
use crate::services::traefik::{entry_point, front};
use crate::state::replicas::Replicas;
use crate::state::work::routes::{self, Carrier, Exposure, Publication};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SPLITS]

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

    fn upstream(&self, place: &ComputeTarget, path: Option<&str>, answered: &impl Display) -> Result<Vec<HttpBackend>, DeploymentError> {
        let endpoints = self.endpoints.get(place).ok_or_else(|| refused(&place.into(), format!("has no private network to {}, where a copy answers for {answered}", self.on)))?;
        let check = self.ready.clone().unwrap_or_else(|| Check::Http { path: path.unwrap_or("/").to_owned(), expected: Expected::Answer });
        let probe = Probe { check, interval: PROBE_INTERVAL, timeout: PROBE_TIMEOUT };
        Ok(endpoints.iter().map(|endpoint| HttpBackend { endpoint: endpoint.clone(), protocol: self.protocol, probe: Some(probe.clone()) }).collect())
    }
}

fn reached(
    places: &BTreeSet<ComputeTarget>,
    connectivity: &Connectivity<'_>,
    endpoints: impl Fn(&ComputeTarget) -> Result<BTreeSet<Endpoint>, PathError>,
) -> Result<BTreeMap<ComputeTarget, BTreeSet<Endpoint>>, DeploymentError> {
    let serving = connectivity.state.serving_machines().map(ComputeTarget::from).collect::<BTreeSet<_>>();
    let is_closed = |place: &ComputeTarget| place.try_as_machine_ref().is_some() && !serving.contains(place);
    let reached = places.iter().filter_map(|place| match endpoints(place) {
        Err(_) if is_closed(place) => None,
        Ok(endpoints) if endpoints.is_empty() => None,
        endpoints => Some(endpoints.map(|endpoints| (place.clone(), endpoints)).map_err(DeploymentError::from)),
    });
    reached.collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    pub weight: NonZero<u32> = NonZero::<u32>::MIN,
    pub backends: Vec<Backend>,
    pub routes: routes::Routes,
}

impl Version {
    fn revision(&self, place: &ComputeTarget, path: Option<&str>, answered: &impl Display) -> Result<traefik::Revision<HttpBackend>, DeploymentError> {
        let backends = self.backends.iter().map(|backend| backend.upstream(place, path, answered)).collect::<Result<Vec<_>, _>>()?;
        Ok(traefik::Revision { weight: self.weight, backends: backends.concat() })
    }
}

impl From<&Version> for routes::Version {
    fn from(Version { weight, backends, routes }: &Version) -> Self {
        Self { weight: *weight, backends: backends.iter().map(|backend| (backend.identity.clone(), backend.on.clone())).collect(), routes: routes.clone() }
    }
}

pub(crate) type Split = BTreeMap<Revision, Version>;

struct Labelled<'split> {
    front: String,
    versions: Vec<(String, &'split Version)>,
}

impl<'split> Labelled<'split> {
    fn new(workload: &Address, split: &'split Split) -> Self { Self { front: front(workload), versions: split.iter().map(|(revision, version)| (Publication::label(*revision), version)).collect() } }

    fn fronted(&self, port: NonZero<u16>, place: &ComputeTarget, workload: &Address) -> Result<Route<'_>, DeploymentError> {
        let revisions = self.versions.iter().map(|(label, version)| Ok((label.as_str(), version.revision(place, None, workload)?)));
        let revisions = revisions.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        Ok(HttpRoute { entry_point: entry_point(&self.front, port), revisions, .. }.into())
    }
}

// --- [CONNECTIONS]

#[derive(Debug, Default)]
pub(crate) struct Connections {
    pub open: BTreeMap<String, NonZero<usize>>,
    pub routed: BTreeSet<String>,
    pub unobserved: BTreeMap<ComputeTarget, DeploymentError>,
}

// --- [FAILURES]

#[derive(Debug, derive_more::Display)]
pub(crate) enum Unserved {
    #[display("its host answers, and its proxy does not follow: {_0}")]
    Unserving(String),
    #[display("this computer cannot reach it, and nobody confirmed that it is lost: {}", Report::new(_0))]
    Unreached(DeploymentError),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PublishError {
    #[error("no entrance of this environment serves yet")]
    Unattended,
    #[error(transparent)]
    Refused(DeploymentError),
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
            PublishError::Switch(failure) => failure.kind().into(),
            PublishError::Returned(failure) | PublishError::Unreturned { restoring: failure, .. } => failure.class(),
        };
        match error {
            PublishError::Refused(refusal) => refusal,
            error => Self::foreign(class, error),
        }
    }
}

// --- [TRANSITIONS]

struct Transition {
    workload: Address,
    file: String,
    earlier: Option<Publication>,
    next: BTreeMap<Revision, routes::Version>,
    clusters: Changes,
}

impl Transition {
    fn new(state: &Snapshot, preview: Option<&str>, workload: &Address, next: BTreeMap<Revision, routes::Version>, clusters: Changes) -> Self {
        let earlier = state.publication(workload).cloned();
        let file = earlier.as_ref().map_or_else(|| new_file(state, preview, workload), |publication| publication.file.clone());
        Self { workload: workload.clone(), file, earlier, next, clusters }
    }

    fn moves(&self) -> bool { self.clusters.values().any(|change| change.previous != change.next) }

    fn asks_entrances(&self) -> bool { self.earlier.as_ref().is_some_and(Publication::is_entered) || self.next.values().any(|version| !version.routes.is_empty()) }

    fn needs_entrances(&self) -> bool { self.next.values().any(|version| !version.routes.is_empty()) && self.clusters.values().all(|change| change.next.routes.is_empty()) }

    fn publication(&self, routes: RouteState<Carrier>, clusters: RouteState<Id<{ Kind::Cluster }>, Traffic>) -> Publication {
        let former = || self.earlier.as_ref().map_or_default(|earlier| earlier.split.clone());
        let (split, former) = match (&routes, &clusters, &self.earlier) {
            (RouteState::Serving(_), RouteState::Serving(_), _) => (former(), None),
            (_, _, Some(earlier)) if earlier.routes.changes() == routes.changes() && earlier.clusters.changes() == clusters.changes() => (earlier.split.clone(), earlier.former.clone()),
            (_, _, Some(_) | None) => (self.next.clone(), Some(former())),
        };
        Publication { file: self.file.clone(), split, former, routes, clusters }
    }

    fn standing(&self) -> RouteState<Id<{ Kind::Cluster }>, Traffic> { self.earlier.as_ref().map_or_else(|| RouteState::Serving(BTreeMap::new()), |earlier| earlier.clusters.clone()) }

    fn switching(&self, routes: &RouteState<Carrier>) -> Publication {
        let is_kept = self.earlier.as_ref().and_then(|earlier| earlier.routes.changes()) == routes.changes();
        match (self.moves(), is_kept) {
            (true, true) => self.publication(routes.clone().settled(), RouteState::Switching(self.clusters.clone())),
            (true, false) => self.publication(routes.clone(), RouteState::Switching(self.clusters.clone())),
            (false, true) => self.publication(routes.clone(), self.standing()),
            (false, false) => self.publication(routes.clone(), self.standing().settled()),
        }
    }

    fn saved(&self, routes: &RouteState<Carrier>) -> Publication {
        match routes {
            RouteState::Serving(_) => self.publication(routes.clone(), self.standing().settled()),
            RouteState::Switching(_) | RouteState::Switched(_) => self.switching(routes),
        }
    }

    fn served(&self, routes: &RouteState<Carrier>) -> Publication {
        let switching = self.switching(routes);
        let clusters = match switching.clusters {
            RouteState::Switching(changes) => RouteState::Switched(changes),
            settled => settled,
        };
        Publication { split: self.next.clone(), clusters, ..switching }
    }
}

fn new_file(state: &Snapshot, preview: Option<&str>, workload: &Address) -> String {
    let stem = iter::chain(preview.map(str::to_owned), [workload.to_string().replace(':', "_").replace('/', ".")]).join(".");
    let is_taken = state.publications.values().any(|publication| publication.file == stem);
    iter::chain([stem], is_taken.then(|| Uuid::new_v4().simple().to_string())).join(".")
}

struct Transitions(BTreeMap<String, Transition>);

impl FromIterator<Transition> for Transitions {
    fn from_iter<T: IntoIterator<Item = Transition>>(transitions: T) -> Self { Self(transitions.into_iter().map(|transition| (transition.file.clone(), transition)).collect()) }
}

impl Transitions {
    fn publications(&self, states: &BTreeMap<String, RouteState<Carrier>>, publication: fn(&Transition, &RouteState<Carrier>) -> Publication) -> BTreeMap<Address, Publication> {
        states.iter().filter_map(|(file, routes)| self.0.get(file).map(|transition| (transition.workload.clone(), publication(transition, routes)))).collect()
    }
}

fn returning(publication: &Publication, routes: &RouteState<Carrier>) -> Publication {
    match (routes, publication.clusters.clone()) {
        (RouteState::Serving(_), clusters @ RouteState::Serving(_)) =>
            Publication { file: publication.file.clone(), split: publication.former.clone().unwrap_or_default(), former: None, routes: routes.clone(), clusters },
        (_, RouteState::Switching(changes) | RouteState::Switched(changes)) => Publication { routes: routes.clone(), clusters: RouteState::Switching(changes), ..publication.clone() },
        (_, clusters) => Publication { routes: routes.clone(), clusters, ..publication.clone() },
    }
}

fn standing(state: &Snapshot, workload: &Address) -> BTreeMap<Revision, routes::Version> {
    let serving = state.replicas.get(workload).into_iter().flat_map(Replicas::serving).map(|(name, member)| (member.release, [(member.container(name).to_owned(), member.on.clone())]));
    let versions = grouped::<_, _, BTreeMap<_, _>>(serving).into_iter().map(|(release, backends)| {
        let revision = state.releases.find(release).map_or(Revision { at: Timestamp::UNIX_EPOCH, id: release }, |identity| identity.revision);
        (revision, routes::Version { weight: NonZero::<u32>::MIN, backends, routes: routes::Routes::default() })
    });
    versions.collect()
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Entrances<'_> {
    // --- [PUBLISHING]

    pub(crate) async fn publish(&self, splits: &BTreeMap<Address, Split>, connectivity: &Connectivity<'_>) -> Result<(), PublishError> {
        self.in_service(splits.keys(), async |state| self.publish_at(state, splits, connectivity).await).await
    }

    async fn publish_at(&self, state: &Snapshot, splits: &BTreeMap<Address, Split>, connectivity: &Connectivity<'_>) -> Result<(), PublishError> {
        let resumed = self.resumed(state, splits.keys()).await?;
        let state = &*resumed;
        let building = splits.iter().map(async |(workload, split)| {
            let clusters = self.traffic(state, (workload, split), connectivity).await.map_err(|error| error.at(workload.clone()))?;
            Ok((workload, split, clusters))
        });
        let built = DeploymentError::collected(join_all(building).await).map_err(PublishError::Refused)?;
        let is_carried = |(workload, split, clusters): &(&Address, &Split, Changes)| {
            let is_routed = split.values().any(|version| !version.routes.is_empty());
            is_routed || !clusters.is_empty() || !state.fronting(workload).is_empty() || state.publication(workload).is_some()
        };
        let carried = built.into_iter().filter(is_carried).collect_vec();
        let versions = carried.iter().map(|(workload, split, _)| (*workload, Labelled::new(workload, split))).collect::<BTreeMap<_, _>>();
        let transitions = carried.into_iter().map(|(workload, split, clusters)| {
            let next = split.iter().map(|(revision, version)| (*revision, version.into())).collect();
            Transition::new(state, self.preview(), workload, next, clusters)
        });
        let transitions = transitions.collect::<Transitions>();
        let (is_attended, exposure) = (state.serving().next().is_some(), state.exposure());
        let has_gateway = self.public_ingress().is_some_and(|ingress| ingress.gateways().next().is_some());
        let routed = versions.keys().filter_map(|workload| self.routes.get(*workload)).flatten().filter(|routed| !(has_gateway && routed.route.visibility == Visibility::Public));
        let refusal = routed.map(LedRoute::from).find_map(|led| exposure.refusal(led)).filter(|_| is_attended);
        refusal.map_or(Ok(()), |refusal| Err(PublishError::Refused(refusal)))?;
        let leaving = dns::former(self.routed(), state);
        let routes = |carrier: &Carrier, loaded: &LoadedConfiguration, workload: &Address| {
            let former = former_entries(self.routed(), &leaving, loaded);
            versions.get(workload).map_or_else(|| Ok(Vec::new()), |versions| self.carried(state, carrier, (workload, versions), (&exposure, &former)))
        };
        self.switch(state, &transitions, routes).await
    }

    pub(crate) async fn publish_recorded(&self, versions: &BTreeMap<Address, BTreeMap<Revision, routes::Version>>, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let splits = self.located(versions, |workload| connectivity.places(workload), connectivity).await?;
        Ok(Box::pin(self.publish(&splits, connectivity)).await?)
    }

    async fn located(
        &self,
        versions: &BTreeMap<Address, BTreeMap<Revision, routes::Version>>,
        places: impl Fn(&Address) -> BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<BTreeMap<Address, Split>, DeploymentError> {
        let (state, project, apps) = (self.claim.state(), self.connections.project, &self.connections.operator.document.apps);
        let copies = versions.values().flat_map(BTreeMap::values).flat_map(|version| version.backends.values());
        let (engines, unreached) = self.engines(&copies.filter_map(ComputeTarget::try_as_machine_ref).cloned().collect(), &state).await;
        DeploymentError::all(unreached.into_iter().map(|(machine, error)| error.at(&machine)))?;
        let locate = async |workload: &Address, (identity, on): (&String, &ComputeTarget)| {
            let (served, places) = (listener(apps, connectivity.placement, workload)?, places(workload));
            let gone = || refused(workload, format!("has a copy {identity} on {on} that no longer runs"));
            let recorded = state.replicas.get(workload).into_iter().flat_map(|replicas| &replicas.members).find(|(name, member)| member.container(name) == identity);
            let served = (recorded.and_then(|(_, member)| member.ports.keys().next().copied()).unwrap_or(served.0), served.1);
            match on {
                ComputeTarget::Machine(machine) => {
                    let docker = engines.get(machine).ok_or_else(gone)?;
                    let container = docker.container(identity).await?.filter(|container| project.owns(container.labels()) && container.is_running());
                    Backend::located(&container.ok_or_else(gone)?, machine, served, &places, connectivity)
                }
                ComputeTarget::Cluster(cluster) => {
                    let namespace = self.connections.namespace_on(cluster, &state, Some(self.claim)).await?;
                    let backends = named_version(&namespace, identity).ok_or_else(gone)?.backends().await?.ok_or_else(gone)?;
                    Backend::clustered(identity, cluster, served, &backends.nodes, &places, connectivity)
                }
            }
        };
        let locating = versions.iter().map(async |(workload, versions)| {
            let split = versions.iter().map(async |(revision, version)| {
                let backends = DeploymentError::collected(join_all(version.backends.iter().map(|copy| locate(workload, copy))).await)?;
                Ok::<_, DeploymentError>((*revision, Version { weight: version.weight, backends, routes: version.routes.clone() }))
            });
            let split = DeploymentError::collected(join_all(split).await)?.into_iter().collect::<Split>();
            Ok::<_, DeploymentError>((workload.clone(), split))
        });
        Ok(DeploymentError::collected(join_all(locating).await)?.into_iter().collect())
    }

    async fn complete(&self, workload: &Address, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        self.join(workload, connectivity).await?;
        let state = self.claim.state();
        let publication = state.publication(workload);
        if connectivity.names(workload) == publication.map_or_default(Publication::names) && !state.lacks_fronts(workload) {
            return Ok(());
        }
        let split = publication.map_or_else(|| standing(&state, workload), |publication| publication.split.clone());
        self.publish_recorded(&BTreeMap::from([(workload.clone(), split)]), connectivity).await
    }

    async fn join(&self, workload: &Address, connectivity: &Connectivity<'_>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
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
        let is_unshared = |routed: &&Addressed| publication.leads(&routed.hostname) && is_uncertified(self.connections.environment, &state, routed);
        let unshared = self.routes.get(workload).into_iter().flatten().filter(|_| joining.iter().any(Carrier::is_entrance)).find(is_unshared);
        unshared.map_or(Ok(()), |routed| Err(refused(workload, format!("answers at {}, which has no certificate yet that several entrances share", routed.hostname))))?;
        let places = || joining.iter().map(Carrier::place).collect();
        let locate = async |split: &BTreeMap<_, _>| self.located(&BTreeMap::from([(workload.clone(), split.clone())]), |_| places(), connectivity).await;
        let present = locate(&publication.split).await?.remove(workload).unwrap_or_default();
        let former = match publication.former.as_ref().filter(|_| publication.is_returnable()) {
            Some(former) => locate(former).await?.remove(workload),
            None => None,
        };

        let (engines, unreached) = self.engines(&machines(&joining), &state).await;
        let group = self.prepared(&joining, &engines, unreached, &state).await?;
        let (leaving, present, former) = (dns::former(self.routed(), &state), Labelled::new(workload, &present), former.as_ref().map(|former| Labelled::new(workload, former)));
        let sides = group.loaded.iter().map(|(carrier, loaded)| {
            let entries = former_entries(self.routed(), &leaving, loaded);
            let side = |versions| self.carried(&state, carrier, (workload, versions), (&exposure, &entries));
            let previous = former.as_ref().map(|former| Ok::<_, DeploymentError>(Routes::new(side(former)?)?)).transpose()?;
            Ok::<_, DeploymentError>((carrier, (previous.unwrap_or_default(), side(&present)?)))
        });
        let sides = sides.collect::<Result<BTreeMap<_, _>, _>>()?;
        let next = |carrier: &Carrier| sides.get(carrier).map(|(_, next)| (publication.file.clone(), next.clone())).into_iter().collect::<BTreeMap<_, _>>();
        let installed = match Box::pin(group.switch(next, &BTreeMap::new(), async |_| Ok(()))).await {
            Ok(mut states) => states.remove(&publication.file),
            Err(error) => return Err(explained(&group, error).await.into()),
        };
        let joined = sides.iter().filter_map(|(carrier, (previous, _))| Some(((*carrier).clone(), Change { previous: previous.clone(), next: installed.as_ref()?.routes(carrier)?.clone() })));
        self.record(&BTreeMap::from([(workload.clone(), publication.clone().joined(joined))])).await
    }

    pub(crate) async fn withdraw(&self, workloads: &BTreeSet<Address>) -> Result<(), PublishError> {
        let withdrawing = self.in_service(workloads.iter(), async |state| {
            let resumed = self.resumed(state, workloads.iter()).await?;
            let state = &*resumed;
            let published = workloads.iter().filter_map(|workload| Some((workload, state.publication(workload)?)));
            let transitions = published.map(|(workload, publication)| {
                let clusters = publication.clusters.served().map(|(cluster, traffic)| (cluster.clone(), Change { previous: traffic.clone(), next: Traffic::default() }));
                Transition::new(state, self.preview(), workload, BTreeMap::new(), clusters.collect())
            });
            self.switch(state, &transitions.collect(), |_, _, _| Ok(Vec::new())).await
        });
        withdrawing.await
    }

    pub(crate) async fn restore(&self, workloads: &BTreeSet<Address>) -> Result<(), PublishError> { self.in_service(workloads.iter(), async |state| self.go_back(state, workloads).await).await }

    async fn resumed<'subjects>(&self, state: &Snapshot, workloads: impl Iterator<Item = &'subjects Address>) -> Result<Arc<Snapshot>, PublishError> {
        let interrupted = workloads.filter(|workload| state.publication(workload).is_some_and(Publication::is_switching)).cloned().collect();
        Box::pin(self.go_back(state, &interrupted)).await?;
        Ok(self.claim.state())
    }

    async fn go_back(&self, state: &Snapshot, workloads: &BTreeSet<Address>) -> Result<(), PublishError> {
        let recorded = workloads.iter().filter_map(|workload| Some((workload.clone(), state.publication(workload)?.clone())));
        let changed = recorded.filter(|(_, publication)| publication.routes.changes().is_some() || publication.clusters.changes().is_some()).collect::<BTreeMap<_, _>>();
        if changed.is_empty() {
            return Ok(());
        }
        let clusters = self.clusters(state, changed.values().filter_map(|publication| publication.clusters.changes())).await.map_err(PublishError::Refused)?;
        self.renew(&changed.iter().map(|(workload, publication)| (workload.clone(), returning(publication, &publication.routes))).collect()).await.map_err(PublishError::Refused)?;

        let files = changed.iter().map(|(workload, publication)| (publication.file.as_str(), (workload, publication))).collect::<BTreeMap<_, _>>();
        let earlier = changed.values().filter(|publication| publication.routes.changes().is_some_and(|changes| !changes.is_empty()));
        let earlier = earlier.map(|publication| (publication.file.clone(), publication.routes.clone())).collect::<BTreeMap<_, _>>();
        let save = async |states: &BTreeMap<String, RouteState<Carrier>>| {
            let returned = states.iter().filter_map(|(file, routes)| files.get(file.as_str()).map(|(workload, publication)| ((*workload).clone(), returning(publication, routes))));
            self.record(&returned.collect()).await.map_err(unsaved)
        };
        let restoring = async {
            if earlier.is_empty() {
                return Ok(BTreeMap::new());
            }
            let carriers = changed.iter().flat_map(|(workload, publication)| Self::carriers(state, workload, publication.routes.served().any(|(carrier, _)| carrier.is_entrance()))).collect();
            let (engines, unreached) = self.engines(&machines(&carriers), state).await;
            let group = self.group(&carriers, &engines, unreached).await?;
            let earlier = earlier.into_iter().map(|(file, routes)| (file, within(&group, routes))).collect();
            match Box::pin(group.restore(&earlier, save)).await {
                Ok(states) => Ok(states),
                Err(restoring) => Err(explained(&group, SwitchError::Unrestored { failure: None, restoring }).await),
            }
        };
        let (restored, led) = (restoring.await, clusters.go_back().await);
        let restored = restored?;
        led.map_err(|restoring| PublishError::Unreturned { failure: None, restoring })?;
        let returned = changed.iter().map(|(workload, publication)| {
            let routes = restored.get(&publication.file).unwrap_or(&publication.routes).clone().returned();
            let split = publication.former.clone().unwrap_or_default();
            (workload.clone(), Publication { file: publication.file.clone(), split, former: None, routes, clusters: publication.clusters.clone().returned() })
        });
        self.renew(&returned.collect()).await.map_err(PublishError::Refused)
    }

    pub(crate) async fn settle(&self, workloads: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let unsettled = workloads.iter().filter_map(|workload| Some((workload, state.publication(workload)?))).filter(|(_, publication)| publication.former.is_some());
        let settled = unsettled.map(|(workload, publication)| (workload.clone(), publication.clone().settled())).collect::<BTreeMap<_, _>>();
        if settled.is_empty() { Ok(()) } else { self.record(&settled).await }
    }

    pub(crate) async fn record(&self, publications: &BTreeMap<Address, Publication>) -> Result<(), DeploymentError> { Ok(self.claim.record_publications(publications).await?) }

    async fn renew(&self, publications: &BTreeMap<Address, Publication>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let renewed = publications.iter().filter(|(workload, publication)| state.publication(workload) != Some(*publication));
        let renewed = renewed.map(|(workload, publication)| (workload.clone(), publication.clone())).collect::<BTreeMap<_, _>>();
        if renewed.is_empty() { Ok(()) } else { self.record(&renewed).await }
    }

    async fn switch<'routes>(
        &self,
        state: &Snapshot,
        transitions: &Transitions,
        routes: impl Fn(&Carrier, &LoadedConfiguration, &Address) -> Result<Vec<Route<'routes>>, DeploymentError>,
    ) -> Result<(), PublishError> {
        let clusters = self.clusters(state, transitions.0.values().map(|transition| &transition.clusters)).await.map_err(PublishError::Refused)?;
        let states = self.install(state, transitions, routes).await?;
        if transitions.0.values().any(Transition::moves) {
            let switching = transitions.publications(&states, Transition::switching);
            self.renew(&switching).await.map_err(PublishError::Refused)?;
            if let Err(failure) = clusters.lead().await {
                let moved = transitions.0.values().filter(|transition| transition.earlier.as_ref() != switching.get(&transition.workload)).map(|transition| transition.workload.clone());
                return Err(match Box::pin(self.go_back(&self.claim.state(), &moved.collect())).await {
                    Ok(()) => PublishError::Returned(failure),
                    Err(PublishError::Unreturned { restoring, .. }) => PublishError::Unreturned { failure: Some(Box::new(failure)), restoring },
                    Err(error) => error,
                });
            }
        }
        self.renew(&transitions.publications(&states, Transition::served)).await.map_err(|error| PublishError::Switch(SwitchError::Unsaved(unsaved(error))))
    }

    async fn install<'routes>(
        &self,
        state: &Snapshot,
        transitions: &Transitions,
        routes: impl Fn(&Carrier, &LoadedConfiguration, &Address) -> Result<Vec<Route<'routes>>, DeploymentError>,
    ) -> Result<BTreeMap<String, RouteState<Carrier>>, PublishError> {
        let is_attended = state.serving().next().is_some() || !transitions.0.values().any(Transition::needs_entrances);
        is_attended.ok_or(PublishError::Unattended)?;
        let asking = transitions.0.iter().map(|(file, transition)| (file, (transition, Self::carriers(state, &transition.workload, transition.asks_entrances()))));
        let asking = asking.filter(|(_, (_, carriers))| !carriers.is_empty()).collect::<BTreeMap<_, _>>();
        let vacant = transitions.0.keys().map(|file| (file.clone(), RouteState::Serving(BTreeMap::new())));
        if asking.is_empty() {
            return Ok(vacant.collect());
        }
        let carriers = asking.values().flat_map(|(_, carriers)| carriers).cloned().collect();
        let (engines, unreached) = self.engines(&machines(&carriers), state).await;
        let group = self.prepared(&carriers, &engines, unreached, state).await?;
        let desired = group.loaded.iter().map(|(carrier, loaded)| {
            let asked = asking.iter().filter(|(_, (_, carriers))| carriers.contains(carrier));
            let files = asked.map(|(file, (transition, _))| Ok(((*file).clone(), routes(carrier, loaded, &transition.workload)?)));
            files.collect::<Result<BTreeMap<_, _>, DeploymentError>>().map(|files| (carrier.clone(), files))
        });
        let desired = desired.collect::<Result<BTreeMap<_, _>, _>>().map_err(PublishError::Refused)?;
        let save = async |states: &BTreeMap<_, _>| self.record(&transitions.publications(states, Transition::saved)).await.map_err(unsaved);
        let earlier = asking.iter().filter_map(|(file, (transition, _))| Some(((*file).clone(), within(&group, transition.earlier.as_ref()?.routes.clone())))).collect();
        let switching = Box::pin(group.switch(|carrier| desired.get(carrier).cloned().unwrap_or_default(), &earlier, save));
        match switching.await {
            Ok(states) => Ok(vacant.chain(states).collect()),
            Err(error) => Err(explained(&group, error).await),
        }
    }

    async fn prepared<'group, 'engines>(
        &'group self,
        carriers: &BTreeSet<Carrier>,
        engines: &'engines BTreeMap<Id<{ Kind::Machine }>, Docker>,
        unreached: BTreeMap<Id<{ Kind::Machine }>, DeploymentError>,
        state: &Snapshot,
    ) -> Result<Proxies<'group, Carrier, Container<'engines>>, PublishError> {
        let group = self.group(carriers, engines, unreached).await?;
        let (loaded, silent) = group.answering(LOADS_WITHIN).await;
        if !silent.is_empty() {
            return Err(explained(&group, SwitchError::Refused(Failure::Proxies(silent))).await);
        }
        let certifying = at_each(&group, async |carrier, proxy| match carrier {
            Carrier::Entrance(_) => self.install_certificates(carrier, proxy, state).await,
            Carrier::ServiceProxy(_) => Ok(()),
        });
        certifying.await?;
        Ok(Proxies { loaded, ..group })
    }

    pub(crate) async fn install_fronts(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, carrier) = (self.claim.state(), Carrier::ServiceProxy(machine.clone()));
        let recorded = state.publications.values().filter_map(|publication| Some((publication.file.as_str(), publication.routes.routes(&carrier)?))).filter(|(_, routes)| !routes.is_empty());
        let recorded = recorded.collect_vec();
        if recorded.is_empty() {
            return Ok(());
        }
        let docker = self.engine(machine, &state).await?;
        let Some(proxy) = self.running(&carrier, &docker, &state).await? else { return Ok(()) };
        let loaded = proxy.answering(LOADS_WITHIN).await?;
        proxy.install(recorded.into_iter().filter(|(file, routes)| !loaded.serves(file, routes)), LOADS_WITHIN).await?;
        Ok(())
    }

    // --- [ROUTES]

    pub(super) fn edge<'route>(&'route self, led: LedRoute<'route>) -> Option<&'route Edge> {
        let declared = self.routed().find(|routed| routed.route.visibility == Visibility::Public && routed.hostname == *led.hostname);
        declared.map_or(led.edge, |routed| routed.route.edge.as_ref()).filter(|_| led.route.visibility == Visibility::Public)
    }

    fn carried<'split>(
        &'split self,
        state: &Snapshot,
        carrier: &Carrier,
        (workload, labelled): (&Address, &'split Labelled<'_>),
        (exposure, former): (&Exposure, &BTreeMap<&Hostname, Vec<Entry>>),
    ) -> Result<Vec<Route<'split>>, DeploymentError> {
        let place = match carrier {
            Carrier::Entrance(_) => carrier.place(),
            Carrier::ServiceProxy(machine) => {
                let front = state.fronting(workload).remove(machine).map(|port| labelled.fronted(port, &carrier.place(), workload));
                return Ok(front.transpose()?.into_iter().collect());
            }
        };
        let ingress = self.connections.environment.ingress.as_ref();
        let is_certified = ingress.is_some_and(|ingress| ingress.certificates.is_some());
        let led = labelled.versions.iter().flat_map(|(label, version)| version.routes.led().map(move |led| (label, version, LedRoute { edge: self.edge(led), ..led })));
        let reached = led.filter(|(.., led)| exposure.refusal(*led).is_none());
        let entered = reached.map(|(label, version, led)| {
            let revisions = BTreeMap::from([(label.as_str(), version.revision(&place, led.path(), led.hostname)?)]);
            Ok(led.entries(is_certified, former).map(|entry| led.http(entry.opened(ingress), revisions.clone())).collect_vec())
        });
        let entered = entered.collect::<Result<Vec<_>, DeploymentError>>()?;
        let shared = entered.into_iter().flatten().into_grouping_map_by(HttpRoute::name).reduce(|own, _, other| HttpRoute {
            response_timeout: own.response_timeout.zip(other.response_timeout).map(|(limit, longer)| limit.max(longer)),
            revisions: own.revisions.into_iter().chain(other.revisions).collect(),
            ..own
        });
        Ok(shared.into_values().map(Route::from).collect())
    }

    // --- [CONNECTIONS]

    pub(crate) async fn connections(&self, copies: &BTreeMap<String, ComputeTarget>) -> Connections {
        let (state, namespace) = (self.claim.state(), &self.connections.project.namespace);
        let (machines, clusters): (BTreeSet<_>, BTreeSet<_>) = copies.values().partition_map(|place| match place {
            ComputeTarget::Machine(machine) => Either::Left(machine.clone()),
            ComputeTarget::Cluster(_) => Either::Right(place.clone()),
        });
        let (engines, unreached) = self.engines(&machines, &state).await;
        let reached = copies.iter().filter_map(|(identity, place)| Some((identity, place, engines.get(place.try_as_machine_ref()?)?)));
        let counting = reached.map(async |(identity, place, docker)| (identity, place, docker.drain(namespace, identity, IDLE_WITHIN).await));
        let counted = stream::iter(counting).buffer_unordered(self.connections.operator.parallel.get()).collect::<Vec<_>>().await;
        let (open, failed): (Vec<_>, Vec<_>) = counted.into_iter().partition_map(|(identity, place, connections)| match connections {
            Ok(connections) => Either::Left(NonZero::new(connections.len()).map(|count| (identity.clone(), count))),
            Err(error) => Either::Right((place.clone(), [DeploymentError::from(error).at(Address::from(place))])),
        });
        let failed = grouped::<_, _, Vec<_>>(failed).into_iter().filter_map(|(place, errors)| Some((place, DeploymentError::all(errors).err()?)));
        let uncounted = clusters.into_iter().map(|cluster| (cluster.clone(), refused(&(&cluster).into(), "runs copies whose open connections Kubernetes does not count")));
        let unreached = unreached.into_iter().map(|(machine, error)| (machine.into(), error));
        let routed = state.routed(Timestamp::now());
        Connections {
            open: open.into_iter().flatten().collect(),
            routed: copies.keys().filter(|identity| routed.contains(identity.as_str())).cloned().collect(),
            unobserved: failed.chain(uncounted).chain(unreached).collect(),
        }
    }
}

pub(crate) async fn complete(run: &Run, operator: &Operator<'_>, claim: Option<&Claim>, connectivity: &Connectivity<'_>, is_asked: impl Fn(&Address) -> bool) -> Result<(), DeploymentError> {
    let (state, connections) = (run.bounded(async || operator.state().await).await?, operator.connections(connectivity.environment));
    let known = connectivity.placement.processes.iter().map(|run| Address::from(&run.process)).chain(state.published().map(|(workload, _)| workload));
    let renamed = known.filter(|workload| state.lacks_fronts(workload) || connectivity.names(workload) != state.publication(workload).map_or_default(Publication::names));
    let incomplete = renamed.chain(state.incomplete()).filter(|workload| is_asked(workload)).collect::<BTreeSet<_>>();
    let completing = stream::iter(incomplete).then(async |workload| {
        let (address, command) = (workload.operation(), format!("lead every entrance and every cluster to {workload}"));
        let work = async |claim: &Claim| {
            let unopened = configuration::unopened(connectivity, &workload);
            let refused = configuration::rule((&connections, claim, connectivity), (&workload, &unopened), configuration::open_copies).await;
            DeploymentError::all(refused.into_iter().map(|(_, error)| error))?;
            Box::pin(Entrances::new(&connections, claim).complete(&workload, connectivity)).await
        };
        let completed = match claim {
            Some(claim) => Box::pin(operator.briefly(claim, &address, command, work)).await,
            None => Box::pin(operator.claimed(run, Scope::write([&address]), command, work)).await,
        };
        completed.err().map(|error| error.at(workload.clone()))
    });
    DeploymentError::all(completing.collect::<Vec<_>>().await.into_iter().flatten())
}

pub(crate) async fn republish(run: &Run, operator: &Operator<'_>, connectivity: &Connectivity<'_>, cluster: &Id<{ Kind::Cluster }>) -> Result<(), DeploymentError> {
    let (state, connections, place) = (run.bounded(async || operator.state().await).await?, operator.connections(connectivity.environment), ComputeTarget::from(cluster.clone()));
    let led = state.published().filter(|(_, publication)| publication.backends().any(|(_, on)| *on == place)).map(|(workload, _)| workload).collect_vec();
    let renewing = stream::iter(led).then(async |workload| {
        let renewing = operator.claimed(run, Scope::write([&workload.operation()]), format!("lead every entrance to the nodes of {cluster} for {workload}"), async |claim| {
            let versions = claim.state().publication(&workload).map(|publication| (workload.clone(), publication.split.clone())).into_iter().collect::<BTreeMap<_, _>>();
            Box::pin(Entrances::new(&connections, claim).publish_recorded(&versions, connectivity)).await
        });
        Box::pin(renewing).await.err().map(|error| error.at(workload.clone()))
    });
    DeploymentError::all(renewing.collect::<Vec<_>>().await.into_iter().flatten())
}

fn machines(carriers: &BTreeSet<Carrier>) -> BTreeSet<Id<{ Kind::Machine }>> { carriers.iter().map(|carrier| carrier.machine().clone()).collect() }

fn within(group: &Proxies<'_, Carrier, Container<'_>>, routes: RouteState<Carrier>) -> RouteState<Carrier> {
    let absent = routes.served().map(|(carrier, _)| carrier).filter(|carrier| !carrier.is_entrance() && !group.members.contains_key(*carrier)).cloned().collect::<Vec<_>>();
    absent.iter().fold(routes, RouteState::without)
}

fn listener(apps: &[App], placement: &Placement, workload: &Address) -> Result<(NonZero<u16>, Protocol), DeploymentError> {
    let run = placement.processes.iter().find(|run| Address::from(&run.process) == *workload);
    let process = run.and_then(|run| Some((run.port?, apps.iter().find(|app| app.id == run.process.app)?.process(&run.process.process)?.protocol())));
    let container = placement.resources.containers.iter().find(|container| Address::from(&container.id) == *workload);
    let (port, protocol) = process.or_else(|| Some((container?.port?, api::Protocol::Http1))).ok_or_else(|| refused(workload, "listens on no port a route could lead to"))?;
    let protocol = match protocol {
        api::Protocol::Http1 => Protocol::Http1,
        api::Protocol::Http2 => Protocol::Http2,
    };
    Ok((port, protocol))
}

// --- [EVIDENCE]

pub(super) async fn at_each<'docker>(group: &Proxies<'_, Carrier, Container<'docker>>, work: impl AsyncFn(&Carrier, &Proxy<Container<'docker>>) -> Result<(), RouteError>) -> Result<(), PublishError> {
    let working = group.members.iter().map(async |(carrier, proxy)| (carrier.clone(), work(carrier, proxy).await.err()));
    let failed = join_all(working).await.into_iter().filter_map(|(carrier, failure)| Some((carrier, failure?))).collect::<BTreeMap<_, _>>();
    if failed.is_empty() { Ok(()) } else { Err(explained(group, SwitchError::Refused(Failure::Proxies(failed))).await) }
}

async fn explained(group: &Proxies<'_, Carrier, Container<'_>>, error: SwitchError<Carrier>) -> PublishError {
    let failures = match &error {
        SwitchError::Refused(Failure::Proxies(failures))
        | SwitchError::Returned { failure: Failure::Proxies(failures), .. }
        | SwitchError::Unrestored { restoring: Failure::Proxies(failures), .. } => Some(failures),
        SwitchError::Refused(Failure::Storage(_))
        | SwitchError::Returned { failure: Failure::Storage(_), .. }
        | SwitchError::Unrestored { restoring: Failure::Storage(_), .. }
        | SwitchError::Unsaved(_) => None,
    };
    let blamed = failures.into_iter().flatten().filter(|(_, failure)| is_unserving(failure));
    let seeing = blamed.map(async |(carrier, failure)| match group.members.get(carrier) {
        Some(proxy) if is_cut_off(failure) && proxy.answering(LOADS_WITHIN).await.is_ok() => None,
        Some(proxy) => Some((carrier.clone(), seen(proxy, failure).await)),
        None => Some((carrier.clone(), Unserved::Unserving(failure.to_string()))),
    });
    let carriers = join_all(seeing).await.into_iter().flatten().collect::<BTreeMap<_, _>>();
    if carriers.is_empty() { PublishError::Switch(error) } else { PublishError::Unserved { carriers, outcome: Some(error) } }
}

const fn is_cut_off(failure: &RouteError) -> bool { matches!(failure, RouteError::Host(_) | RouteError::Docker(_) | RouteError::Interrupted(_)) }

const fn is_unserving(failure: &RouteError) -> bool {
    match failure {
        RouteError::Decode(_) | RouteError::Unloaded { .. } | RouteError::Unanswered { .. } | RouteError::Host(_) | RouteError::Docker(_) | RouteError::Interrupted(_) | RouteError::LeftOut => true,
        RouteError::Path { .. }
        | RouteError::Duplicate { .. }
        | RouteError::Revision { .. }
        | RouteError::Unready(_)
        | RouteError::Encode(_)
        | RouteError::Uncertified { .. }
        | RouteError::Overlapping { .. }
        | RouteError::ResolverAbsent => false,
    }
}

pub(super) async fn seen(proxy: &Proxy<Container<'_>>, failure: &RouteError) -> Unserved {
    match proxy.host.docker.container(&proxy.host.id).await {
        Ok(Some(container)) if container.is_running() => Unserved::Unserving(Report::new(failure).to_string()),
        Ok(_) => Unserved::Unserving("its container does not run".to_owned()),
        Err(error) => Unserved::Unreached(error.into()),
    }
}

fn unsaved(error: DeploymentError) -> io::Error { io::Error::new(ErrorKind::from(error.class()), error) }
