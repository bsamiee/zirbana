use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::hosting::Workload;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::route::{Gateway, Ingress};
use zirbana_kubernetes::routes::Listener;

use super::Connectivity;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership::{namespace_name, service_name};
use crate::operator::Operator;
use crate::state::work::routes::{Names, Publication};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connectivity<'_> {
    pub(crate) fn names(&self, workload: &Address) -> BTreeMap<Id<{ Kind::Cluster }>, Names> {
        let run = self.placement.run(workload);
        let named = run.and_then(|run| Some((service_name(&run.process), run.port?)));
        let calling = self.placement.dependencies.consumers(workload).into_iter().flat_map(|caller| self.targets(caller)).filter_map(ComputeTarget::try_as_cluster).collect::<BTreeSet<_>>();
        let assigned = self.placement.on(workload);
        let running = assigned.clusters().cloned().collect::<BTreeSet<_>>();
        let service = run.and_then(|run| self.environment.rule(&Workload::from(&run.process))?.service.as_ref());
        let is_open = self.placement.routes_to(workload).any(|routed| routed.route.is_direct());
        let gateways = self.environment.ingress.iter().flat_map(Ingress::gateways).filter(|_| is_open).map(|gateway| &gateway.cluster);
        let known = self.state.publication(workload).map_or_default(Publication::names);
        let leaving = |cluster: &Id<{ Kind::Cluster }>| known.get(cluster).filter(|_| self.state.leads_to_gateway(cluster)).into_iter().flat_map(|names| names.listeners.iter().cloned()).collect_vec();
        let concerned = calling.iter().chain(&running).chain(gateways).chain(known.keys()).cloned().collect::<BTreeSet<_>>();
        let names = concerned.into_iter().map(|cluster| {
            let names = Names {
                listeners: self.gateway_listeners(&cluster).filter(|_| is_open).chain(leaving(&cluster)).collect(),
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

    pub(crate) fn apart(&self) -> Vec<DeploymentError> {
        let is_cluster = |target: &ComputeTarget| target.try_as_cluster_ref().is_some();
        let apart = self.placement.processes.iter().flat_map(|run| {
            let (called, targets) = (run.address(), run.on.0.keys());
            let places = self.places(&called);
            let ways = places.iter().cartesian_product(targets).filter(|(place, on)| place != on && (is_cluster(place) || is_cluster(on)));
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

impl Operator<'_> {
    pub(crate) fn gateway_listeners(&self, cluster: &Id<{ Kind::Cluster }>) -> impl Iterator<Item = Listener> {
        let gateways = self.environment.ingress.iter().flat_map(Ingress::gateways).filter(move |gateway| gateway.cluster == *cluster);
        gateways.filter_map(move |Gateway { name, listener, namespace, .. }| {
            let namespace = namespace.as_ref().map(ToString::to_string).or_else(|| Some(namespace_name(&self.project, self.find(cluster)?)))?;
            Some(Listener { namespace, gateway: name.to_string(), name: listener.to_string() })
        })
    }
}
