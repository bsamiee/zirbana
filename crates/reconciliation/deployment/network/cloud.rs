use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use uuid::Uuid;
use zirbana_document::environment::Environment;
use zirbana_document::machine::Capacity;
use zirbana_document::names::Name;
use zirbana_document::network::{StaticRoute, Subnet};
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::network::{Attachment, CloudRoute, CloudRoutes, Instance, NetworkScope, NextHop, RouteTable, VirtualMachine};

use super::{Network, Resource, latest, ownership, receive, refuse, retained};
use crate::error::DeploymentError;

mod gateway;

// --- [RECONCILIATION] ------------------------------------------------------------------

pub(crate) async fn reconcile_cloud_routes(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    gateway::ec2(backend, environment, accounts, attachments, revision, true, state, lock).await?;
    let mut failures = Vec::new();
    for network in &environment.networks {
        let owner = ownership(backend, environment, network);
        let Some(vpc) = NetworkScope::new(accounts, network, &owner).filter(|vpc| vpc.provider() != zirbana_vendors::account::Provider::Digitalocean) else { continue };
        let Some(report) = planned.get(&network.name) else { continue };
        for subnet in network.subnets.iter().filter(|subnet| !subnet.routes.is_empty() || report.cloud_routes.get(&subnet.cidr).is_some_and(|table| table.routes.iter().any(|route| route.managed))) {
            let result = async {
                let (parent, actual) = allocated(state, &network.name, subnet.cidr)?;
                let segment = vpc.subnet(&parent, subnet);
                let api = segment.cloud_routes(&actual).ok_or_else(|| refuse(&network.name, "subnet routing is unavailable"))?;
                let attached = subnet.machines.iter().all(|machine| attachments.get(machine.name()).is_some_and(|value| value.vpc == parent.id && value.subnet == actual.id));
                attached.ok_or_else(|| refuse(&network.name, format!("subnet {} has a machine outside its native attachment", subnet.cidr)))?;
                let observed = api.observe().await?;
                let unchanged = match (report.subnets.get(&subnet.cidr), report.cloud_routes.get(&subnet.cidr)) {
                    (Some(None), None) => observed.managed.is_none() && observed.attached.is_none() && observed.routes.is_empty(),
                    (Some(Some(prior)), Some(routes)) => prior.identity == actual.identity && routes == &observed,
                    _ => false,
                };
                unchanged.ok_or_else(|| refuse(&network.name, format!("routes of {} changed after planning", subnet.cidr)))?;
                let mut journal = Journal { network: &network.name, revision, state, lock };
                reconcile(&api, environment, subnet, &actual.identity, observed, &mut journal).await
            }
            .await;
            match result {
                Ok(()) => (),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => failures.push((network.name.clone(), error)),
            }
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))?;
    gateway::ec2(backend, environment, accounts, attachments, revision, false, state, lock).await
}

