use core::net::IpAddr;
use core::time::Duration;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::future::{OptionFuture, join, join_all};
use itertools::{Either, Itertools};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zirbana::cluster::Cluster;
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::{Addressed, Ingress, Visibility};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::program;
use zirbana_kubernetes::routes::{self, Listener, Route, RouteObstacle, Share};
use zirbana_kubernetes::services::{self, Origin, StableService};
use zirbana_kubernetes::traffic::Traffic;
use zirbana_reverse_proxy::traefik::{Change, Endpoint, Protocol};

use super::publications::{Split, Version};
use super::{Entrances, LOADS_WITHIN, LedRoute, dns};
use crate::DeploymentError;
use crate::clusters::version_id;
use crate::errors::refused;
use crate::machines::connections::Connections;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::names::{Names, listener};
use crate::state::Snapshot;
use crate::state::work::routes::{Entrance, Exposure, Publication};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) type Changes = BTreeMap<Id<{ Kind::Cluster }>, Change<Traffic>>;

pub(super) struct Clusters(BTreeMap<Id<{ Kind::Cluster }>, (Namespace, Change<Traffic>)>);

impl Clusters {
    pub(super) async fn lead(&self) -> Result<(), DeploymentError> { self.publish(|change| (&change.previous, &change.next)).await }

    pub(super) async fn go_back(&self) -> Result<(), DeploymentError> { self.publish(|change| (&change.next, &change.previous)).await }

