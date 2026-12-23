use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{StaticRoute, Subnet};
use zirbana::reference::{Id, Kind};
use zirbana_accounts::Progress;
use zirbana_compute::machines::NetworkAttachment;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
use zirbana_virtual_networks::Outcome;
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::routes::{Machine, NextHop, Route, RouteChange, RouteTable, Routes, TableIdentity};

use super::provider_network::ProviderNetwork;
use super::{Network, Topology, allocation, evidence, keep, owns, peering, provider_operation, refuse, retained, segment, settle, settled};
use crate::DeploymentError;
use crate::record::{Allocation, Deployed};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Journal<'network, 'apply, 'store> {
    pub network: &'network Name,
    pub subnet: IpNet,
    pub routes: &'network Routes,
    pub revision: Revision,
    pub claim: &'apply mut Claim<'store, Deployed>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn destinations(environment: &Environment, vpc: &ProviderNetwork<'_>, subnet: &Subnet) -> BTreeSet<IpNet> {
    let peered = peering::ranges(environment, vpc.declared).filter(|_| vpc.networks.routes_peerings() && !subnet.machines.is_empty()).map(|(_, range)| range);
    let translated = subnet.nat.iter().map(|_| IpNet::V4(Ipv4Net::default()));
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
    (revision, deadline): (Revision, Instant),
    claim: &mut Claim<'_, Deployed>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for declared in &topology.environment.networks {
        let name = &declared.name;
        let Some(vpc) = topology.open(declared).await? else { continue };
        let report = planned.get(name).ok_or_else(|| refuse(name, "the plan has no observations for this network"))?;
        let peered = if vpc.networks.routes_peerings() { peering::routes(topology.environment, declared, claim.state()) } else { Ok(BTreeMap::new()) };
        let Some(peered) = keep(&mut failures, name, peered)? else { continue };
        for subnet in &declared.subnets {
            let peered = if subnet.machines.is_empty() { BTreeMap::new() } else { peered.clone() };
            if subnet.routes.is_empty() && peered.is_empty() && !report.retirements.contains_key(&subnet.cidr) {
                continue;
            }
            let converged = async {
                let (parent, actual) = segment(claim.state(), name, subnet.cidr)?;
                let attached = subnet.machines.iter().all(|machine| attachments.get(machine.name()).is_some_and(|value| value.network == parent.id && value.subnet == actual.id));
                attached.ok_or_else(|| refuse(name, format!("subnet {} has a machine outside its native attachment", subnet.cidr)))?;
                let routes = vpc.subnet(&parent, subnet).routes(&actual);
                let mut journal = Journal { network: name, subnet: subnet.cidr, routes: &routes, revision, claim };
                timeout_at(deadline, Box::pin(journal.subnet(topology.environment, subnet, peered, report)))
                    .await
                    .map_err(|_| refuse(name, format!("the routes of {} did not converge before the deadline", subnet.cidr)))?
            }
            .await;
            keep(&mut failures, name, converged)?;
        }
    }
    settled(failures)
}

