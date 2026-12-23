use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::network::{StaticRoute, Subnet};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_vendors::account::{Accounts, Provider};
use zirbana_vendors::compute::lifecycle::Completion;
use zirbana_vendors::network::{Attachment, CloudRoute, CloudRoutes, Instance, NextHop, Outcome, RouteTable, Scope, VirtualMachine};

use super::{Network, Resource, completed, latest, ownership, provider_operation, refuse, retained};
use crate::DeploymentError;

mod gateway;

// --- [RECONCILIATION] ------------------------------------------------------------------

pub(crate) async fn reconcile_cloud_routes(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, Attachment>,
    revision: Revision,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    gateway::ec2(backend, environment, accounts, attachments, revision, true, claim).await?;
    let mut failures = Vec::new();
    for network in &environment.networks {
        let owner = ownership(backend, environment, network);
        let Some(vpc) = Scope::new(accounts, network, &owner).filter(|vpc| vpc.provider() != Provider::Digitalocean) else { continue };
        let Some(report) = planned.get(&network.name) else { continue };
        let peer_routes = if vpc.provider() == Provider::Aws && network.subnets.iter().any(|subnet| !subnet.machines.is_empty()) {
            match super::peering::routes(environment, network, claim.state()) {
                Ok(routes) => routes,
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => {
                    failures.push((network.name.clone(), error));
                    continue;
                }
            }
        } else {
            BTreeMap::new()
        };
        for subnet in network.subnets.iter().filter(|subnet| {
            !subnet.routes.is_empty()
                || !subnet.machines.is_empty() && !peer_routes.is_empty()
                || report.cloud_routes.get(&subnet.cidr).is_some_and(|table| table.routes.iter().any(|route| route.managed))
        }) {
            let result = async {
                let (parent, actual) = allocated(claim.state(), &network.name, subnet.cidr)?;
                let segment = vpc.subnet(&parent, subnet);
                let api = segment.cloud_routes(&actual).ok_or_else(|| refuse(&network.name, "subnet routing is unavailable"))?;
                let attached = subnet.machines.iter().all(|machine| attachments.get(machine.name()).is_some_and(|value| value.vpc == parent.id && value.subnet == actual.id));
                attached.ok_or_else(|| refuse(&network.name, format!("subnet {} has a machine outside its native attachment", subnet.cidr)))?;
                let observed = api.observe().await?;
                let unchanged = match (report.subnets.get(&subnet.cidr), report.cloud_routes.get(&subnet.cidr)) {
                    (Some(prior), None) if prior.as_ref().is_none_or(|prior| !prior.ready && prior.identity == actual.identity) =>
                        observed.managed.is_none() && observed.attached.is_none() && observed.routes.is_empty(),
                    (Some(Some(prior)), Some(routes)) => prior.identity == actual.identity && routes == &observed,
                    _ => false,
                };
                unchanged.ok_or_else(|| refuse(&network.name, format!("routes of {} changed after planning", subnet.cidr)))?;
                let mut journal = Journal { network: &network.name, revision, claim };
                let peers = if subnet.machines.is_empty() { BTreeMap::new() } else { peer_routes.clone() };
                Box::pin(reconcile(&api, environment, subnet, &actual.identity, observed, peers, &mut journal)).await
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
    gateway::ec2(backend, environment, accounts, attachments, revision, false, claim).await
}

async fn reconcile(
    api: &CloudRoutes<'_>,
    environment: &Environment,
    subnet: &Subnet,
    subnet_identity: &str,
    snapshot: RouteTable,
    mut desired: BTreeMap<IpNet, NextHop>,
    journal: &mut Journal<'_, '_, '_>,
) -> Result<(), DeploymentError> {
    let RouteTable { managed, attached, routes, inherited } = snapshot;
    let network = journal.network;
    let prefix = subnet.cidr;
    for route in &subnet.routes {
        let std::collections::btree_map::Entry::Vacant(slot) = desired.entry(route.to) else {
            return Err(refuse(network, format!("static route {} conflicts with the declared peering", route.to)));
        };
        slot.insert(next_hop(api, environment, network, route, journal.claim.state()).await?);
    }
    let table_target = OperationTarget::SubnetRouteTable { network: network.clone(), subnet: prefix };
    let attachment_target = OperationTarget::SubnetRouteAttachment { network: network.clone(), subnet: prefix };
    let table = if api.scoped_to_instances() {
        None
    } else {
        let preserved = match &attached {
            Some(held) => managed.as_ref().is_some_and(|table| table.id.eq_ignore_ascii_case(&held.table)),
            None => inherited.iter().all(|route| desired.contains_key(route)),
        };
        preserved.ok_or_else(|| refuse(network, "the subnet's existing route table or inherited routes would be replaced"))?;
        Some(journal.converge((api, table_target), OperationAction::Create, false, managed, |table| (&table.identity, table.ready), async |request| Ok(api.create_table(request).await?)).await?)
    };
    for route in routes.iter().filter(|route| route.managed && !desired.contains_key(&route.destination)) {
        let target = OperationTarget::SubnetRoute { network: network.clone(), subnet: prefix, destination: route.destination };
        (!inherited.contains(&route.destination)).ok_or_else(|| refuse(network, format!("removing {} would drop an inherited route", route.destination)))?;
        let Some((_, held)) = latest(journal.claim.state(), &target).filter(|(_, held)| owns(held, &route.identity)) else {
            return Err(refuse(network, format!("{target} has no recorded owner")));
        };
        retained::<CloudRoute>(journal.claim.state(), &target)?
            .is_some_and(|recorded| recorded.next_hop == route.next_hop && recorded.version == route.version)
            .ok_or_else(|| refuse(network, format!("{target} changed since the latest native receipt")))?;
        let attempt = journal.resume(api, &target, OperationAction::Retire).await?.unwrap_or(OperationId { revision: journal.revision, target, action: OperationAction::Retire });
        (held.outcome() == Some(&OperationOutcome::Applied) || journal.claim.state().journal().get(&attempt).is_some()).ok_or_else(|| refuse(network, format!("{} needs repair", attempt.target)))?;
        let request = journal.begin(&attempt).await?;
        journal.claim.receive(&attempt, evidence(&route.identity, route)?).await?;
        let requested = api.reconcile(table.as_ref(), route.destination, None, Some(route), request).await?;
        completed(journal.claim, &attempt, network, requested).await?.is_none().ok_or_else(|| refuse(network, format!("{} remains visible after removal", attempt.target)))?;
        journal.claim.complete(&attempt, NativeReceipt::Removed, Timestamp::now()).await?;
    }
    let applies = !desired.is_empty();
    for (destination, next_hop) in desired {
        let target = OperationTarget::SubnetRoute { network: network.clone(), subnet: prefix, destination };
        let current = find_route(&routes, destination, network)?.cloned();
        current.as_ref().is_none_or(|route| route.managed).ok_or_else(|| refuse(network, format!("another owner holds route {destination}")))?;
        journal
            .converge(
                (api, target),
                OperationAction::Create,
                api.scoped_to_instances(),
                current.clone(),
                |route| (&route.identity, route.ready && route.next_hop.as_ref() == Some(&next_hop)),
                async |attempt| match api.reconcile(table.as_ref(), destination, Some(&next_hop), current.as_ref(), attempt).await? {
                    Outcome::Ready(Some(route)) => Ok(Outcome::Ready(route)),
                    Outcome::Ready(None) => Err(refuse(network, format!("route {destination} has no native observation"))),
                    Outcome::Pending { resource, receipt } => Ok(Outcome::Pending { resource, receipt }),
                },
            )
            .await?;
    }
    match table {
        Some(table) if applies || attached.is_some() => {
            let correct = |held: &zirbana_vendors::network::TableAttachment| held.ready && held.table.eq_ignore_ascii_case(&table.id);
            journal
                .converge((api, attachment_target), OperationAction::Attach, false, attached, |held| (&held.identity, correct(held)), async |request| Ok(api.attach_table(&table, request).await?))
                .await?;
        }
        None if applies => {
            let machines = subnet.machines.iter().map(|member| machine(environment, journal.claim.state(), member.name())).collect::<Result<Vec<_>, _>>()?;
            let active = scoped(api, &machines).await?;
            let observed = latest(journal.claim.state(), &attachment_target)
                .filter(|(id, held)| !(id.action == OperationAction::Retire && held.outcome() == Some(&OperationOutcome::Applied)))
                .map(|_| subnet_identity);
            let attempt = match journal.resume(api, &attachment_target, OperationAction::Attach).await? {
                Some(attempt) => Some(attempt),
                None => journal.operation(&attachment_target, observed, active, OperationAction::Attach, false)?,
            };
            if let Some(attempt) = attempt {
                let request = journal.begin(&attempt).await?;
                if !active {
                    for member in &subnet.machines {
                        let requested = api.scope_instance(machine(environment, journal.claim.state(), member.name())?, Some((true, request))).await?;
                        completed(journal.claim, &attempt, network, requested).await?.ok_or_else(|| refuse(network, format!("{} has no native subnet selector", member.name())))?;
                    }
                }
                journal.claim.complete(&attempt, evidence(subnet_identity, &prefix)?, Timestamp::now()).await?;
            }
        }
        _ => (),
    }
    Ok(())
}

// --- [RECOVERY] ------------------------------------------------------------------------

pub(crate) async fn repair(backend: &Name, environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_>, operation: &OperationId) -> Result<bool, DeploymentError> {
    if let OperationTarget::Gateway(machine) = &operation.target {
        return gateway::repair(backend, environment, accounts, claim, operation, machine.name()).await;
    }
    let (network, prefix) = match &operation.target {
        OperationTarget::SubnetRouteTable { network, subnet } | OperationTarget::SubnetRouteAttachment { network, subnet } | OperationTarget::SubnetRoute { network, subnet, .. } => (network, *subnet),
        _ => return Ok(false),
    };
    let declared = environment.networks.iter().find(|declaration| declaration.name == *network);
    let Some((declared, subnet)) = declared.and_then(|declaration| declaration.subnets.iter().find(|subnet| subnet.cidr == prefix).map(|subnet| (declaration, subnet))) else { return Ok(false) };
    let owner = ownership(backend, environment, declared);
    let Some(vpc) = Scope::new(accounts, declared, &owner).filter(|vpc| vpc.provider() != Provider::Digitalocean) else { return Ok(false) };
    let (parent, actual) = allocated(claim.state(), network, prefix)?;
    let segment = vpc.subnet(&parent, subnet);
    let Some(api) = segment.cloud_routes(&actual) else { return Ok(false) };
    let Some(held) = claim.state().journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    if let Some((_, receipt)) = provider_operation(held)?
        && api.status(&receipt).await? == Completion::Pending
    {
        return Ok(false);
    }
    let observed = api.observe().await?;
    if let (OperationAction::Retire, OperationTarget::SubnetRoute { destination, .. }) = (&operation.action, &operation.target) {
        match (held.receipts().last(), find_route(&observed.routes, *destination, network)?) {
            (Some(NativeReceipt::ProviderAllocation { .. } | NativeReceipt::ProviderOperation { .. } | NativeReceipt::Removed), None) => {
                claim.complete(operation, NativeReceipt::Removed, Timestamp::now()).await?;
                return Ok(true);
            }
            _ => return Ok(false),
        }
    }
    if operation.action == OperationAction::Retire {
        return Ok(false);
    }
    let receipt = match &operation.target {
        OperationTarget::SubnetRouteTable { .. } => observed.managed.filter(|table| table.ready).map(|table| evidence(&table.identity, &table)).transpose()?,
        OperationTarget::SubnetRouteAttachment { .. } if api.scoped_to_instances() => {
            let members = subnet.machines.iter().map(|member| machine(environment, claim.state(), member.name())).collect::<Result<Vec<_>, _>>()?;
            scoped(&api, &members).await?.then(|| evidence(&actual.identity, &prefix)).transpose()?
        }
        OperationTarget::SubnetRouteAttachment { .. } => observed
            .attached
            .filter(|known| known.ready && observed.managed.as_ref().is_some_and(|table| table.ready && table.id.eq_ignore_ascii_case(&known.table)))
            .map(|known| evidence(&known.identity, &known))
            .transpose()?,
        OperationTarget::SubnetRoute { destination, .. } => {
            let desired = match subnet.routes.iter().find(|route| route.to == *destination) {
                Some(wanted) => next_hop(&api, environment, network, wanted, claim.state()).await?,
                None if vpc.provider() == Provider::Aws && !subnet.machines.is_empty() => {
                    let Some(desired) = super::peering::routes(environment, declared, claim.state())?.remove(destination) else { return Ok(false) };
                    desired
                }
                None => return Ok(false),
            };
            find_route(&observed.routes, *destination, network)?
                .filter(|route| route.managed && route.ready && route.next_hop.as_ref() == Some(&desired))
                .map(|route| evidence(&route.identity, route))
                .transpose()?
        }
        _ => None,
    };
    let Some(receipt) = receipt else { return Ok(false) };
    let NativeReceipt::ProviderAllocation { identity, .. } = &receipt else { return Ok(false) };
    if owns(held, identity) {
        claim.complete(operation, receipt, Timestamp::now()).await?;
        Ok(true)
    } else {
        Ok(false)
    }
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

struct Journal<'network, 'apply, 'store> {
    network: &'network Name,
    revision: Revision,
    claim: &'apply mut Claim<'store>,
}

impl Journal<'_, '_, '_> {
    fn operation(&self, target: &OperationTarget, observed: Option<&str>, desired: bool, initial: OperationAction, replay: bool) -> Result<Option<OperationId>, DeploymentError> {
        let operation = |action| Some(OperationId { revision: self.revision, target: target.clone(), action });
        match (latest(self.claim.state(), target), observed) {
            (Some((id, held)), _) if id.action == OperationAction::Retire && held.outcome().is_none() => Err(refuse(self.network, format!("{target} has an unsettled retirement"))),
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
        (api, target): (&CloudRoutes<'_>, OperationTarget),
        initial: OperationAction,
        replay: bool,
        observed: Option<T>,
        inspect: impl Fn(&T) -> (&str, bool),
        request: impl AsyncFnOnce(Uuid) -> Result<Outcome<T>, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let current = observed.as_ref().map(&inspect);
        let operation = match self.resume(api, &target, initial).await? {
            Some(id) => Some(id),
            None => self.operation(&target, current.map(|(identity, _)| identity), current.is_some_and(|(_, ready)| ready), initial, replay)?,
        };
        let result = match operation {
            None => observed.ok_or_else(|| refuse(self.network, format!("{target} has no native evidence")))?,
            Some(operation) => {
                let attempt = self.begin(&operation).await?;
                let value = match observed {
                    Some(value) if inspect(&value).1 => value,
                    _ => {
                        let requested = request(attempt).await?;
                        completed(self.claim, &operation, self.network, requested).await?
                    }
                };
                let (identity, ready) = inspect(&value);
                let resource = Resource { network: self.network, revision: self.revision, target };
                resource.settle(&operation, identity.to_owned(), &value, ready, self.claim).await?;
                value
            }
        };
        Ok(result)
    }

    async fn resume(&self, api: &CloudRoutes<'_>, target: &OperationTarget, initial: OperationAction) -> Result<Option<OperationId>, DeploymentError> {
        let Some((id, held)) = latest(self.claim.state(), target).filter(|(_, held)| held.outcome().is_none()) else { return Ok(None) };
        let Some((resource, receipt)) = provider_operation(held)? else { return Ok(None) };
        (id.action == initial || id.action == OperationAction::Replace && matches!(initial, OperationAction::Create | OperationAction::Attach))
            .ok_or_else(|| refuse(self.network, format!("{target} has a different pending provider operation")))?;
        match api.status(&receipt).await? {
            Completion::Pending => Err(refuse(self.network, format!("{target} is awaiting provider operation {receipt} for {resource}"))),
            Completion::Finished | Completion::Expired => Ok(Some(id.clone())),
        }
    }

    async fn begin(&mut self, operation: &OperationId) -> Result<Uuid, DeploymentError> { Ok(self.claim.intend(operation, Timestamp::now(), None).await?) }
}

fn owns(held: &Operation, identity: &str) -> bool {
    match held.receipts().last() {
        Some(NativeReceipt::ProviderAllocation { identity: recorded, .. }) => recorded == identity,
        Some(NativeReceipt::ProviderOperation { .. }) | None => held.outcome().is_none(),
        Some(_) => false,
    }
}

fn evidence(identity: &str, value: &impl Serialize) -> Result<NativeReceipt, DeploymentError> {
    Ok(NativeReceipt::ProviderAllocation { identity: identity.to_owned(), receipt: serde_json::to_value(value)? })
}

fn allocated(state: &Snapshot, network: &Name, subnet: IpNet) -> Result<(Instance, Instance), DeploymentError> {
    let read = |target| retained::<Instance>(state, &target)?.filter(|native| native.ready).ok_or_else(|| refuse(network, format!("{target} has no ready native allocation")));
    Ok((read(OperationTarget::VirtualNetwork(network.clone()))?, read(OperationTarget::Subnet { network: network.clone(), subnet })?))
}

fn find_route<'routes>(routes: &'routes BTreeSet<CloudRoute>, destination: IpNet, network: &Name) -> Result<Option<&'routes CloudRoute>, DeploymentError> {
    routes.iter().filter(|route| route.destination == destination).at_most_one().map_err(|_| refuse(network, format!("multiple native routes claim {destination}")))
}

async fn scoped(api: &CloudRoutes<'_>, members: &[VirtualMachine<'_>]) -> Result<bool, DeploymentError> {
    for member in members {
        match api.scope_instance(*member, None).await? {
            Outcome::Ready(true) => (),
            Outcome::Ready(false) => return Ok(false),
            Outcome::Pending { resource, receipt } =>
                return Err(DeploymentError::Vendors(zirbana_vendors::VendorsError::Incomplete { provider: Provider::Google, resource: format!("{resource} ({receipt})") })),
        }
    }
    Ok(true)
}

async fn next_hop(api: &CloudRoutes<'_>, environment: &Environment, network: &Name, route: &StaticRoute, state: &Snapshot) -> Result<NextHop, DeploymentError> {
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

fn machine<'scope>(environment: &'scope Environment, state: &'scope Snapshot, name: &Name) -> Result<VirtualMachine<'scope>, DeploymentError> {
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