    async fn publish(&self, sides: impl Fn(&Change<Traffic>) -> (&Traffic, &Traffic)) -> Result<(), DeploymentError> {
        let deadline = Instant::now() + LOADS_WITHIN;
        let publishing = self.0.iter().map(async |(cluster, (namespace, change))| {
            let (former, next) = sides(change);
            namespace.publish(former, next, deadline).await.map_err(|error| DeploymentError::from(error).at(Address::from(cluster)))
        });
        DeploymentError::collected(join_all(publishing).await).map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [GATEWAYS]

impl Snapshot {
    fn gateway(&self, cluster: &Id<{ Kind::Cluster }>) -> Option<&Entrance> { self.entrances.get(&Address::from(cluster).child(Segment::Ingress)) }

    pub(super) fn answering_gateways(&self, ingress: Option<&Ingress>, (host, visibility): (&Hostname, Visibility)) -> (BTreeSet<IpAddr>, BTreeSet<String>) {
        let name: &str = host.as_ref();
        let routed = self.publications.values().filter(|publication| visibility == Visibility::Public && publication.answers(host, visibility)).collect_vec();
        let leads =
            |publication: &Publication, cluster: &Id<{ Kind::Cluster }>| publication.clusters.routes(cluster).is_some_and(|traffic| traffic.routes.values().any(|route| route.hostname == name));
        let declared = ingress.into_iter().flat_map(Ingress::gateways).map(|gateway| &gateway.cluster).collect::<BTreeSet<_>>();
        let answering = declared.into_iter().filter(|&cluster| !routed.is_empty() && routed.iter().all(|publication| leads(publication, cluster))).filter_map(|cluster| self.gateway(cluster));
        let (addresses, hostnames): (Vec<_>, Vec<_>) = answering.map(|entrance| (&entrance.exposure.public, &entrance.hostnames)).unzip();
        (addresses.into_iter().flatten().copied().collect(), hostnames.into_iter().flatten().cloned().collect())
    }

    pub(crate) fn leads_to_gateway(&self, cluster: &Id<{ Kind::Cluster }>) -> bool { self.gateway(cluster).is_some_and(|entrance| self.names_lead_to(&entrance.exposure.public, &entrance.hostnames)) }
}

impl Entrances<'_> {
    async fn read_gateways(&self, cluster: &Id<{ Kind::Cluster }>, listeners: &BTreeSet<Listener>) -> Result<BTreeSet<Listener>, DeploymentError> {
        if listeners.is_empty() {
            return Ok(BTreeSet::new());
        }
        let is_declared = |Listener { gateway, name, .. }: &Listener| {
            let mut declared = self.connections.environment.ingress.iter().flat_map(Ingress::gateways);
            declared.any(|declared| declared.cluster == *cluster && declared.name.to_string() == *gateway && declared.listener.to_string() == *name)
        };
        let state = self.claim.state();
        let namespace = self.connections.namespace_on(cluster, &state, Some(self.claim)).await?;
        let reading = listeners.iter().map(async |listener| match namespace.listener(listener).await {
            Ok(status) => Ok(Some((listener.clone(), status.addresses))),
            Err(failure) if failure.kind() == ErrorKind::PermissionDenied => Ok(Some((listener.clone(), Vec::new()))),
            Err(failure) if failure.kind() == ErrorKind::NotFound && !is_declared(listener) => Ok(None),
            Err(failure) => Err(DeploymentError::from(failure)),
        });
        let (present, reported): (BTreeSet<_>, Vec<_>) = DeploymentError::collected(join_all(reading).await)?.into_iter().flatten().unzip();
        let (public, hostnames) = reported.into_iter().flatten().partition_map(|address| match address {
            routes::Address::Ip(address) => Either::Left(address),
            routes::Address::Hostname(hostname) => Either::Right(hostname),
        });
        let entrance = Entrance { exposure: Exposure { public, ..Exposure::default() }, hostnames, ..Entrance::default() };
        if state.gateway(cluster) == Some(&entrance) {
            return Ok(present);
        }
        let address = Address::from(cluster).child(Segment::Ingress);
        let operation = address.operation();
        let recording = self.operating(&operation, async |claim| {
            let recording = claim.update(|state| {
                state.entrances.insert(address.clone(), entrance);
                Ok::<_, DeploymentError>(())
            });
            recording.await
        });
        recording.await.map(|()| present)
    }

    // --- [TRAFFIC]

    pub(super) async fn clusters(&self, state: &Snapshot, changes: impl IntoIterator<Item = &Changes>) -> Result<Clusters, DeploymentError> {
        let changes = changes.into_iter().flatten().filter(|(_, change)| change.previous != change.next).map(|(cluster, change)| (cluster, [change.clone()]));
        let connecting = grouped::<_, _, Vec<_>>(changes).into_iter().map(async |(cluster, changes)| {
            let namespace = self.connections.namespace_on(cluster, state, Some(self.claim)).await.map_err(|error| error.at(Address::from(cluster)))?;
            let (previous, next): (Vec<_>, Vec<_>) = changes.into_iter().map(|Change { previous, next }| (previous, next)).unzip();
            Ok::<_, DeploymentError>((cluster.clone(), (namespace, Change { previous: previous.into_iter().collect(), next: next.into_iter().collect() })))
        });
        Ok(Clusters(DeploymentError::collected(join_all(connecting).await)?.into_iter().collect()))
    }

    pub(super) async fn traffic(&self, state: &Snapshot, (workload, split): (&Address, &Split), connectivity: &Connectivity<'_>) -> Result<Changes, DeploymentError> {
        let (names, recorded) = (connectivity.names(workload), state.publication(workload).map_or_default(|publication| publication.clusters.served().collect::<BTreeMap<_, _>>()));
        let leaving = dns::former(self.routed(), state);
        let concerned = iter::chain(names.keys(), recorded.keys().copied()).collect::<BTreeSet<_>>();
        let building = concerned.into_iter().map(async |cluster| {
            let previous = recorded.get(cluster).map_or_default(|traffic| (*traffic).clone());
            let next = match names.get(cluster) {
                Some(names) => self.lead_to((state, &leaving), (workload, cluster), names, split, &previous).await.map_err(|error| error.at(Address::from(cluster)))?,
                None => Traffic::default(),
            };
            Ok::<_, DeploymentError>((cluster.clone(), Change { previous, next }))
        });
        Ok(DeploymentError::collected(join_all(building).await)?.into_iter().filter(|(_, change)| !(change.previous.is_empty() && change.next.is_empty())).collect())
    }

    async fn lead_to(
        &self,
        (state, leaving): (&Snapshot, &BTreeSet<&Hostname>),
        (workload, cluster): (&Address, &Id<{ Kind::Cluster }>),
        Names { listeners, created, adopted }: &Names,
        split: &Split,
        previous: &Traffic,
    ) -> Result<Traffic, DeploymentError> {
        let listeners = self.read_gateways(cluster, listeners).await?;
        let place = ComputeTarget::from(cluster.clone());
        let shares = split.iter().map(|(revision, version)| Ok((*revision, share(version, &place)?.map(|share| (version_id(revision.id), share)))));
        let shares = shares.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;

        let led = split.iter().flat_map(|(revision, version)| version.routes.led().map(move |led| (revision, LedRoute { edge: self.edge(led), ..led })));
        let direct = led.filter(|(_, led)| led.route.visibility == Visibility::Public && (led.edge.is_none() || leaving.contains(led.hostname)));
        let entered = direct.cartesian_product(&listeners).map(|((revision, led), listener)| {
            let split = shares.get(revision).into_iter().flatten().cloned().collect::<BTreeMap<_, _>>();
            (name(workload, listener, led), (listener, led, led.route.timeout.map(Duration::from), split))
        });
        let joined = entered
            .into_grouping_map()
            .reduce(|(listener, led, timeout, split), _, (.., other, others)| (listener, led, timeout.zip(other).map(|(limit, longer)| limit.max(longer)), split.into_iter().chain(others).collect()));
        let routes = joined.into_iter().map(|(name, (listener, led, timeout, split))| {
            let timeout = timeout.map(routes::Duration::try_from).transpose().map_err(|reason| refused(workload, format!("has a `timeout` at {} that no gateway takes: {reason}", led.hostname)))?;
            let route = Route { listener: listener.clone(), hostname: led.hostname.to_string(), path: led.path().unwrap_or("/").to_owned(), timeout, split: routes::Split(split) };
            Ok((name, route))
        });
        let routes = routes.collect::<Result<_, DeploymentError>>()?;

        let shares = routes::Split(shares.into_values().flatten().collect());
        let service = |name: &String, origin: Origin| {
            let former = previous.services.get(name).map(|service| &service.backend);
            (name.clone(), StableService { origin, backend: shares.leading(former).cloned().unwrap_or(services::Backend::NOBODY) })
        };
        let adopting = adopted.iter().map(async |name| match previous.services.get(name).map(|service| &service.origin) {
            Some(origin @ Origin::Adopted(_)) => Ok::<_, DeploymentError>(service(name, origin.clone())),
            Some(Origin::Created { .. }) | None => {
                let namespace = self.connections.namespace_on(cluster, state, Some(self.claim)).await?;
                Ok(service(name, Origin::Adopted(namespace.adoption(name).await?)))
            }
        });
        let adopted = DeploymentError::collected(join_all(adopting).await)?;
        let created = created.iter().map(|(name, port)| service(name, Origin::Created { port: *port }));
        Ok(Traffic { routes, services: created.chain(adopted).collect() })
    }
}

fn share(version: &Version, place: &ComputeTarget) -> Result<Option<Share>, DeploymentError> {
    let within = version.backends.iter().find(|backend| backend.on == *place);
    let backends = within.map_or(version.backends.as_slice(), slice::from_ref);
    let endpoints = backends.iter().map(|backend| backend.endpoints.get(place).ok_or_else(|| refused(&place.into(), format!("has no way to {}, where a copy runs that it asks for", backend.on))));
    let endpoints = endpoints.collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect_vec();
    let named = endpoints.iter().find_map(|endpoint| match endpoint {
        Endpoint::Name { host, port } => Some(services::Backend::Service { name: host.clone(), port: *port }),
        Endpoint::Socket(_) => None,
    });
    let sockets = endpoints.iter().filter_map(|endpoint| if let Endpoint::Socket(socket) = endpoint { Some(*socket) } else { None }).collect();
    Ok(backends.first().map(|backend| {
        let protocol = match backend.protocol {
            Protocol::Http1 => program::Protocol::Http1,
            Protocol::Http2 => program::Protocol::Http2,
        };
        Share { weight: version.weight, backend: named.unwrap_or(services::Backend::External { sockets, protocol }) }
    }))
}

pub(crate) async fn propose(connections: &Connections<'_>, cluster: &Cluster, state: &Snapshot) -> Result<(), DeploymentError> {
    let (routed, _) = connections.environment.addressed_routes(&connections.operator.document.apps);
    let gateways = connections.environment.ingress.iter().flat_map(Ingress::gateways).filter(|gateway| gateway.cluster == cluster.id);
    let listeners = gateways.map(|gateway| listener(connections.project, cluster, gateway)).collect_vec();
    let direct = routed.iter().map(|(_, routed)| routed).filter(|routed| routed.route.visibility == Visibility::Public && routed.route.edge.is_none()).collect_vec();
    let led = direct.iter().filter_map(|routed| Some((routed.route.target.declared()?, LedRoute::from(*routed))));
    let routes = led.cartesian_product(&listeners).map(|((workload, led), listener)| {
        let route = Route { listener: listener.clone(), hostname: led.hostname.to_string(), path: led.path().unwrap_or("/").to_owned(), timeout: None, split: routes::Split::default() };
        (name(workload, listener, led), route)
    });
    let routes = routes.collect::<BTreeMap<_, _>>();
    if routes.is_empty() {
        return Ok(());
    }
    let namespace = connections.namespace_on(&cluster.id, state, None).await?;
    let (refusals, statuses) = join(namespace.propose_routes(&routes), join_all(listeners.iter().map(|listener| namespace.listener(listener)))).await;
    let refusals = refusals?;
    let mut reported = statuses.into_iter().filter_map(Result::ok).flat_map(|status| status.addresses);
    let reported = reported.find_map(|address| match address {
        routes::Address::Hostname(hostname) => Some(hostname),
        routes::Address::Ip(_) => None,
    });
    let unnamed = OptionFuture::from(reported.map(|reported| unnamed(connections, &direct, reported))).await.unwrap_or_default();
    let known = refusals.iter().filter(|refusal| !matches!(refusal.obstacle, RouteObstacle::Refused(_))).filter_map(|refusal| Some((routes.get(&refusal.route)?, &refusal.obstacle)));
    let reasons = known.map(|(Route { listener, hostname, path, .. }, obstacle)| refused(&Address::from(&cluster.id), format!("cannot answer at {hostname}{path} by {listener}: {obstacle}")));
    DeploymentError::all(reasons.chain(unnamed))
}

async fn unnamed(connections: &Connections<'_>, direct: &[&Addressed], reported: String) -> Vec<DeploymentError> {
    let has_others = connections.environment.ingress.as_ref().is_some_and(|ingress| ingress.entrances.iter().nth(1).is_some());
    let managed = direct.iter().filter(|routed| !matches!(routed.zone, DnsZone::External { .. })).unique_by(|routed| &routed.hostname);
    let asked = managed.map(async |Addressed { hostname, zone, .. }| {
        let is_apex = hostname.to_string() == zone.id().domain().to_string();
        let flattens = if is_apex && !has_others { connections.operator.supplier_accounts().await?.zone_client(zone).await?.capabilities().flattens_cnames } else { true };
        let reason = match (has_others, flattens) {
            (true, _) => "DNS holds one such name or addresses, and other entrances answer as well. Leave one of the two out of `ingress`",
            (false, false) =>
                "DNS allows no `CNAME` at the top of a zone, and its provider does not flatten one. Give the route a `subdomain`, or serve the zone at a provider that does, such as Cloudflare",
            (false, true) => return Ok(()),
        };
        Err(refused(&Segment::Route(hostname.clone()).into(), format!("leads to {reported}, the name a gateway reports. {reason}")))
    });
    join_all(asked).await.into_iter().filter_map(Result::err).collect()
}

fn name(workload: &Address, listener: &Listener, led: LedRoute<'_>) -> String {
    let digest = hex::encode(Sha256::digest(format!("{workload} {listener} {}{}", led.hostname, led.path().unwrap_or("/"))));
    format!("route-{digest:.12}")
}