impl Journal<'_, '_, '_> {
    async fn subnet(&mut self, environment: &Environment, subnet: &Subnet, peered: BTreeMap<IpNet, NextHop>, planned: &Network) -> Result<(), DeploymentError> {
        let mut desired = peered;
        for route in &subnet.routes {
            let hop = next_hop(self.routes, environment, self.network, route, self.claim.state()).await?;
            desired.insert(route.to, hop).is_none().ok_or_else(|| refuse(self.network, format!("static route {} conflicts with the declared peering", route.to)))?;
        }
        let stale = planned.retirements.get(&subnet.cidr).into_iter().flatten().copied().collect::<BTreeSet<_>>();
        let observed = self.routes.read().await?;
        let expected = planned.routes.get(&subnet.cidr).cloned().unwrap_or_default();
        let unchanged = (&observed.managed, &observed.attached) == (&expected.managed, &expected.attached)
            && desired.keys().chain(&stale).all(|destination| find(&observed, *destination).ok() == find(&expected, *destination).ok());
        unchanged.ok_or_else(|| refuse(self.network, format!("routes of {} changed after planning", subnet.cidr)))?;
        self.routes.check(&observed, &desired.keys().copied().collect())?;
        let table = if self.routes.has_tables() { Some(self.table(observed.managed.clone()).await?) } else { None };
        for destination in stale {
            (table.is_none() || observed.inherited.iter().all(|route| route.destination != destination))
                .ok_or_else(|| refuse(self.network, format!("removing {destination} would drop an inherited route")))?;
            self.retire(destination, find(&observed, destination)?, table.as_ref()).await?;
        }
        for (destination, hop) in &desired {
            self.route(*destination, hop, find(&observed, *destination)?, table.as_ref()).await?;
        }
        if self.routes.attaches() && (!desired.is_empty() || observed.attached.is_some()) { self.attachment(environment, &observed, table.as_ref(), &subnet.machines).await } else { Ok(()) }
    }

    async fn table(&mut self, observed: Option<TableIdentity>) -> Result<TableIdentity, DeploymentError> {
        let (routes, network) = (self.routes, self.network.clone());
        let target = OperationTarget::SubnetRouteTable { network, subnet: self.subnet };
        self.converge(
            (target, OperationAction::Create),
            observed,
            |table| (&table.identity, table.ready),
            async || Ok(routes.read().await?.managed),
            async |_, request| Ok(routes.create_table(request).await?),
        )
        .await
    }

    async fn attachment(&mut self, environment: &Environment, observed: &RouteTable, table: Option<&TableIdentity>, members: &[Id<{ Kind::Machine }>]) -> Result<(), DeploymentError> {
        let routes = self.routes;
        let servers = self.claim.state().contents.servers.clone();
        let machines = members.iter().filter_map(|member| machine(environment, &servers, member.name()).ok()).collect::<Vec<_>>();
        let target = OperationTarget::SubnetRouteAttachment { network: self.network.clone(), subnet: self.subnet };
        let attached = routes.attachment(observed, &machines).await?;
        self.converge(
            (target, OperationAction::Attach),
            attached,
            |held| (&held.identity, held.ready),
            async || Ok(routes.attachment(&routes.read().await?, &machines).await?),
            async |_, request| Ok(routes.attach(table, &machines, request).await?),
        )
        .await
        .map(drop)
    }

    pub(super) async fn route(&mut self, destination: IpNet, hop: &NextHop, observed: Option<&Route>, table: Option<&TableIdentity>) -> Result<(), DeploymentError> {
        let (routes, network) = (self.routes, self.network);
        observed.is_none_or(|route| route.managed).ok_or_else(|| refuse(network, format!("another owner holds route {destination}")))?;
        self.converge(
            (self.target(destination), OperationAction::Create),
            observed.cloned(),
            |route| (&route.identity, route.ready && route.next_hop.as_ref() == Some(hop)),
            async || find(&routes.read().await?, destination).map(Option::<&Route>::cloned),
            async |previous, request| match routes.update(table, RouteChange { destination, next_hop: Some(hop), previous }, request).await? {
                Outcome::Ready(Some(route)) => Ok(Outcome::Ready(route)),
                Outcome::Ready(None) => Err(refuse(network, format!("route {destination} has no native observation"))),
                Outcome::Pending { resource, operation } => Ok(Outcome::Pending { resource, operation }),
            },
        )
        .await
        .map(drop)
    }

    pub(super) async fn retire(&mut self, destination: IpNet, observed: Option<&Route>, table: Option<&TableIdentity>) -> Result<(), DeploymentError> {
        let target = self.target(destination);
        let refused = |reason: &str| refuse(self.network, format!("{target} {reason}"));
        let mut live = if self.settle_pending(&target).await? { find(&self.routes.read().await?, destination)?.cloned() } else { observed.cloned() };
        let Some((prior, held)) = self.claim.state().journal().current(&target).map(|(id, held)| (id.clone(), held.clone())) else { return Ok(()) };
        let proven = !held.receipts().is_empty() || self.routes.repeats_creation();
        live.as_ref().is_none_or(|route| proven && owns(&held, &route.identity)).ok_or_else(|| refused("has no recorded owner"))?;
        let id = match (prior.action, held.outcome()) {
            (OperationAction::Retire, _) => prior,
            (_, settlement) => {
                if settlement.is_none() {
                    let reason = "the route left the definition before it was applied".to_owned();
                    self.claim.finish(&prior, OperationOutcome::Rejected { reason }, Timestamp::now()).await?;
                }
                OperationId { revision: self.revision, target: target.clone(), action: OperationAction::Retire }
            }
        };
        let recorded = allocation::<Route>(&held)?;
        let unchanged = live.as_ref().zip(recorded).is_none_or(|(route, recorded)| recorded.next_hop == route.next_hop && recorded.revision == route.revision);
        unchanged.ok_or_else(|| refused("changed since the latest native receipt"))?;
        let request = self.claim.intend(&id, Timestamp::now(), None).await?;
        while let Some(route) = live {
            self.claim.receive(&id, evidence(&route.identity, &route)?).await?;
            live = match self.routes.update(table, RouteChange { destination, next_hop: None, previous: Some(&route) }, request).await? {
                Outcome::Ready(None) => None,
                Outcome::Ready(Some(_)) => return Err(refused("remains visible after removal")),
                Outcome::Pending { resource, operation } => {
                    self.claim.receive(&id, NativeReceipt::ProviderOperation { locator: resource, operation: serde_json::to_value(&operation)? }).await?;
                    self.settle_pending(&target).await?;
                    find(&self.routes.read().await?, destination)?.cloned()
                }
            };
        }
        Ok(self.claim.complete(&id, NativeReceipt::Removed, Timestamp::now()).await?)
    }

    async fn converge<T: Serialize>(
        &mut self,
        (target, initial): (OperationTarget, OperationAction),
        observed: Option<T>,
        inspect: impl Fn(&T) -> (&str, bool),
        observe: impl AsyncFn() -> Result<Option<T>, DeploymentError>,
        request: impl AsyncFn(Option<&T>, Uuid) -> Result<Outcome<T>, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let mut live = if self.settle_pending(&target).await? { observe().await? } else { observed };
        let Some(id) = self.operation(&target, live.as_ref().map(&inspect), initial)? else { return live.ok_or_else(|| refuse(self.network, format!("{target} has no native evidence"))) };
        let attempt = self.claim.intend(&id, Timestamp::now(), None).await?;
        let value = loop {
            live = match live {
                Some(value) if inspect(&value).1 => break value,
                other => match super::answered(self.claim, &id, request(other.as_ref(), attempt).await).await? {
                    Outcome::Ready(value) => break value,
                    Outcome::Pending { resource, operation } => {
                        self.claim.receive(&id, NativeReceipt::ProviderOperation { locator: resource, operation: serde_json::to_value(&operation)? }).await?;
                        self.settle_pending(&target).await?;
                        observe().await?
                    }
                },
            };
        };
        let (identity, ready) = inspect(&value);
        settle(self.claim, &id, self.network, (identity, &value), ready).await?;
        Ok(value)
    }

    fn operation(&self, target: &OperationTarget, observed: Option<(&str, bool)>, initial: OperationAction) -> Result<Option<OperationId>, DeploymentError> {
        let requested = |action| Ok(Some(OperationId { revision: self.revision, target: target.clone(), action }));
        let refused = |reason: &str| Err(refuse(self.network, format!("{target} {reason}")));
        let Some((id, held)) = self.claim.state().journal().current(target) else {
            return if observed.is_none() || initial == OperationAction::Attach { requested(initial) } else { refused("is held by another owner") };
        };
        let replaceable = matches!(target, OperationTarget::SubnetRoute { .. } | OperationTarget::SubnetRouteAttachment { .. });
        match (observed, held.outcome()) {
            _ if id.action == OperationAction::Retire => refused("has an unsettled retirement"),
            (Some((identity, _)), _) if !owns(held, identity) => refused("has changed ownership"),
            (Some((_, true)), Some(OperationOutcome::Applied)) => Ok(None),
            (Some(_), Some(OperationOutcome::Applied)) if replaceable => requested(OperationAction::Replace),
            (None, Some(OperationOutcome::Applied)) if initial == OperationAction::Attach => requested(OperationAction::Replace),
            (None, None) => Ok(Some(id.clone())),
            (Some((_, ready)), None) if ready || initial == OperationAction::Attach || id.action == OperationAction::Replace || !held.receipts().is_empty() => Ok(Some(id.clone())),
            (None, _) => refused("is missing"),
            _ => refused("is visible without recorded ownership"),
        }
    }

    async fn settle_pending(&self, target: &OperationTarget) -> Result<bool, DeploymentError> {
        let pending = self.claim.state().journal().current(target).filter(|(_, held)| held.outcome().is_none()).map(|(_, held)| provider_operation(held)).transpose()?.flatten();
        let Some((_, operation)) = pending else { return Ok(false) };
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        while self.routes.status(&operation).await? == Progress::Pending {
            sleep(delays.next().unwrap_or_default()).await;
        }
        Ok(true)
    }

    fn target(&self, destination: IpNet) -> OperationTarget { OperationTarget::SubnetRoute { network: self.network.clone(), subnet: self.subnet, destination } }
}

