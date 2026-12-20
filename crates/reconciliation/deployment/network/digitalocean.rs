use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use uuid::Uuid;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_document::network::vpc::{NetworkProvider, VirtualNetwork};
use zirbana_document::network::{Nat, Subnet};
use zirbana_state::unit::Revision;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::{Accounts, Provider};
use zirbana_vendors::network::digitalocean::{Account, NatGateway, NatPlacement, NatRequest};
use zirbana_vendors::network::{Instance, Outcome, RouteTarget, SubnetRoutes};

use super::{Network, Resource, label, receive, refuse, retained, routes};
use crate::DeploymentError;

// --- [OBSERVATIONS] --------------------------------------------------------------------

pub(super) async fn observe(backend: &Name, environment: &Environment, network: &VirtualNetwork, accounts: &Accounts) -> Result<BTreeMap<IpNet, Option<NatGateway>>, DeploymentError> {
    let Some(NetworkProvider::Digitalocean { credential, region, .. }) = &network.provider else {
        network.subnets.iter().all(|subnet| subnet.nat.is_none()).ok_or_else(|| refuse(&network.name, "the declared provider has no NAT deployment path"))?;
        return Ok(BTreeMap::new());
    };
    let gateways = network.subnets.iter().filter_map(|subnet| subnet.nat.as_ref().map(|nat| (subnet.cidr, nat)));
    let api = if gateways.clone().next().is_none() { return Ok(BTreeMap::new()) } else { Account::connect(&accounts.scope(credential.as_ref()), network.name.as_ref())? };
    let nat = if gateways.clone().any(|(_, desired)| desired.existing.is_none()) { api.nat_gateways().await? } else { Vec::new() };
    stream::iter(gateways)
        .then(async |(cidr, desired)| {
            let found = match desired.existing.as_deref() {
                Some(id) => api.nat(uuid(&network.name, id)?).await?,
                None => {
                    let name = gateway_label(backend, environment, &network.name, cidr)?;
                    nat.iter()
                        .filter(|gateway| gateway.name == name.as_ref() && gateway.region == *region)
                        .at_most_one()
                        .map_err(|_| refuse(&network.name, format!("{cidr} matches multiple native NAT gateways")))?
                        .cloned()
                }
            };
            Ok::<_, DeploymentError>((cidr, found))
        })
        .try_collect()
        .await
}

// --- [RECONCILIATION] ------------------------------------------------------------------

pub(super) async fn reconcile(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts,
    planned: &BTreeMap<Name, Network>,
    revision: Revision,
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for network in &environment.networks {
        let Some(NetworkProvider::Digitalocean { credential, region, .. }) = &network.provider else { continue };
        let report = planned.get(&network.name).ok_or_else(|| refuse(&network.name, "no network policy observations were recorded"))?;
        if report.policies.nat.is_empty() {
            continue;
        }
        let scope = accounts.scope(credential.as_ref());
        let api = Account::connect(&scope, network.name.as_ref())?;
        let parent = vpc(claim.state(), &network.name)?;
        for subnet in &network.subnets {
            let Some(desired) = &subnet.nat else { continue };
            let applied = async {
                let request = Gateway { name: gateway_label(backend, environment, &network.name, subnet.cidr)?, network: &network.name, region, subnet, desired };
                let operation = Resource { network: &network.name, revision, target: OperationTarget::Nat { network: network.name.clone(), subnet: subnet.cidr } };
                let current = report.policies.nat.get(&subnet.cidr).cloned().flatten();
                let created = request.reconcile(&api, operation, &parent, current, claim).await?;
                request.route(&scope, revision, &parent, report, &created, claim).await
            }
            .await;
            keep(&mut failures, &network.name, applied)?;
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))
}

struct Gateway<'desired> {
    name: Name,
    network: &'desired Name,
    region: &'desired str,
    subnet: &'desired Subnet,
    desired: &'desired Nat,
}