async fn reconcile(api: &CloudRoutes<'_>, environment: &Environment, subnet: &Subnet, subnet_identity: &str, snapshot: RouteTable, journal: &mut Journal<'_, '_, '_>) -> Result<(), DeploymentError> {
    let RouteTable { managed, attached, routes, inherited } = snapshot;
    let network = journal.network;
    let prefix = subnet.cidr;
    let mut desired = BTreeMap::new();
    for route in &subnet.routes {
        desired.insert(route.to, next_hop(api, environment, network, route, journal.state).await?);
    }
    let table_target = OperationTarget::SubnetRouteTable { network: network.clone(), subnet: prefix };
    let attachment_target = OperationTarget::SubnetRouteAttachment { network: network.clone(), subnet: prefix };
    let table = match api.scoped_to_instances() {
        true => None,
        false => {
            let preserved = match &attached {
                Some(held) => managed.as_ref().is_some_and(|table| table.id.eq_ignore_ascii_case(&held.table)),
                None => inherited.iter().all(|route| desired.contains_key(route)),
            };
            preserved.ok_or_else(|| refuse(network, "the subnet's existing route table or inherited routes would be replaced"))?;
            Some(journal.converge(table_target, OperationAction::Create, false, managed, |table| (&table.identity, table.ready), async |_| Ok(api.create_table().await?)).await?)
        }
    };
    for route in routes.iter().filter(|route| route.managed && !desired.contains_key(&route.destination)) {
        let target = OperationTarget::SubnetRoute { network: network.clone(), subnet: prefix, destination: route.destination };
        (!inherited.contains(&route.destination)).ok_or_else(|| refuse(network, format!("removing {} would drop an inherited route", route.destination)))?;
        let Some((_, held)) = latest(journal.state, &target).filter(|(_, held)| owns(held, &route.identity)) else {
            return Err(refuse(network, format!("{target} has no recorded owner")));
        };
        retained::<CloudRoute>(journal.state, &target)?
            .is_some_and(|recorded| recorded.next_hop == route.next_hop && recorded.version == route.version)
            .ok_or_else(|| refuse(network, format!("{target} changed since the latest native receipt")))?;
        let attempt = OperationId { revision: journal.revision, target, action: OperationAction::Retire };
        (held.outcome() == Some(&OperationOutcome::Applied) || journal.state.journal().get(&attempt).is_some()).ok_or_else(|| refuse(network, format!("{} needs repair", attempt.target)))?;
        let request = journal.begin(&attempt).await?;
        journal.lock.receive(journal.state, &attempt, evidence(&route.identity, route)?).await?;
        api.reconcile(table.as_ref(), route.destination, None, Some(route), request).await?.is_none().ok_or_else(|| refuse(network, format!("{} remains visible after removal", attempt.target)))?;
        journal.lock.receive(journal.state, &attempt, NativeReceipt::Removed).await?;
        journal.lock.finish(journal.state, &attempt, OperationOutcome::Applied, Timestamp::now()).await?;
    }
    let applies = !desired.is_empty();
    for (destination, next_hop) in desired {
        let target = OperationTarget::SubnetRoute { network: network.clone(), subnet: prefix, destination };
        let current = find_route(&routes, destination, network)?.cloned();
        current.as_ref().is_none_or(|route| route.managed).ok_or_else(|| refuse(network, format!("another owner holds route {destination}")))?;
        journal
            .converge(
                target,
                OperationAction::Create,
                api.scoped_to_instances(),
                current.clone(),
                |route| (&route.identity, route.ready && route.next_hop.as_ref() == Some(&next_hop)),
                async |attempt| {
                    api.reconcile(table.as_ref(), destination, Some(&next_hop), current.as_ref(), attempt).await?.ok_or_else(|| refuse(network, format!("route {destination} is still pending")))
                },
            )
            .await?;
    }
    match table {
        Some(table) => {
            let correct = |held: &zirbana_vendors::network::TableAttachment| held.ready && held.table.eq_ignore_ascii_case(&table.id);
            journal.converge(attachment_target, OperationAction::Attach, false, attached, |held| (&held.identity, correct(held)), async |_| Ok(api.attach_table(&table).await?)).await?;
        }
        None if applies => {
            let machines = subnet.machines.iter().map(|member| machine(environment, journal.state, member.name())).collect::<Result<Vec<_>, _>>()?;
            let active = scoped(api, &machines).await?;
            let observed = latest(journal.state, &attachment_target).map(|_| subnet_identity);
            let attempt = journal.operation(&attachment_target, observed, active, OperationAction::Attach, false)?;
            if let Some(attempt) = attempt {
                journal.begin(&attempt).await?;
                for member in &subnet.machines {
                    api.scope_instance(machine(environment, journal.state, member.name())?, Some(true))
                        .await?
                        .ok_or_else(|| refuse(network, format!("{} has no native subnet selector", member.name())))?;
                }
                receive(journal.state, journal.lock, &attempt, subnet_identity.to_owned(), &prefix).await?;
                journal.lock.finish(journal.state, &attempt, OperationOutcome::Applied, Timestamp::now()).await?;
            }
        }
        None => (),
    }
    Ok(())
}

// --- [RECOVERY] ------------------------------------------------------------------------

