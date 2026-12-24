use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde_json::Value;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{StaticRoute, Subnet};
use zirbana::reference::{Id, Kind};
use zirbana_accounts::{Observation, Submission};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_provisioning::change::{Action, Key};
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_provisioning::reconciler::{Attempt, Reconciler, Repetition};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::Outcome;
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::routes::{Machine, NextHop, Route, RouteChange, RouteTable, Routes, TableAttachment, TableIdentity};

use super::nat::{default_route, routes_through};
use super::provider_network::ProviderNetwork;
use super::{Network, Topology, keep, peering, refuse, segment, sent, settled};
use crate::DeploymentError;
use crate::errors::refused;
use crate::record::{Allocation, Deployed, provisioning, recorded};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct SubnetRoutes<'network> {
    pub network: &'network Name,
    pub subnet: IpNet,
    pub routes: &'network Routes,
}

impl SubnetRoutes<'_> {
    async fn reconcile(
        &self,
        run: &Provisioning<Shared<'_, '_, Deployed>>,
        environment: &Environment,
        subnet: &Subnet,
        peered: BTreeMap<IpNet, NextHop>,
        planned: &Network,
    ) -> Result<(), DeploymentError> {
        let mut desired = peered;
        for route in &subnet.routes {
            let hop = next_hop(self.routes, environment, self.network, route, &run.journal.state()).await?;
            desired.insert(route.to, hop).is_none().ok_or_else(|| refuse(self.network, format!("static route {} conflicts with the declared peering", route.to)))?;
        }
        let stale = planned.retirements.get(&subnet.cidr).into_iter().flatten().copied().collect::<BTreeSet<_>>();
        let observed = self.routes.read().await?;
        if subnet.nat.is_some() {
            let target = OperationTarget::Nat { network: self.network.clone(), subnet: subnet.cidr };
            let gateway = recorded::<NatGateway>(&run.journal.state(), &target)?.ok_or_else(|| refused(&target, "has no native gateway receipt"))?;
            routes_through(&observed, &gateway)?.ok_or_else(|| refused(&target, "the default route no longer uses its native gateway"))?;
        }
        let expected = planned.routes.get(&subnet.cidr).cloned().unwrap_or_default();
        let unchanged = || refuse(self.network, format!("routes of {} changed after planning", subnet.cidr));
        ((&observed.managed, &observed.attached) == (&expected.managed, &expected.attached)).ok_or_else(unchanged)?;
        for destination in desired.keys().chain(&stale).copied() {
            (find(&observed, destination)? == find(&expected, destination)?).ok_or_else(unchanged)?;
        }
        let table = if desired.is_empty() {
            observed.managed.clone()
        } else {
            self.routes.check(&observed, &desired.keys().copied().collect())?;
            if self.routes.has_tables() { self.table(run).await? } else { None }
        };
        for destination in stale {
            (table.is_none() || observed.inherited.iter().all(|route| route.destination != destination))
                .ok_or_else(|| refuse(self.network, format!("removing {destination} would drop an inherited route")))?;
            self.withdraw(run, destination, table.as_ref()).await?;
        }
        for (destination, hop) in &desired {
            self.route(run, *destination, hop, table.as_ref()).await?;
        }
        let attaches = self.routes.attaches() && (!desired.is_empty() || observed.attached.is_some());
        if attaches { self.attachment(run, environment, table.as_ref(), &subnet.machines).await.map(drop) } else { Ok(()) }
    }

    async fn table(&self, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Option<TableIdentity>, DeploymentError> {
        let table = Reconciler::new(
            Repetition::Owner,
            async |_| Ok(self.routes.read().await?.managed.map(managed)),
            |found, _| found.is_some_and(|table| table.ready),
            async |_, Attempt { request, .. }| Ok::<_, DeploymentError>(sent(self.routes.create_table(request).await?, |created| Some(created.id))),
            async |operation| self.routes.status(operation).await,
        );
        let address = OperationTarget::SubnetRouteTable { network: self.network.clone(), subnet: self.subnet };
        let found = table.ensure(run, Key { address, action: Action::Create }, Value::Null.into()).await?;
        Ok(found.map(|found| found.observed))
    }

    async fn attachment(
        &self,
        run: &Provisioning<Shared<'_, '_, Deployed>>,
        environment: &Environment,
        table: Option<&TableIdentity>,
        members: &[Id<{ Kind::Machine }>],
    ) -> Result<bool, DeploymentError> {
        let state = run.journal.state();
        let machines = members.iter().map(|member| machine(environment, &state.contents.servers, member.name())).collect::<Result<Vec<_>, _>>()?;
        let attachment = Reconciler::new(
            Repetition::Conditional,
            async |_| Ok(self.routes.attachment(&self.routes.read().await?, &machines).await?.map(attached)),
            |found, _| found.is_some_and(|held| held.ready),
            async |_, Attempt { request, .. }| Ok::<_, DeploymentError>(sent(self.routes.attach(table, &machines, request).await?, |held| Some(held.table))),
            async |operation| self.routes.status(operation).await,
        );
        let address = OperationTarget::SubnetRouteAttachment { network: self.network.clone(), subnet: self.subnet };
        let held = Reconciler { advances: true, replaces: true, ..attachment }.ensure(run, Key { address, action: Action::Attach }, Value::Null.into()).await?;
        Ok(held.is_some())
    }

    pub(super) async fn route(&self, run: &Provisioning<Shared<'_, '_, Deployed>>, destination: IpNet, hop: &NextHop, table: Option<&TableIdentity>) -> Result<bool, DeploymentError> {
        let route = Reconciler::new(
            Repetition::Conditional,
            async |_| Ok(self.find(destination).await?.map(observed)),
            |found, _| found.is_some_and(|route| route.observed.managed && route.ready && route.observed.next_hop.as_ref() == Some(hop)),
            async |found, Attempt { request, .. }| self.update(table, RouteChange { destination, next_hop: Some(hop), previous: found.map(|found| &found.observed) }, request).await,
            async |operation| self.routes.status(operation).await,
        );
        let key = Key { address: self.target(destination), action: Action::Create };
        let held = Reconciler { advances: true, replaces: true, ..route }.ensure(run, key, Value::Null.into()).await?;
        Ok(held.is_some())
    }

    pub(super) async fn withdraw(&self, run: &Provisioning<Shared<'_, '_, Deployed>>, destination: IpNet, table: Option<&TableIdentity>) -> Result<Uuid, DeploymentError> {
        let target = self.target(destination);
        let expected = recorded::<Route>(&run.journal.state(), &target)?;
        let removal = Reconciler::new(
            Repetition::Conditional,
            async |_| {
                let current = self.find(destination).await?;
                let recorded = |found: &Route| expected.as_ref().is_some_and(|held| found.managed && (&found.id, &found.identity, &found.next_hop) == (&held.id, &held.identity, &held.next_hop));
                current.as_ref().is_none_or(recorded).ok_or_else(|| refused(&target, "the route's recorded identity or next hop changed"))?;
                Ok(current.map(observed))
            },
            |found, _| found.is_none(),
            async |found, Attempt { request, .. }| self.update(table, RouteChange { destination, next_hop: None, previous: found.map(|found| &found.observed) }, request).await,
            async |operation| self.routes.status(operation).await,
        );
        Reconciler { advances: true, ..removal }.retire(run, target.clone(), Value::Null.into()).await
    }

    async fn update(&self, table: Option<&TableIdentity>, change: RouteChange<'_>, request: Uuid) -> Result<Submission, DeploymentError> {
        Ok(match self.routes.update(table, change, request).await? {
            Outcome::Ready(route) => Submission { id: route.map(|route| route.id), operation: None },
            Outcome::Pending { resource, operation } => Submission::new(resource, operation),
        })
    }

    async fn find(&self, destination: IpNet) -> Result<Option<Route>, DeploymentError> { find(&self.routes.read().await?, destination).map(Option::<&Route>::cloned) }

    fn target(&self, destination: IpNet) -> OperationTarget { target(self.network, self.subnet, destination) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn managed(table: TableIdentity) -> Observation<TableIdentity> { Observation::new(table.id.clone(), table.identity.clone(), None, table.ready, table) }

pub(super) fn attached(held: TableAttachment) -> Observation<TableAttachment> { Observation::new(held.table.clone(), held.identity.clone(), None, held.ready, held) }

fn observed(route: Route) -> Observation<Route> { Observation::new(route.id.clone(), route.identity.clone(), None, route.ready, route) }

pub(super) fn target(network: &Name, subnet: IpNet, destination: IpNet) -> OperationTarget { OperationTarget::SubnetRoute { network: network.clone(), subnet, destination } }

pub(super) fn destinations(environment: &Environment, vpc: &ProviderNetwork<'_>, subnet: &Subnet) -> BTreeSet<IpNet> {
    let peered = peering::ranges(environment, vpc.declared).filter(|_| vpc.networks.routes_peerings() && !subnet.machines.is_empty()).map(|(_, range)| range);
    let translated = subnet.nat.iter().map(|_| default_route());
    subnet.routes.iter().map(|route| route.to).chain(peered).chain(translated).collect()
}

pub(super) fn undeclared(environment: &Environment, vpc: &ProviderNetwork<'_>, state: &Snapshot<Deployed>) -> BTreeMap<IpNet, BTreeSet<IpNet>> {
    let recorded = grouped::<_, _, BTreeSet<_>>(state.journal().iter().filter_map(|(id, _)| match &id.target {
        OperationTarget::SubnetRoute { network, subnet, destination } if *network == vpc.declared.name && state.journal().current(&id.target).is_some() => Some((*subnet, [*destination])),
        _ => None,
    }));
    let retired = recorded.into_iter().filter_map(|(prefix, held)| Some((prefix, &held - &destinations(environment, vpc, vpc.declared_subnet(prefix)?))));
    retired.filter(|(_, held)| !held.is_empty()).collect()
}

// --- [RECONCILIATION]

pub(super) async fn reconcile(
    topology: &Topology<'_>,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    run: &Provisioning<Shared<'_, '_, Deployed>>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for declared in &topology.environment.networks {
        let name = &declared.name;
        let Some(vpc) = topology.open(declared).await? else { continue };
        let report = planned.get(name).ok_or_else(|| refuse(name, "the plan has no observations for this network"))?;
        let peered = if vpc.networks.routes_peerings() { peering::routes(topology.environment, declared, &run.journal.state()) } else { Ok(BTreeMap::new()) };
        let Some(peered) = keep(&mut failures, name, peered)? else { continue };
        for subnet in &declared.subnets {
            let peered = if subnet.machines.is_empty() { BTreeMap::new() } else { peered.clone() };
            if subnet.routes.is_empty() && peered.is_empty() && !report.retirements.contains_key(&subnet.cidr) {
                continue;
            }
            let converged = async {
                let (parent, actual) = segment(&run.journal.state(), name, subnet.cidr)?;
                let attached = subnet.machines.iter().all(|machine| attachments.get(machine.name()).is_some_and(|value| value.network == parent.id && value.subnet == actual.id));
                attached.ok_or_else(|| refuse(name, format!("subnet {} has a machine outside its native attachment", subnet.cidr)))?;
                let routes = vpc.subnet(&parent, subnet).routes(&actual);
                SubnetRoutes { network: name, subnet: subnet.cidr, routes: &routes }.reconcile(run, topology.environment, subnet, peered, report).await
            };
            let converged = Box::pin(converged).await;
            keep(&mut failures, name, converged)?;
        }
    }
    settled(failures)
}

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, (network, prefix): (&Name, IpNet)) -> Result<bool, DeploymentError> {
    let declared = topology.declared(network)?;
    let Some(vpc) = topology.open(declared).await? else { return Ok(false) };
    let Some(subnet) = vpc.declared_subnet(prefix) else { return Ok(false) };
    let (parent, actual) = segment(claim.state(), network, prefix)?;
    let routes = vpc.subnet(&parent, subnet).routes(&actual);
    let hops = SubnetRoutes { network, subnet: prefix, routes: &routes };
    let run = provisioning(claim, id.revision, None);
    let table = routes.read().await?.managed;
    match (&id.target, id.action) {
        (OperationTarget::SubnetRoute { destination, .. }, OperationAction::Retire) => {
            hops.withdraw(&run, *destination, table.as_ref()).await?;
            Ok(run.journal.state().journal().get(id).is_some_and(|entry| entry.outcome().is_some()))
        }
        (_, OperationAction::Retire) => Ok(false),
        (OperationTarget::SubnetRouteTable { .. }, _) => Ok(hops.table(&run).await?.is_some()),
        (OperationTarget::SubnetRouteAttachment { .. }, _) => hops.attachment(&run, topology.environment, table.as_ref(), &subnet.machines).await,
        (OperationTarget::SubnetRoute { destination, .. }, _) => {
            let hop = match subnet.routes.iter().find(|route| route.to == *destination) {
                Some(route) => Some(next_hop(&routes, topology.environment, network, route, &run.journal.state()).await?),
                None if subnet.nat.is_some() && *destination == default_route() =>
                    recorded::<NatGateway>(&run.journal.state(), &OperationTarget::Nat { network: network.clone(), subnet: prefix })?.map(|gateway| NextHop::NatGateway(gateway.id)),
                None if vpc.networks.routes_peerings() && !subnet.machines.is_empty() => peering::routes(topology.environment, declared, &run.journal.state())?.remove(destination),
                None => None,
            };
            match hop {
                Some(hop) => hops.route(&run, *destination, &hop, table.as_ref()).await,
                None => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

// --- [LOOKUP]

pub(super) fn find(table: &RouteTable, destination: IpNet) -> Result<Option<&Route>, DeploymentError> {
    let found = table.routes.iter().filter(|route| route.destination == destination).at_most_one();
    found.map_err(|_| DeploymentError::Destination { name: destination.to_string(), reason: "several native routes claim it".to_owned() })
}

async fn next_hop(routes: &Routes, environment: &Environment, network: &Name, route: &StaticRoute, state: &Snapshot<Deployed>) -> Result<NextHop, DeploymentError> {
    let declared = environment.networks.iter().filter(|declaration| declaration.name == *network).flat_map(|declaration| &declaration.subnets);
    let gateway = declared.filter(|subnet| subnet.machines.contains(&route.via)).exactly_one();
    let gateway = gateway.map_err(|_| refuse(network, format!("{} must belong to a single gateway subnet of the network", route.via)))?;
    let (_, subnet) = segment(state, network, gateway.cidr)?;
    Ok(routes.next_hop(machine(environment, &state.contents.servers, route.via.name())?, &subnet, route.to).await?)
}

pub(super) fn machine<'scope>(environment: &'scope Environment, servers: &'scope BTreeMap<Name, Allocation>, name: &Name) -> Result<Machine<'scope>, DeploymentError> {
    let declared = environment.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refuse(name, "the environment declares no such subnet member"))?;
    let allocation = servers.get(name).ok_or_else(|| refuse(name, "the subnet member has no native allocation"))?;
    let id = allocation.id.as_deref().ok_or_else(|| refuse(name, "the subnet member has no native instance reference"))?;
    let zone = declared.capacity.provider_scope().and_then(|scope| scope.location.zone());
    Ok(Machine { id, identity: allocation.immutable_id.as_deref().unwrap_or(id), zone })
}
