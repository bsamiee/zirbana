use core::num::NonZero;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::future::{OptionFuture, join, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zirbana::cluster::Cluster;
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::{Addressed, Ingress, Visibility};
use zirbana_dns::records::RecordSet;
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::program;
use zirbana_kubernetes::routes::{self, Listener, Route, RouteObstacle, Share};
use zirbana_kubernetes::services::{self, Origin, StableService};
use zirbana_kubernetes::traffic::Traffic;
use zirbana_reverse_proxy::traefik::{Endpoint, Protocol, RouteState};
use zirbana_state::records::Revision;

use super::publications::{Backend, SharedRoute, proposed};
use super::{Entrances, LOADS_WITHIN, LedRoute, dns};
use crate::DeploymentError;
use crate::clusters::version_id;
use crate::errors::refused;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::names::{Names, listener};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::routes::{Entrance, Exposure, Version};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Clusters(Vec<(Id<{ Kind::Cluster }>, Namespace, [Traffic; 2])>);

impl Clusters {
    pub(super) async fn publish(&self) -> Result<(), DeploymentError> {
        let deadline = Instant::now() + LOADS_WITHIN;
        let publishing = self.0.iter().map(async |(cluster, namespace, [former, next])| namespace.publish(former, next, deadline).await.map_err(|error| DeploymentError::from(error).at(cluster)));
        DeploymentError::collected(join_all(publishing).await).map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [GATEWAYS]

impl Snapshot {
    fn gateway(&self, cluster: &Id<{ Kind::Cluster }>) -> Option<&Entrance> { self.entrances.get(&Address::from(cluster).child(Segment::Ingress)) }

    pub(super) fn answering_gateways(&self, ingress: Option<&Ingress>, host: &Hostname, visibility: Visibility) -> impl Iterator<Item = &Entrance> {
        let name: &str = host.as_ref();
        let routed = self.publications.values().filter(|publication| visibility == Visibility::Public && publication.answers(host, visibility)).map(|publication| {
            let leads = publication.clusters.serving.iter().filter(|(_, traffic)| traffic.routes.values().any(|route| route.hostname == name));
            leads.map(|(cluster, _)| cluster).collect::<BTreeSet<_>>()
        });
        let leading = routed.reduce(|leading, others| &leading & &others).unwrap_or_default();
        let declared = ingress.into_iter().flat_map(Ingress::gateways).map(|gateway| &gateway.cluster).collect::<BTreeSet<_>>();
        leading.into_iter().filter(move |cluster| declared.contains(cluster)).filter_map(|cluster| self.gateway(cluster))
    }

    pub(crate) fn leads_to_gateway(&self, cluster: &Id<{ Kind::Cluster }>) -> bool {
        let Some(Entrance { exposure: Exposure { public, .. }, hostnames, .. }) = self.gateway(cluster) else { return false };
        let leads = |records: &RecordSet| records.ips().any(|address| public.contains(&address)) || records.zone_values().any(|value| hostnames.contains(value.trim_end_matches('.')));
        let now = Timestamp::now();
        let resolved = self.announced_records().map(|(_, known)| &known.publication);
        resolved.flat_map(|publication| iter::chain(&publication.records, publication.cached.iter().filter(|cached| cached.until > now).map(|cached| &cached.records))).any(leads)
    }
}

impl Entrances<'_> {
    async fn read_gateways(&self, cluster: &Id<{ Kind::Cluster }>, listeners: &BTreeSet<Listener>) -> Result<BTreeSet<Listener>, DeploymentError> {
        if listeners.is_empty() {
            return Ok(BTreeSet::new());
        }
        let is_declared = |Listener { gateway, name, .. }: &Listener| {
            let mut declared = self.environment.ingress.iter().flat_map(Ingress::gateways);
            declared.any(|declared| declared.cluster == *cluster && declared.name.to_string() == *gateway && declared.listener.to_string() == *name)
        };
        let state = self.state();
        let namespace = self.namespace(cluster).await?;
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
        let recording = self.beside([address.operation()], async |claimed| {
            let recording = claimed.claim.update(|state| {
                state.entrances.insert(address.clone(), entrance);
                Ok::<_, DeploymentError>(())
            });
            recording.await
        });
        recording.await.map(|()| present)
    }

    // --- [TRAFFIC]

    pub(super) async fn clusters(&self, moves: impl IntoIterator<Item = (Id<{ Kind::Cluster }>, (Traffic, Traffic))>) -> Result<Clusters, DeploymentError> {
        let moves = grouped::<_, _, Vec<_>>(moves.into_iter().map(|(cluster, sides)| (cluster, [sides])));
        let connecting = moves.into_iter().map(async |(cluster, sides)| {
            let namespace = self.namespace(&cluster).await.map_err(|error| error.at(&cluster))?;
            let (former, next): (Vec<_>, Vec<_>) = sides.into_iter().unzip();
            Ok((cluster, namespace, [Traffic::from_iter(former), Traffic::from_iter(next)]))
        });
        DeploymentError::collected(join_all(connecting).await).map(Clusters)
    }

    pub(super) async fn traffic(
        &self,
        workload: &Address,
        versions: &BTreeMap<Revision, Version>,
        backends: &BTreeMap<String, Backend>,
        connectivity: &Connectivity<'_>,
    ) -> Result<RouteState<Id<{ Kind::Cluster }>, Traffic>, DeploymentError> {
        let (names, state) = (connectivity.names(workload), self.state());
        let recorded = state.publication(workload).map_or_default(|publication| publication.clusters.serving.clone());
        let concerned = iter::chain(names.keys(), recorded.keys()).collect::<BTreeSet<_>>();
        let building = concerned.into_iter().map(async |cluster| {
            let previous = recorded.get(cluster).cloned().unwrap_or_default();
            let next = match names.get(cluster) {
                Some(names) => self.lead_to(cluster, names, workload, versions, backends, &previous).await.map_err(|error| error.at(cluster))?,
                None => Traffic::default(),
            };
            Ok((!(previous.is_empty() && next.is_empty())).then(|| (cluster.clone(), [previous, next])))
        });
        Ok(proposed(DeploymentError::collected(join_all(building).await)?.into_iter().flatten()))
    }

    async fn lead_to(
        &self,
        cluster: &Id<{ Kind::Cluster }>,
        Names { listeners, created, adopted }: &Names,
        workload: &Address,
        versions: &BTreeMap<Revision, Version>,
        backends: &BTreeMap<String, Backend>,
        previous: &Traffic,
    ) -> Result<Traffic, DeploymentError> {
        let (listeners, leaving) = (self.read_gateways(cluster, listeners).await?, dns::former(self.routed(), &self.state()));
        let place = ComputeTarget::from(cluster.clone());
        let shares = versions.iter().map(|(revision, version)| {
            let backends = version.backends.keys().filter_map(|identity| backends.get(identity)).collect_vec();
            Ok((*revision, share(version.weight, &backends, &place)?.map(|share| (version_id(revision.id), share))))
        });
        let shares = shares.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;

        let direct = self.shared(versions).filter(|SharedRoute { led, .. }| led.route.visibility == Visibility::Public && (led.edge.is_none() || leaving.contains(led.hostname)));
        let routes = direct.cartesian_product(&listeners).map(|(SharedRoute { led, timeout, versions }, listener)| {
            let timeout = timeout.map(routes::Duration::try_from).transpose().map_err(|reason| refused(workload, format!("has a `timeout` at {} that no gateway takes: {reason}", led.hostname)))?;
            let split = versions.keys().filter_map(|revision| shares.get(revision)?.clone()).collect();
            Ok(route(workload, listener, led, timeout, routes::Split(split)))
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
                let namespace = self.namespace(cluster).await?;
                Ok(service(name, Origin::Adopted(namespace.adoption(name).await?)))
            }
        });
        let adopted = DeploymentError::collected(join_all(adopting).await)?;
        let created = created.iter().map(|(name, port)| service(name, Origin::Created { port: *port }));
        Ok(Traffic { routes, services: created.chain(adopted).collect() })
    }
}

fn share(weight: NonZero<u32>, backends: &[&Backend], place: &ComputeTarget) -> Result<Option<Share>, DeploymentError> {
    let within = backends.iter().find(|backend| backend.on == *place);
    let backends = within.map_or(backends, slice::from_ref);
    let endpoints = backends.iter().map(|backend| backend.endpoints.get(place).ok_or_else(|| refused(&place.into(), format!("has no way to {}, where a copy runs that it asks for", backend.on))));
    let (sockets, named): (_, Vec<_>) = endpoints.collect::<Result<Vec<_>, _>>()?.into_iter().flatten().partition_map(|endpoint| match endpoint {
        Endpoint::Socket(socket) => Either::Left(*socket),
        Endpoint::Name { host, port } => Either::Right(services::Backend::Service { name: host.clone(), port: *port }),
    });
    Ok(backends.first().map(|backend| {
        let protocol = match backend.protocol {
            Protocol::Http1 => program::Protocol::Http1,
            Protocol::Http2 => program::Protocol::Http2,
        };
        Share { weight, backend: named.into_iter().next().unwrap_or(services::Backend::External { sockets, protocol }) }
    }))
}

impl Operator<'_> {
    pub(crate) async fn propose_routes(&self, cluster: &Cluster, state: &Snapshot) -> Result<(), DeploymentError> {
        let (routed, _) = self.addressed_routes();
        let gateways = self.environment.ingress.iter().flat_map(Ingress::gateways).filter(|gateway| gateway.cluster == cluster.id);
        let listeners = gateways.map(|gateway| listener(&self.project, cluster, gateway)).collect_vec();
        let direct = routed.iter().map(|(_, routed)| routed).filter(|routed| routed.route.visibility == Visibility::Public && routed.route.edge.is_none()).collect_vec();
        let led = direct.iter().filter_map(|routed| Some((routed.route.target.declared()?, LedRoute::from(*routed))));
        let routes = led.cartesian_product(&listeners).map(|((workload, led), listener)| route(workload, listener, led, None, routes::Split::default())).collect::<BTreeMap<_, _>>();
        if routes.is_empty() {
            return Ok(());
        }
        let namespace = self.namespace(&cluster.id, state).await?;
        let (refusals, statuses) = join(namespace.propose_routes(&routes), join_all(listeners.iter().map(|listener| namespace.listener(listener)))).await;
        let refusals = refusals?;
        let mut reported = statuses.into_iter().filter_map(Result::ok).flat_map(|status| status.addresses);
        let reported = reported.find_map(|address| match address {
            routes::Address::Hostname(hostname) => Some(hostname),
            routes::Address::Ip(_) => None,
        });
        let unnamed = OptionFuture::from(reported.map(|reported| self.unnamed(&direct, reported))).await.unwrap_or_default();
        let known = refusals.iter().filter(|refusal| !matches!(refusal.obstacle, RouteObstacle::Refused(_))).filter_map(|refusal| Some((routes.get(&refusal.route)?, &refusal.obstacle)));
        let reasons = known.map(|(Route { listener, hostname, path, .. }, obstacle)| refused(&Address::from(&cluster.id), format!("cannot answer at {hostname}{path} by {listener}: {obstacle}")));
        DeploymentError::all(reasons.chain(unnamed))
    }

    async fn unnamed(&self, direct: &[&Addressed], reported: String) -> Vec<DeploymentError> {
        let has_others = self.environment.ingress.as_ref().is_some_and(|ingress| ingress.entrances.iter().nth(1).is_some());
        let managed = direct.iter().filter(|routed| !matches!(routed.zone, DnsZone::External { .. })).unique_by(|routed| &routed.hostname);
        let asked = managed.map(async |Addressed { hostname, zone, .. }| {
            let is_apex = hostname.to_string() == zone.id().domain().to_string();
            let flattens = if is_apex && !has_others { self.accounts.zone_client(zone).await?.capabilities().flattens_cnames } else { true };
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
}

fn route(workload: &Address, listener: &Listener, led: LedRoute<'_>, timeout: Option<routes::Duration>, split: routes::Split) -> (String, Route) {
    let route = Route { listener: listener.clone(), hostname: led.hostname.to_string(), path: led.path().unwrap_or("/").to_owned(), timeout, split };
    let digest = hex::encode(Sha256::digest(format!("{workload} {listener} {}{}", route.hostname, route.path)));
    (format!("route-{digest:.12}"), route)
}