pub(crate) async fn repair(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    operation: &OperationId,
) -> Result<bool, DeploymentError> {
    if let OperationTarget::Gateway(machine) = &operation.target {
        return gateway::repair(backend, environment, accounts, state, lock, operation, machine.name()).await;
    }
    let (network, prefix) = match &operation.target {
        OperationTarget::SubnetRouteTable { network, subnet } | OperationTarget::SubnetRouteAttachment { network, subnet } | OperationTarget::SubnetRoute { network, subnet, .. } => (network, *subnet),
        _ => return Ok(false),
    };
    let declared = environment.networks.iter().find(|declaration| declaration.name == *network);
    let Some((declared, subnet)) = declared.and_then(|declaration| declaration.subnets.iter().find(|subnet| subnet.cidr == prefix).map(|subnet| (declaration, subnet))) else { return Ok(false) };
    let owner = ownership(backend, environment, declared);
    let Some(vpc) = NetworkScope::new(accounts, declared, &owner).filter(|vpc| vpc.provider() != zirbana_vendors::account::Provider::Digitalocean) else { return Ok(false) };
    let (parent, actual) = allocated(state, network, prefix)?;
    let segment = vpc.subnet(&parent, subnet);
    let Some(api) = segment.cloud_routes(&actual) else { return Ok(false) };
    let observed = api.observe().await?;
    let Some(held) = state.journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    if let (OperationAction::Retire, OperationTarget::SubnetRoute { destination, .. }) = (&operation.action, &operation.target) {
        match (held.receipts().last(), find_route(&observed.routes, *destination, network)?) {
            (Some(NativeReceipt::ProviderAllocation { .. } | NativeReceipt::Removed), None) => {
                lock.complete(state, operation, NativeReceipt::Removed, Timestamp::now()).await?;
                return Ok(true);
            }
            _ => return Ok(false),
        }
    }
    let receipt = match &operation.target {
        OperationTarget::SubnetRouteTable { .. } => observed.managed.filter(|table| table.ready).map(|table| evidence(&table.identity, &table)).transpose()?,
        OperationTarget::SubnetRouteAttachment { .. } if api.scoped_to_instances() => {
            let members = subnet.machines.iter().map(|member| machine(environment, state, member.name())).collect::<Result<Vec<_>, _>>()?;
            scoped(&api, &members).await?.then(|| evidence(&actual.identity, &prefix)).transpose()?
        }
        OperationTarget::SubnetRouteAttachment { .. } => observed
            .attached
            .filter(|held| held.ready && observed.managed.as_ref().is_some_and(|table| table.id.eq_ignore_ascii_case(&held.table)))
            .map(|held| evidence(&held.identity, &held))
            .transpose()?,
        OperationTarget::SubnetRoute { destination, .. } => {
            let Some(wanted) = subnet.routes.iter().find(|route| route.to == *destination) else { return Ok(false) };
            let desired = next_hop(&api, environment, network, wanted, state).await?;
            find_route(&observed.routes, *destination, network)?
                .filter(|route| route.managed && route.ready && route.next_hop.as_ref() == Some(&desired))
                .map(|route| evidence(&route.identity, route))
                .transpose()?
        }
        _ => None,
    };
    let Some(receipt) = receipt else { return Ok(false) };
    let NativeReceipt::ProviderAllocation { identity, .. } = &receipt else { return Ok(false) };
    match owns(held, identity) {
        true => {
            lock.complete(state, operation, receipt, Timestamp::now()).await?;
            Ok(true)
        }
        false => Ok(false),
    }
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

struct Journal<'network, 'apply, 'store> {
    network: &'network Name,
    revision: Revision,
    state: &'apply mut EnvironmentState,
    lock: &'apply mut EnvironmentLock<'store>,
}

impl Journal<'_, '_, '_> {
    fn operation(&self, target: &OperationTarget, observed: Option<&str>, desired: bool, initial: OperationAction, replay: bool) -> Result<Option<OperationId>, DeploymentError> {
        let operation = |action| Some(OperationId { revision: self.revision, target: target.clone(), action });
        match (latest(self.state, target), observed) {
            (None, None) => Ok(operation(initial)),
            (Some((id, held)), None) if id.action == OperationAction::Retire && held.outcome() == Some(&OperationOutcome::Applied) => Ok(operation(initial)),
            (Some((id, held)), None) if replay && id.revision == self.revision && held.outcome().is_none() && held.receipts().is_empty() => Ok(Some(id.clone())),
            (Some((id, held)), Some(identity)) if owns(held, identity) => match (held.outcome(), desired) {
                (Some(OperationOutcome::Applied), true) => Ok(None),
                (Some(OperationOutcome::Applied), false) if matches!(target, OperationTarget::SubnetRoute { .. } | OperationTarget::SubnetRouteAttachment { .. }) =>
                    Ok(operation(OperationAction::Replace)),
                (None, _) if desired || initial == OperationAction::Attach => Ok(Some(id.clone())),
                _ => Err(refuse(self.network, format!("{target} needs repair"))),
            },
            _ => Err(refuse(self.network, format!("{target} is missing or has changed ownership"))),
        }
    }

    async fn converge<T: Serialize>(
        &mut self,
        target: OperationTarget,
        initial: OperationAction,
        replay: bool,
        observed: Option<T>,
        inspect: impl Fn(&T) -> (&str, bool),
        request: impl AsyncFnOnce(Uuid) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let current = observed.as_ref().map(&inspect);
        let operation = self.operation(&target, current.map(|(identity, _)| identity), current.is_some_and(|(_, ready)| ready), initial, replay)?;
        let result = match operation {
            None => observed.ok_or_else(|| refuse(self.network, format!("{target} has no native evidence")))?,
            Some(operation) => {
                let attempt = self.begin(&operation).await?;
                let value = match observed {
                    Some(value) if inspect(&value).1 => value,
                    _ => request(attempt).await?,
                };
                let (identity, ready) = inspect(&value);
                let resource = Resource { network: self.network, revision: self.revision, target };
                resource.settle(&operation, identity.to_owned(), &value, ready, self.state, self.lock).await?;
                value
            }
        };
        Ok(result)
    }

    async fn begin(&mut self, operation: &OperationId) -> Result<Uuid, DeploymentError> { Ok(self.lock.intend(self.state, operation, Timestamp::now(), None).await?) }
}