impl Gateway<'_> {
    async fn reconcile(
        &self,
        api: &Account,
        operation: Resource<'_>,
        parent: &Instance,
        current: Option<NatGateway>,
        claim: &mut Claim<'_>,
    ) -> Result<NatGateway, DeploymentError> {
        let name = current.as_ref().filter(|_| self.desired.existing.is_some()).map_or(self.name.as_ref(), |current| current.name.as_str()).to_owned();
        let desired = self.desired(claim.state(), parent, &name, current.as_ref())?;
        let (acquisition, gateway) = operation.acquire(
            current,
            self.desired.existing.is_some(),
            Provider::Digitalocean,
            |gateway| gateway.id.to_string(),
            (async |_| api.create_nat(&desired).await.map(Outcome::Ready), async |_| Ok(zirbana_vendors::compute::lifecycle::Completion::Pending)),
            claim,
        ).await?;
        if !gateway.attached(desired.placement) || gateway.region != self.region || desired.egress.is_some_and(|ip| gateway.public_ip().is_some_and(|found| found != ip)) {
            return Err(operation.refuse("the native NAT gateway belongs to another location, subnet or fixed address"));
        }
        let (id, gateway) = if !(gateway.active() && gateway.size != desired.size) { (acquisition, gateway) } else {
            let id = match (acquisition.action, claim.state().journal().get(&acquisition).and_then(Operation::outcome)) {
                (_, Some(OperationOutcome::Rejected { reason })) => return Err(operation.refuse(reason)),
                (OperationAction::Resize, None) => acquisition,
                (OperationAction::Create, None) => {
                    receive(claim, &acquisition, gateway.id.to_string(), &gateway).await?;
                    return Err(operation.refuse("the created NAT gateway has a different capacity"));
                }
                _ => {
                    let observed = NatRequest { size: gateway.size, ..desired.clone() };
                    operation.settle(&acquisition, gateway.id.to_string(), &gateway, gateway.ready(&observed), claim).await?;
                    let resized = operation.operation(OperationAction::Resize);
                    claim.state().journal().get(&resized).and_then(Operation::outcome).is_none().ok_or_else(|| operation.refuse("the gateway changed after this revision resized it"))?;
                    claim.intend(&resized, Timestamp::now(), None).await?;
                    resized
                }
            };
            receive(claim, &id, gateway.id.to_string(), &gateway).await?;
            (id, api.resize_nat(&gateway, desired.size, desired.timeouts).await?)
        };
        operation.settle(&id, gateway.id.to_string(), &gateway, gateway.ready(&desired), claim).await?;
        Ok(gateway)
    }

    fn desired<'request>(&'request self, state: &Snapshot, parent: &Instance, name: &'request str, current: Option<&NatGateway>) -> Result<NatRequest<'request>, DeploymentError> {
        let uplink = self.desired.uplink.map_or(self.subnet.cidr, IpNet::V4);
        let segment = segment(state, self.network, uplink)?;
        let vpc = uuid(self.network, &parent.id)?;
        let subnet = Some(uuid(self.network, &segment.id)?);
        let default_gateway = self.desired.existing.is_some()
            && current.is_some_and(|gateway| {
                gateway.attachments.iter().any(|attachment| {
                    let placement = attachment.placement;
                    placement.vpc == vpc && placement.subnet == subnet && placement.default_gateway
                })
            });
        Ok(NatRequest {
            name,
            region: self.region,
            size: self.desired.size.or_else(|| current.map(|current| current.size)).ok_or_else(|| refuse(self.network, "a new NAT gateway requires capacity"))?,
            placement: NatPlacement { vpc, subnet, default_gateway },
            egress: self.desired.address,
            timeouts: Default::default(),
        })
    }

    async fn route(
        &self,
        accounts: &Accounts,
        revision: Revision,
        parent: &Instance,
        planned: &Network,
        gateway: &NatGateway,
        claim: &mut Claim<'_>,
    ) -> Result<(), DeploymentError> {
        let native = segment(claim.state(), self.network, self.subnet.cidr)?;
        let api = SubnetRoutes::digitalocean(accounts, &parent.id, &native.id)?;
        let current = api.observe().await?;
        let destination = Ipv4Net::default();
        let target = OperationTarget::SubnetRoute { network: self.network.clone(), subnet: self.subnet.cidr, destination: IpNet::V4(destination) };
        let found = routes::own(&current, destination, self.network)?;
        let prior = planned.routes.get(&self.subnet.cidr).map(|routes| routes::own(routes, destination, self.network)).transpose()?.flatten();
        (found == prior).ok_or_else(|| refuse(self.network, "the subnet default route changed after planning"))?;
        let targets = BTreeSet::from([RouteTarget::NatGateway(gateway.id)]);
        let inherited = current.iter().filter(|route| route.destination_cidr == destination && route.modifiable != Some(true));
        let inherited = inherited.map(|route| &route.target_urns).eq([&targets]);
        if found.is_none() && inherited { Ok(()) } else { routes::reconcile(&api, (revision, target), destination, found, &targets, self.network, claim).await }
    }
}

