use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeMap;
use url::Host;
use zirbana::names::Hostname;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Segment};
use zirbana::route::{Addressed, Issuance, Visibility};
use zirbana_placement::connection::shared_authority;
use zirbana_placement::dependencies::Relation;
use zirbana_reachability::paths::{Binding, Path, Port, Server, Transport, Trust, Unreachable};

use super::Connectivity;
use crate::network::ingress::{Entry, entrances};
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

impl PrivateRoutes {
    fn trusting(self, authority: &zirbana_certificates::Trust, folder: &str) -> Result<Self, DeploymentError> {
        let (bundle, directory) = (shared_authority(folder), folder.trim_end_matches('/'));
        let named = authority.directory().map_err(|error| DeploymentError::reported(FailureClass::Defect, error))?;
        let named = named.into_iter().map(|(name, certificate)| (format!("{directory}/{name}"), certificate.to_owned()));
        let variables = [("NODE_EXTRA_CA_CERTS".to_owned(), bundle.clone()), ("SSL_CERT_DIR".to_owned(), format!("{SYSTEM_AUTHORITIES}:{directory}"))];
        Ok(Self { certificates: named.chain([(bundle, authority.bundle())]).collect(), variables: variables.into(), ..self })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn private_only<'routes>(routes: impl Iterator<Item = &'routes Addressed> + Clone) -> impl Iterator<Item = &'routes Addressed> {
    let public = routes.clone().filter(|routed| routed.route.visibility == Visibility::Public).map(|routed| &routed.hostname).collect::<BTreeSet<_>>();
    routes.filter(move |routed| !public.contains(&routed.hostname) && routed.hostname.wildcard_domain().is_none())
}

impl<'run> Connectivity<'run> {
    // --- [READERS]

    pub(crate) fn read_routes(&self, program: &Address) -> impl Iterator<Item = &'run Addressed> + use<'run> {
        let links = self.placement.dependencies.links().iter().filter(|link| link.from == *program && link.relation == Relation::References);
        let stated = links.filter_map(|link| link.to.root().try_as_route_ref()).map(|hostname| self.environment.preview_routes.get(hostname).unwrap_or(hostname));
        let read = stated.collect::<BTreeSet<_>>();
        private_only(self.placement.routes.iter()).filter(move |routed| read.contains(&routed.hostname))
    }

    pub(crate) fn resolving_entrances(&self, program: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        self.read_routes(program).find(|routed| !routed.is_published()).map_or_default(|_| self.serving_entrances())
    }

    fn serving_entrances(&self) -> BTreeSet<Id<{ Kind::Machine }>> {
        let is_serving = |entrance: &Id<{ Kind::Machine }>| self.state.entrance(entrance).is_none_or(|known| known.withdrawal.is_none());
        entrances(self.placement, self.state).into_iter().filter(is_serving).collect()
    }

    // --- [CONNECTIONS]

    pub(crate) fn private_routes(&self, program: &Address, on: &ComputeTarget, authorities: &str) -> Result<PrivateRoutes, DeploymentError> {
        let read = self.read_routes(program).collect_vec();
        let Some(first) = read.first() else { return Ok(PrivateRoutes::default()) };
        let authority = self.state.trust.as_ref().filter(|_| read.iter().any(|routed| self.issuance(&routed.hostname) == Some(Issuance::Private)));
        let trust = authority.map_or(Trust::Public, |authority| Trust::Authority(authority.bundle()));

        let (callers, mut serving) = (self.callers_on(on), self.serving_entrances());
        let beside = on.try_as_machine_ref().and_then(|machine| serving.take(machine));
        let entrances = beside.map_or(serving, |own| [own].into());
        let reached = entrances.iter().map(|entrance| {
            let path = self.hosts.common_paths(&callers, &self.private_entrance(entrance, trust.clone(), Some(&first.hostname)))?.first().first().clone();
            Ok::<_, Unreachable>((Address::from(entrance).child(Segment::Ingress), path))
        });
        let (paths, apart): (BTreeMap<_, _>, Vec<_>) = reached.partition_result();
        apart.into_iter().next().filter(|_| paths.is_empty()).map_or(Ok(()), Err)?;

        let sockets = paths.values().flat_map(|path: &Path<Address>| path.endpoints.values()).filter_map(|endpoint| endpoint.socket.as_ref()?.address());
        let addresses = sockets.map(|socket| socket.ip()).collect::<BTreeSet<_>>();
        let unresolved = read.iter().filter(|routed| !routed.is_published()).cartesian_product(&addresses);
        let hosts = unresolved.map(|(routed, address)| (routed.hostname.clone(), *address)).collect();
        let routes = PrivateRoutes { hosts, paths, ..PrivateRoutes::default() };
        match authority {
            Some(authority) => routes.trusting(authority, authorities),
            None => Ok(routes),
        }
    }

    pub(super) fn private_entrance(&self, entrance: &Id<{ Kind::Machine }>, trust: Trust, hostname: Option<&Hostname>) -> Server<Address, EnvironmentAddress> {
        let hostname = hostname.map(|hostname| Host::Domain(hostname.to_string()));
        let port = Port { transport: Transport::Tls(trust), hostname, number: NonZero::new(Entry::PrivateTls.port()) };
        let bindings = iter::once(Binding::Bridge { projects: [self.own.clone()].into() }).chain(self.interfaces(entrance).iter().map(Binding::from));
        Server::listening(Some(entrance.into()), bindings, &NEBTreeMap::new(Entry::PrivateTls.into_str().to_owned(), port))
    }
}
