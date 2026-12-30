use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use url::Host;
use zirbana::environment::Environment;
use zirbana::names::Hostname;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Segment};
use zirbana::route::{Addressed, Issuance, Visibility};
use zirbana_placement::connection::shared_authority;
use zirbana_placement::dependencies::Relation;
use zirbana_placement::placement::Placement;
use zirbana_reachability::paths::{Admission, Audience, Encryption, Endpoint, Path, Route, Server, Socket, Transport, Trust};

use super::callers::CallerPath;
use super::{Connectivity, PathError};
use crate::network::certificates::issuances;
use crate::network::ingress::{Entry, entrances};
use crate::state::Snapshot;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const SYSTEM_AUTHORITIES: &str = "/etc/ssl/certs";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct PrivateRoutes {
    pub hosts: BTreeSet<(Hostname, IpAddr)>,
    pub certificates: BTreeMap<String, String>,
    pub variables: BTreeMap<String, String>,
    pub paths: BTreeMap<Address, Path<Address>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READERS]

pub(crate) fn private_only(routes: &[Addressed]) -> impl Iterator<Item = &Addressed> {
    let public = routes.iter().filter(|routed| routed.route.visibility == Visibility::Public).map(|routed| &routed.hostname).collect::<BTreeSet<_>>();
    routes.iter().filter(move |routed| !public.contains(&routed.hostname) && routed.hostname.wildcard_domain().is_none())
}

pub(crate) fn read_by<'placement>(environment: &'placement Environment, placement: &'placement Placement, program: &Address) -> impl Iterator<Item = &'placement Addressed> + use<'placement> {
    let stated = placement.dependencies.links().iter().filter(|link| link.from == *program && link.relation == Relation::References).filter_map(|link| link.to.root().try_as_route_ref());
    let read = stated.map(|hostname| environment.preview_routes.get(hostname).unwrap_or(hostname)).collect::<BTreeSet<_>>();
    private_only(&placement.routes).filter(move |routed| read.contains(&routed.hostname))
}

pub(crate) fn resolving(environment: &Environment, placement: &Placement, state: &Snapshot, program: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
    let unresolved = read_by(environment, placement, program).find(|routed| !routed.is_published());
    unresolved.map_or_default(|_| serving(placement, state))
}

fn serving(placement: &Placement, state: &Snapshot) -> BTreeSet<Id<{ Kind::Machine }>> {
    entrances(placement, state).into_iter().filter(|entrance| state.entrance(entrance).is_none_or(|known| known.withdrawal.is_none())).collect()
}

// --- [CONNECTIONS]

impl Connectivity<'_> {
    pub(crate) fn private_routes(&self, program: &Address, on: &ComputeTarget, authorities: &str) -> Result<PrivateRoutes, DeploymentError> {
        let read = read_by(self.environment, self.placement, program).collect_vec();
        let Some((first, port)) = read.first().zip(NonZero::new(Entry::PrivateTls.port())) else { return Ok(PrivateRoutes::default()) };
        let issuances = issuances(self.environment, &self.placement.routes);
        let trust = self.state.trust.as_ref().filter(|_| read.iter().any(|routed| matches!(issuances.get(&routed.hostname), Some(Issuance::Private))));
        let transport = Transport::Tls(trust.map_or(Trust::Public, |trust| Trust::Authority(trust.bundle())));

        // --- [PATHS]

        let (serving, position) = (serving(self.placement, self.state), self.position(on));
        let beside = on.try_as_machine_ref().filter(|machine| serving.contains(*machine));
        let bridged = beside.map(|_| {
            let socket = Socket { host: Host::Domain(first.hostname.to_string()), port };
            let endpoint = Endpoint { transport: transport.clone(), server_name: None, socket: Some(socket) };
            Path { route: Route::Bridge, admission: Admission::Open, endpoints: BTreeMap::from([(Entry::PrivateTls.into_str().to_owned(), endpoint)]) }
        });
        let linked = serving.iter().filter(|_| beside.is_none()).map(|entrance| {
            let path = self.common_paths(&position, &self.private_entrance(entrance, port))?.first().first().clone();
            let endpoints = path.endpoints.into_iter().map(|(name, endpoint)| (name, Endpoint { transport: transport.clone(), ..endpoint })).collect();
            Ok::<_, PathError>((entrance_address(entrance), Path { endpoints, ..path }))
        });
        let (linked, apart): (BTreeMap<_, _>, Vec<_>) = linked.partition_result();
        apart.into_iter().next().filter(|_| linked.is_empty()).map_or(Ok(()), Err)?;

        // --- [NAMES]

        let sockets = linked.values().flat_map(|path| path.endpoints.values()).filter_map(|endpoint| endpoint.socket.as_ref()?.address());
        let addresses = sockets.map(|socket| socket.ip()).collect::<BTreeSet<_>>();
        let unresolved = read.iter().filter(|routed| !routed.is_published()).cartesian_product(&addresses);
        let hosts = unresolved.map(|(routed, address)| (routed.hostname.clone(), *address)).collect();

        // --- [AUTHORITIES]

        let (directory, bundle) = (authorities.rsplit_once('/').map_or(authorities, |(directory, _)| directory), shared_authority(authorities));
        let named = trust.map(zirbana_certificates::Trust::directory).transpose().map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))?;
        let named = named.into_iter().flatten().map(|(name, certificate)| (format!("{directory}/{name}"), certificate.to_owned()));
        let variables = trust.map(|_| [("NODE_EXTRA_CA_CERTS", bundle.clone()), ("SSL_CERT_DIR", format!("{SYSTEM_AUTHORITIES}:{directory}"))]);
        Ok(PrivateRoutes {
            hosts,
            certificates: named.chain(trust.map(|trust| (bundle, trust.bundle()))).collect(),
            variables: variables.into_iter().flatten().map(|(name, value)| (name.to_owned(), value)).collect(),
            paths: beside.map(entrance_address).zip(bridged).into_iter().chain(linked).collect(),
        })
    }

    pub(super) fn entrance_paths(&self) -> impl Iterator<Item = CallerPath> {
        let programs = self.placement.dependencies.links().iter().map(|link| &link.from).collect::<BTreeSet<_>>();
        let read = programs.into_iter().flat_map(move |program| {
            let places = self.declared_targets(program).into_iter().collect_vec();
            let routes = read_by(self.environment, self.placement, program).map(|routed| Address::from(Segment::Route(routed.hostname.clone()))).collect::<BTreeSet<_>>();
            routes.into_iter().cartesian_product(places).map(move |(route, place)| (program, place, route))
        });
        let crossing = read.cartesian_product(&self.placement.entrances).filter(|((_, place, _), entrance)| place.try_as_machine_ref() != Some(*entrance));
        let port = NonZero::new(Entry::PrivateTls.port());
        let answering = crossing.filter_map(move |(read, entrance)| Some((read, self.private_entrance(entrance, port?))));
        answering.flat_map(move |((program, place, route), entrance)| self.paths_from((program, &place), (&route, &entrance), Encryption::Tls))
    }

    pub(super) fn private_entrance(&self, entrance: &Id<{ Kind::Machine }>, port: NonZero<u16>) -> Server<Address, EnvironmentAddress> {
        self.reachable(entrance, Entry::PrivateTls.into_str(), port, Audience::Callers)
    }
}

fn entrance_address(entrance: &Id<{ Kind::Machine }>) -> Address { Address::from(entrance).child(Segment::Ingress) }
