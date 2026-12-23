use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::network::{Nat, Provider, Subnet, Vpc};
use zirbana_accounts::{Progress, ProviderError};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_virtual_networks::nat_gateways::digitalocean::NatGateways;
use zirbana_virtual_networks::nat_gateways::{NatGateway, NatSpec, Placement, TimeoutSeconds};
use zirbana_virtual_networks::routes::digitalocean::{Routes, Target};
use zirbana_virtual_networks::{Outcome, networks};

use super::{Network, Resource, label, receive, refuse, retained, routes};
use crate::DeploymentError;
use crate::accounts::Accounts;

// --- [OBSERVATIONS] --------------------------------------------------------------------

pub(super) async fn observe(backend: &Name, environment: &Environment, network: &Vpc, accounts: &Accounts) -> Result<BTreeMap<IpNet, Option<NatGateway>>, DeploymentError> {
    let Some(Provider::Digitalocean { credential, region, .. }) = &network.provider else {
        network.subnets.iter().all(|subnet| subnet.nat.is_none()).ok_or_else(|| refuse(&network.name, "the declared provider has no NAT deployment path"))?;
        return Ok(BTreeMap::new());
    };
    let gateways = network.subnets.iter().filter_map(|subnet| subnet.nat.as_ref().map(|nat| (subnet.cidr, nat)));
    let api =
        if gateways.clone().next().is_none() { return Ok(BTreeMap::new()) } else { NatGateways { client: accounts.scope(credential.as_ref()).digitalocean(&network.name)?, region: region.clone() } };
    let nat = if gateways.clone().any(|(_, desired)| desired.existing.is_none()) { api.list().await? } else { Vec::new() };
    stream::iter(gateways)
        .then(async |(cidr, desired)| {
            let found = match desired.existing.as_deref() {
                Some(id) => api.read(id).await?,
                None => matching(&nat, &network.name, cidr, &gateway_label(backend, environment, &network.name, cidr)?)?.cloned(),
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
        let Some(Provider::Digitalocean { credential, region, .. }) = &network.provider else { continue };
        let report = planned.get(&network.name).ok_or_else(|| refuse(&network.name, "no network policy observations were recorded"))?;
        if report.policies.nat.is_empty() {
            continue;
        }
        let scope = accounts.scope(credential.as_ref());
        let api = NatGateways { client: scope.digitalocean(&network.name)?, region: region.clone() };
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
    async fn reconcile(&self, api: &NatGateways, operation: Resource<'_>, parent: &networks::Network, current: Option<NatGateway>, claim: &mut Claim<'_>) -> Result<NatGateway, DeploymentError> {
        let existing = self.desired.existing.is_some();
        let created = current.is_none();
        let name = current.as_ref().filter(|_| existing).map_or(self.name.as_ref(), |current| current.name.as_str()).to_owned();
        let desired = match current.as_ref() {
            Some(observed) => {
                let desired = self.desired(claim.state(), parent, &name, Some(observed))?;
                self.compatible(&operation, observed, &desired)?;
                Some(desired)
            }
            None if existing => None,
            None => Some(self.desired(claim.state(), parent, &name, None)?),
        };
        let (acquisition, gateway) = operation
            .acquire(
                current,
                existing,
                zirbana_accounts::Provider::Digitalocean,
                |gateway| gateway.id.clone(),
                (
                    async |_| match desired.as_ref() {
                        Some(desired) => api.create(desired).await.map(Outcome::Ready),
                        None => Err(ProviderError::configuration(zirbana_accounts::Provider::Digitalocean, self.network, "a new NAT gateway requires capacity")),
                    },
                    async |_| Ok(Progress::Pending),
                ),
                claim,
            )
            .await?;
        let desired = match desired {
            Some(desired) => desired,
            None => self.desired(claim.state(), parent, &name, Some(&gateway))?,
        };
        if created && let Err(error) = self.compatible(&operation, &gateway, &desired) {
            receive(claim, &acquisition, gateway.id.clone(), &gateway).await?;
            return Err(error);
        }
        let (id, gateway) = if gateway.is_active() && gateway.size != desired.size {
            let id = match (acquisition.action, claim.state().journal().get(&acquisition).and_then(Operation::outcome)) {
                (_, Some(OperationOutcome::Rejected { reason })) => return Err(operation.refuse(reason)),
                (OperationAction::Resize, None) => {
                    receive(claim, &acquisition, gateway.id.clone(), &gateway).await?;
                    acquisition
                }
                (OperationAction::Create, None) => {
                    receive(claim, &acquisition, gateway.id.clone(), &gateway).await?;
                    return Err(operation.refuse("the created NAT gateway has a different capacity"));
                }
                _ => {
                    let observed = NatSpec { size: gateway.size, ..desired.clone() };
                    operation.settle(&acquisition, gateway.id.clone(), &gateway, gateway.matches(&observed), claim).await?;
                    let resized = operation.operation(OperationAction::Resize);
                    claim.state().journal().get(&resized).and_then(Operation::outcome).is_none().ok_or_else(|| operation.refuse("the gateway changed after this revision resized it"))?;
                    claim.dispatch(&resized, Timestamp::now(), None, allocation(&gateway)?).await?;
                    resized
                }
            };
            (id, api.update(&gateway, desired.size, desired.timeouts).await?)
        } else {
            (acquisition, gateway)
        };
        operation.settle(&id, gateway.id.clone(), &gateway, gateway.matches(&desired), claim).await?;
        Ok(gateway)
    }

    fn compatible(&self, operation: &Resource<'_>, gateway: &NatGateway, desired: &NatSpec) -> Result<(), DeploymentError> {
        (gateway.is_placed(&desired.placement) && gateway.region == self.region && desired.public_ip.zip(gateway.public_ip()).is_none_or(|(ip, found)| ip == found))
            .ok_or_else(|| operation.refuse("the native NAT gateway belongs to another location, subnet or fixed address"))
    }

    fn desired(&self, state: &Snapshot, parent: &networks::Network, name: &str, current: Option<&NatGateway>) -> Result<NatSpec, DeploymentError> {
        let uplink = self.desired.uplink.map_or(self.subnet.cidr, IpNet::V4);
        let segment = segment(state, self.network, uplink)?;
        let placement = Placement { network: parent.id.clone(), subnet: Some(segment.id), default_gateway: true };
        let default_gateway = self.desired.existing.is_some() && current.is_some_and(|gateway| gateway.placements.contains(&placement));
        Ok(NatSpec {
            name: name.to_owned(),
            size: self.desired.size.or_else(|| current.map(|current| current.size)).ok_or_else(|| refuse(self.network, "a new NAT gateway requires capacity"))?,
            placement: Placement { default_gateway, ..placement },
            public_ip: self.desired.address,
            timeouts: TimeoutSeconds::default(),
        })
    }

    async fn route(&self, accounts: &Accounts, revision: Revision, parent: &networks::Network, planned: &Network, gateway: &NatGateway, claim: &mut Claim<'_>) -> Result<(), DeploymentError> {
        let native = segment(claim.state(), self.network, self.subnet.cidr)?;
        let api = Routes::new(accounts.digitalocean(self.network)?, &parent.id, &native.id)?;
        let current = api.list().await?;
        let destination = Ipv4Net::default();
        let target = OperationTarget::SubnetRoute { network: self.network.clone(), subnet: self.subnet.cidr, destination: IpNet::V4(destination) };
        let found = routes::own(&current, destination, self.network)?;
        let prior = planned.routes.get(&self.subnet.cidr).map(|routes| routes::own(routes, destination, self.network)).transpose()?.flatten();
        (found == prior).ok_or_else(|| refuse(self.network, "the subnet default route changed after planning"))?;
        let targets = BTreeSet::from([Target::NatGateway(uuid(self.network, &gateway.id)?)]);
        let inherited = current.iter().filter(|route| route.destination == destination && route.modifiable != Some(true));
        let inherited = inherited.map(|route| &route.targets).eq([&targets]);
        if found.is_none() && inherited { Ok(()) } else { routes::reconcile(&api, (revision, target), destination, found, &targets, self.network, claim).await }
    }
}

pub(super) async fn repair(backend: &Name, environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_>, id: &OperationId) -> Result<bool, DeploymentError> {
    if !matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Resize) {
        return Ok(false);
    }
    let Some(held) = claim.state().journal().get(id).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let OperationTarget::Nat { network, subnet } = &id.target else { return Ok(false) };
    let Some(declared) = environment.networks.iter().find(|declared| declared.name == *network) else { return Ok(false) };
    let Some(Provider::Digitalocean { credential, region, .. }) = &declared.provider else { return Ok(false) };
    let Some(subnet) = declared.subnets.iter().find(|item| item.cidr == *subnet) else { return Ok(false) };
    let Some(nat) = &subnet.nat else { return Ok(false) };
    if (id.action == OperationAction::Create && nat.existing.is_some()) || (id.action == OperationAction::Adopt && nat.existing.is_none()) {
        return Ok(false);
    }
    let account = NatGateways { client: accounts.scope(credential.as_ref()).digitalocean(network)?, region: region.clone() };
    let name = gateway_label(backend, environment, network, subnet.cidr)?;
    let recorded = held.receipts().iter().rev().find_map(|receipt| match receipt {
        NativeReceipt::ProviderAllocation { identity, .. } => Some(identity.as_str()),
        _ => None,
    });
    let found = match (recorded, id.action, nat.existing.as_deref()) {
        (Some(identity), _, _) | (None, OperationAction::Adopt, Some(identity)) => account.read(identity).await?,
        (None, OperationAction::Create, None) => {
            let gateways = account.list().await?;
            matching(&gateways, network, subnet.cidr, &name)?.cloned()
        }
        _ => return Ok(false),
    };
    let Some(found) = found else { return Ok(false) };
    let parent = vpc(claim.state(), network)?;
    let request = Gateway { name, network, region, subnet, desired: nat };
    let label = if nat.existing.is_some() { found.name.as_str() } else { request.name.as_ref() };
    let desired = request.desired(claim.state(), &parent, label, Some(&found))?;
    let desired = match id.action {
        OperationAction::Adopt => NatSpec { size: found.size, ..desired },
        _ => desired,
    };
    if !found.matches(&desired) {
        return Ok(false);
    }
    claim.complete(id, allocation(&found)?, Timestamp::now()).await?;
    Ok(true)
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

fn vpc(state: &Snapshot, network: &Name) -> Result<networks::Network, DeploymentError> {
    retained::<networks::Network>(state, &OperationTarget::VirtualNetwork(network.clone()))?.filter(|instance| instance.ready).ok_or_else(|| refuse(network, "no ready VPC receipt was recorded"))
}

fn segment(state: &Snapshot, network: &Name, subnet: IpNet) -> Result<networks::Network, DeploymentError> {
    retained::<networks::Network>(state, &OperationTarget::Subnet { network: network.clone(), subnet })?
        .filter(|instance| instance.ready)
        .ok_or_else(|| refuse(network, format!("no ready receipt was recorded for subnet {subnet}")))
}

fn matching<'nat>(gateways: &'nat [NatGateway], network: &Name, cidr: IpNet, name: &Name) -> Result<Option<&'nat NatGateway>, DeploymentError> {
    gateways.iter().filter(|gateway| gateway.name == name.as_ref()).at_most_one().map_err(|_| refuse(network, format!("{cidr} matches multiple native NAT gateways")))
}

fn allocation(evidence: &NatGateway) -> Result<NativeReceipt, DeploymentError> { Ok(NativeReceipt::ProviderAllocation { identity: evidence.id.clone(), receipt: serde_json::to_value(evidence)? }) }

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