pub(super) async fn repair(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts,
    claim: &mut Claim<'_>,
    id: &OperationId,
) -> Result<bool, DeploymentError> {
    let Some(held) = claim.state().journal().get(id).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let Some(NativeReceipt::ProviderAllocation { identity, .. }) = held.receipts().last() else { return Ok(false) };
    match &id.target {
        OperationTarget::Nat { network, subnet } => {
            let Some(declared) = environment.networks.iter().find(|declared| declared.name == *network) else { return Ok(false) };
            let Some(NetworkProvider::Digitalocean { credential, region, .. }) = &declared.provider else { return Ok(false) };
            let Some(subnet) = declared.subnets.iter().find(|item| item.cidr == *subnet) else { return Ok(false) };
            let Some(desired) = &subnet.nat else { return Ok(false) };
            let account = Account::connect(&accounts.scope(credential.as_ref()), network.as_ref())?;
            let Some(found) = account.nat(uuid(network, identity)?).await? else { return Ok(false) };
            let parent = vpc(claim.state(), network)?;
            let request = Gateway { name: gateway_label(backend, environment, network, subnet.cidr)?, network, region, subnet, desired };
            let name = if desired.existing.is_some() { found.name.as_str() } else { request.name.as_ref() };
            let desired = request.desired(claim.state(), &parent, name, Some(&found))?;
            let desired = match id.action {
                OperationAction::Adopt => NatRequest { size: found.size, ..desired },
                _ => desired,
            };
            if found.ready(&desired) { receive(claim, id, found.id.to_string(), &found).await? } else { return Ok(false) }
        }
        _ => return Ok(false),
    }
    claim.finish(id, OperationOutcome::Applied, Timestamp::now()).await?;
    Ok(true)
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

fn vpc(state: &Snapshot, network: &Name) -> Result<Instance, DeploymentError> {
    retained::<Instance>(state, &OperationTarget::VirtualNetwork(network.clone()))?.filter(|instance| instance.ready).ok_or_else(|| refuse(network, "no ready VPC receipt was recorded"))
}

fn segment(state: &Snapshot, network: &Name, subnet: IpNet) -> Result<Instance, DeploymentError> {
    retained::<Instance>(state, &OperationTarget::Subnet { network: network.clone(), subnet })?
        .filter(|instance| instance.ready)
        .ok_or_else(|| refuse(network, format!("no ready receipt was recorded for subnet {subnet}")))
}

fn uuid(network: &Name, value: &str) -> Result<Uuid, DeploymentError> { value.parse().map_err(|error| refuse(network, format!("the native DigitalOcean identity {value} is invalid: {error}"))) }

fn gateway_label(backend: &Name, environment: &Environment, network: &Name, cidr: IpNet) -> Result<Name, DeploymentError> {
    label(format_args!("{backend}/{}/nat/{network}/{cidr}", environment.id.name())).parse().map_err(|error| refuse(network, format!("the NAT name is invalid: {error}")))
}

fn keep(failures: &mut Vec<(Name, DeploymentError)>, name: &Name, result: Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    match result {
        Err(error @ DeploymentError::Store(_)) => Err(error),
        Err(error) => {
            failures.push((name.clone(), error));
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}