fn owns(held: &Operation, identity: &str) -> bool {
    match held.receipts().last() {
        Some(NativeReceipt::ProviderAllocation { identity: recorded, .. }) => recorded == identity,
        None => held.outcome().is_none(),
        Some(_) => false,
    }
}

fn evidence(identity: &str, value: &impl Serialize) -> Result<NativeReceipt, DeploymentError> {
    Ok(NativeReceipt::ProviderAllocation { identity: identity.to_owned(), receipt: serde_json::to_value(value)? })
}

fn allocated(state: &EnvironmentState, network: &Name, subnet: IpNet) -> Result<(Instance, Instance), DeploymentError> {
    let read = |target| retained::<Instance>(state, &target)?.filter(|native| native.ready).ok_or_else(|| refuse(network, format!("{target} has no ready native allocation")));
    Ok((read(OperationTarget::VirtualNetwork(network.clone()))?, read(OperationTarget::Subnet { network: network.clone(), subnet })?))
}

fn find_route<'routes>(routes: &'routes BTreeSet<CloudRoute>, destination: IpNet, network: &Name) -> Result<Option<&'routes CloudRoute>, DeploymentError> {
    routes.iter().filter(|route| route.destination == destination).at_most_one().map_err(|_| refuse(network, format!("multiple native routes claim {destination}")))
}

async fn scoped(api: &CloudRoutes<'_>, members: &[VirtualMachine<'_>]) -> Result<bool, DeploymentError> {
    for member in members {
        if !api.scope_instance(*member, None).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn next_hop(api: &CloudRoutes<'_>, environment: &Environment, network: &Name, route: &StaticRoute, state: &EnvironmentState) -> Result<NextHop, DeploymentError> {
    let gateway = environment
        .networks
        .iter()
        .find(|declaration| declaration.name == *network)
        .into_iter()
        .flat_map(|declaration| &declaration.subnets)
        .filter(|subnet| subnet.machines.contains(&route.via))
        .exactly_one()
        .map_err(|_| refuse(network, format!("{} must belong to a single gateway subnet in the VPC", route.via)))?;
    let (_, subnet) = allocated(state, network, gateway.cidr)?;
    let machine = machine(environment, state, route.via.name())?;
    Ok(api.next_hop(machine, &subnet, route.to).await?)
}

fn machine<'scope>(environment: &'scope Environment, state: &'scope EnvironmentState, name: &Name) -> Result<VirtualMachine<'scope>, DeploymentError> {
    let declared = environment.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refuse(name, "no such subnet member is declared"))?;
    let allocation = state.servers.get(name).ok_or_else(|| refuse(name, "the subnet member has no native allocation"))?;
    let reference = allocation.id.as_deref().ok_or_else(|| refuse(name, "the subnet member has no native instance reference"))?;
    let (identity, zone) = match &declared.capacity {
        Capacity::Aws(_) => (allocation.immutable_id.as_deref().or(Some(reference)), None),
        Capacity::Azure(_) => (allocation.immutable_id.as_deref(), None),
        Capacity::Google(values) => (allocation.immutable_id.as_deref(), Some(values.zone.as_str())),
        _ => return Err(refuse(name, "the routing provider cannot use this machine")),
    };
    let identity = identity.ok_or_else(|| refuse(name, "the subnet member has no recorded immutable identity"))?;
    Ok(VirtualMachine { reference, identity, zone })
}