// --- [RECOVERY]

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, held: &Operation, (network, prefix): (&Name, IpNet)) -> Result<bool, DeploymentError> {
    let declared = topology.declared(network)?;
    let Some(vpc) = topology.open(declared).await? else { return Ok(false) };
    let Some(subnet) = vpc.declared_subnet(prefix) else { return Ok(false) };
    let (parent, actual) = segment(claim.state(), network, prefix)?;
    let routes = vpc.subnet(&parent, subnet).routes(&actual);
    if let Some((_, operation)) = provider_operation(held)?
        && routes.status(&operation).await? == Progress::Pending
    {
        return Ok(false);
    }
    let observed = routes.read().await?;
    let receipt = match (&id.target, id.action) {
        (OperationTarget::SubnetRoute { destination, .. }, OperationAction::Retire) => (!held.receipts().is_empty() && find(&observed, *destination)?.is_none()).then_some(NativeReceipt::Removed),
        (_, OperationAction::Retire) => None,
        (OperationTarget::SubnetRouteTable { .. }, _) => observed.managed.filter(|table| table.ready).map(|table| evidence(&table.identity, &table)).transpose()?,
        (OperationTarget::SubnetRouteAttachment { .. }, _) => {
            let machines = subnet.machines.iter().map(|member| machine(topology.environment, &claim.state().contents.servers, member.name())).collect::<Result<Vec<_>, _>>()?;
            routes.attachment(&observed, &machines).await?.filter(|attached| attached.ready).map(|attached| evidence(&attached.identity, &attached)).transpose()?
        }
        (OperationTarget::SubnetRoute { destination, .. }, _) => {
            let hop = match subnet.routes.iter().find(|route| route.to == *destination) {
                Some(route) => Some(next_hop(&routes, topology.environment, network, route, claim.state()).await?),
                None if subnet.nat.is_some() && *destination == IpNet::V4(Ipv4Net::default()) =>
                    retained::<NatGateway>(claim.state(), &OperationTarget::Nat { network: network.clone(), subnet: prefix })?.map(|gateway| NextHop::NatGateway(gateway.id)),
                None if vpc.networks.routes_peerings() && !subnet.machines.is_empty() => peering::routes(topology.environment, declared, claim.state())?.remove(destination),
                None => None,
            };
            find(&observed, *destination)?.filter(|route| route.managed && route.ready && hop.is_some() && route.next_hop == hop).map(|route| evidence(&route.identity, route)).transpose()?
        }
        _ => None,
    };
    let Some(receipt) = receipt.filter(|receipt| !matches!(receipt, NativeReceipt::ProviderAllocation { identity, .. } if !owns(held, identity))) else { return Ok(false) };
    claim.complete(id, receipt, Timestamp::now()).await?;
    Ok(true)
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
