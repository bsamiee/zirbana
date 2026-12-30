use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use zirbana::cluster::Cluster;
use zirbana::hosting::Workload;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::route::{Gateway, Ingress, Visibility};
use zirbana_docker::Project;
use zirbana_firewall::{Published, Source};
use zirbana_kubernetes::routes::Listener;
use zirbana_kubernetes::services::Origin;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_reachability::paths::Namespace;

use super::Connectivity;
use crate::DeploymentError;
use crate::clusters::{namespace_name, service_name};
use crate::errors::refused;
use crate::state::work::routes::Publication;

// --- [VALUES] --------------------------------------------------------------------------

const BRIDGES: &str = "br-*";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Names {
    pub listeners: BTreeSet<Listener>,
    pub created: BTreeMap<String, NonZero<u16>>,
    pub adopted: BTreeSet<String>,
}

impl From<&Traffic> for Names {
    fn from(Traffic { routes, services }: &Traffic) -> Self {
        let (created, adopted) = services.iter().partition_map(|(name, service)| match &service.origin {
            Origin::Created { port } => Either::Left((name.clone(), *port)),
            Origin::Adopted(_) => Either::Right(name.clone()),
        });
        Self { listeners: routes.values().map(|route| route.listener.clone()).collect(), created, adopted }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connectivity<'_> {
    pub(crate) fn names(&self, workload: &Address) -> BTreeMap<Id<{ Kind::Cluster }>, Names> {
        let clusters = |targets: BTreeSet<ComputeTarget>| targets.into_iter().filter_map(ComputeTarget::try_as_cluster).collect::<BTreeSet<_>>();
        let run = self.placement.processes.iter().find(|run| Address::from(&run.process) == *workload);
        let named = run.and_then(|run| Some((service_name(&run.process), run.port?)));
        let calling = clusters(self.placement.dependencies.calls().filter(|(called, _)| *called == workload).flat_map(|(_, caller)| self.targets(caller)).collect());
        let running = clusters(self.declared_targets(workload));
        let service = run.and_then(|run| self.environment.rule(&Workload::from(&run.process))?.service.as_ref());
        let is_open = self.placement.routes_to(workload).any(|routed| routed.route.visibility == Visibility::Public && routed.route.edge.is_none());
        let gateways = self.environment.ingress.iter().flat_map(Ingress::gateways).filter(|_| is_open).collect_vec();
        let known = self.state.publication(workload).map_or_default(Publication::names);
        let leaving = |cluster: &Id<{ Kind::Cluster }>| known.get(cluster).filter(|_| self.state.leads_to_gateway(cluster)).into_iter().flat_map(|names| names.listeners.iter().cloned()).collect_vec();
        let concerned = calling.iter().chain(&running).chain(gateways.iter().map(|gateway| &gateway.cluster)).chain(known.keys()).cloned().collect::<BTreeSet<_>>();
        let names = concerned.into_iter().map(|cluster| {
            let names = Names {
                listeners: gateways
                    .iter()
                    .filter(|gateway| gateway.cluster == cluster)
                    .filter_map(|gateway| Some(listener(self.project, self.cluster(&cluster)?, gateway)))
                    .chain(leaving(&cluster))
                    .collect(),
                created: named.iter().filter(|_| calling.contains(&cluster)).cloned().collect(),
                adopted: service.iter().filter(|_| running.contains(&cluster)).map(ToString::to_string).collect(),
            };
            (cluster, names)
        });
        names.filter(|(_, names)| *names != Names::default()).collect()
    }

    pub(crate) fn places(&self, workload: &Address) -> BTreeSet<ComputeTarget> {
        let entrances = self.entrances(workload).into_iter().map(ComputeTarget::from);
        let proxies = self.state.fronting(workload).into_keys().map(ComputeTarget::from);
        entrances.chain(proxies).chain(self.names(workload).into_keys().map(ComputeTarget::from)).collect()
    }

    pub(crate) fn node_ports(&self, process: &Address, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Published> {
        let everywhere = [IpNet::V4(Ipv4Net::default()), IpNet::V6(Ipv6Net::default())];
        let host = Address::from(machine);
        let is_beside = |callers: Vec<NEVec<(Address, Namespace)>>| callers.iter().flatten().any(|(on, namespace)| *on == host && matches!(namespace, Namespace::Container));
        let called = self.placement.dependencies.calls().filter(|(_, caller)| *caller == process).map(|(called, _)| called).filter(|_| is_beside(self.positions(process)));
        let dialed = iter::once(process).filter(|process| is_beside(self.callers(process))).chain(called);
        let members = dialed.filter_map(|process| self.state.replicas.get(process)).flat_map(|replicas| replicas.members.values());
        let ports = members.filter(|member| member.on.try_as_cluster_ref().is_some() && self.machines(&member.on).contains(&machine)).flat_map(|member| member.ports.values().copied());
        let bridged = |(port, range): (NonZero<u16>, IpNet)| Published { address: range.addr(), port, sources: BTreeSet::from([Source { range, interface: Some(BRIDGES.to_owned()) }]) };
        ports.cartesian_product(everywhere).map(bridged).collect()
    }

    pub(crate) fn apart(&self) -> Vec<DeploymentError> {
        let is_cluster = |target: &ComputeTarget| target.try_as_cluster_ref().is_some();
        let apart = self.placement.processes.iter().flat_map(|run| {
            let called = Address::from(&run.process);
            let (places, targets) = (self.places(&called), self.declared_targets(&called));
            let ways = places.iter().cartesian_product(&targets).filter(|(place, on)| place != on && (is_cluster(place) || is_cluster(on)));
            let refusals = ways.filter_map(|(place, on)| {
                let machine = self.machines(on).into_iter().find(|machine| self.backend_addresses(place, machine).is_err())?;
                let reason = format!("has no private network to {machine}, where {called} runs. For a cluster your team runs, state the subnet of its nodes as `egress`");
                Some(refused(&Address::from(place), reason).at(called.clone()))
            });
            refusals.collect_vec()
        });
        apart.collect()
    }
}

pub(crate) fn listener(project: &Project, cluster: &Cluster, Gateway { name, listener, namespace, .. }: &Gateway) -> Listener {
    Listener { namespace: namespace.as_ref().map_or_else(|| namespace_name(project, cluster), ToString::to_string), gateway: name.to_string(), name: listener.to_string() }
}
