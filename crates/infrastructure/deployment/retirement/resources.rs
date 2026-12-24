use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::graph::Action;

use super::report::{Effect, Location, Outcome};
use super::unavailable;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::AssetDetails;
use crate::accounts::requirements::{Scope, required};
use crate::host::Host;
use crate::ingress::edge;
use crate::journal::OperationTarget;
use crate::machines::connections::Connections;
use crate::network::{ADOPTED, Topology};
use crate::state::{Claim, Snapshot};
use crate::storage::AssetWork;
use crate::suppliers::{Suppliers, change};

// --- [DISCOVERY] -----------------------------------------------------------------------

pub(crate) fn undeclared(state: &Snapshot, named: &Environment, hosted: &BTreeSet<Name>) -> Vec<Address> {
    let network = |name: &Name| named.networks.iter().find(|network| network.id.name() == name && network.provider.is_some());
    let subnet = |name: &Name, cidr| network(name).and_then(|network| network.subnets.iter().find(|held| held.cidr == cidr));
    let declared = |address: &Address| match address.segments() {
        [Segment::Network(name)] => network(name).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr)] => subnet(name, *cidr).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr), Segment::Gateway] => subnet(name, *cidr).is_some_and(|held| held.nat.is_some()),
        [Segment::Network(left), Segment::Peering(right)] => network(left).zip(network(right)).is_some_and(|(first, second)| first.peers.contains(&second.id) || second.peers.contains(&first.id)),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => named.assets().any(|asset| asset.address() == *address),
        [Segment::Zone(_), Segment::Tunnel] => edge::tunnels(named).contains_key(address),
        [Segment::Instance(name), Segment::Runtime] => hosted.contains(name) || !crate::hosted::is_managed(state, address),
        _ => true,
    };
    let recorded = state.records.iter().filter(|(address, record)| !record.is_vacant() && !declared(address)).map(|(address, _)| address.clone());
    recorded.sorted_by_key(rank).collect()
}

fn rank(address: &Address) -> u8 {
    match address.kind() {
        Kind::Tunnel => 0,
        Kind::Runtime => 1,
        Kind::Image | Kind::Snapshot => 2,
        Kind::Disk => 3,
        Kind::Address => 4,
        Kind::Peering => 5,
        Kind::Gateway => 6,
        Kind::Subnet => 7,
        _ => 8,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Resources<'recorded> {
    pub(super) project: &'recorded Project,
    pub(super) backend: &'recorded Name,
    pub(super) named: &'recorded Environment,
    pub(super) recorded: &'recorded Environment,
    pub(super) accounts: &'recorded Accounts,
}

impl Resources<'_> {
    const fn topology(&self) -> Topology<'_> { Topology { backend: self.backend, environment: self.recorded, accounts: self.accounts } }

    pub(super) async fn discover(&self, state: &Snapshot, hosted: &BTreeSet<Name>, data: &BTreeSet<String>) -> Result<(Vec<(OperationTarget, Effect)>, Vec<Outcome>), DeploymentError> {
        let (mut effects, mut outcomes, mut defaults) = (Vec::new(), Vec::new(), Vec::new());
        for target in undeclared(state, self.named, hosted) {
            if self.is_default_subnet(state, &target)? {
                defaults.push(target);
                continue;
            }
            match self.effect(state, &target, data, &outcomes).await {
                Ok(Ok(effect)) => effects.push((OperationTarget::Resource(target), effect)),
                Ok(Err(reason)) => outcomes.push(Outcome::Kept { target: OperationTarget::Resource(target), reason }),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => outcomes.push(unavailable(Location::Native(OperationTarget::Resource(target)), error)),
            }
        }
        let retained = defaults.into_iter().filter(|subnet| !effects.iter().any(|(target, _)| matches!(target, OperationTarget::Resource(target) if target.contains(subnet))));
        outcomes.extend(retained.map(|target| Outcome::Kept { target: OperationTarget::Resource(target), reason: "the default subnet belongs to its network".to_owned() }));
        let unknown = data.iter().filter(|name| !effects.iter().any(|(target, _)| target.to_string() == **name)).join(", ");
        if !unknown.is_empty() {
            let reason = format!(
                "only retained data can be selected for deletion. Retained resources include {}",
                outcomes.iter().filter_map(|outcome| if let Outcome::Kept { target, .. } = outcome { Some(target) } else { None }).join(", ")
            );
            return Err(DeploymentError::Destination { name: unknown, reason });
        }
        Ok((effects, outcomes))
    }

    async fn effect(&self, state: &Snapshot, target: &Address, data: &BTreeSet<String>, outcomes: &[Outcome]) -> Result<Result<Effect, String>, DeploymentError> {
        if state.record(target).is_none_or(|record| record.standing.is_none()) {
            return Ok(Err("the provider has not confirmed its creation or adoption".to_owned()));
        }
        if target.kind() != Kind::Disk && self.is_adopted(state, target)? {
            return Ok(Err("this environment did not create it".to_owned()));
        }
        if let Some(machine) = self.occupant(state, target) {
            return Ok(Err(format!("machine {machine} runs in it")));
        }
        let mut held = outcomes.iter().filter_map(|outcome| match outcome {
            Outcome::Kept { target: OperationTarget::Resource(retained), .. } | Outcome::Unavailable { location: Location::Native(OperationTarget::Resource(retained)), .. } => Some(retained),
            _ => None,
        });
        let is_data = matches!(target.segments(), [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] | [Segment::Instance(_), Segment::Runtime]);
        let (resource, attached) = match target.segments() {
            [Segment::Network(_)] if let Some(dependent) = held.find(|retained| depends_on(retained, target)) => return Ok(Err(format!("{dependent} remains"))),
            [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => {
                let found = AssetWork::open(target, self.recorded, self.accounts, state).await?.look().await?;
                if found.as_ref().is_some_and(|asset| matches!(asset.observed, AssetDetails::Address(_)) && asset.owner.is_none() && asset.identity.id == asset.identity.immutable) {
                    return Ok(Err("the provider cannot identify this address reservation for release".to_owned()));
                }
                let attached = found.as_ref().and_then(|found| found.observed.attachments().first()).map(|attached| attached.machine.clone());
                let described = found.map(|found| match found.observed {
                    AssetDetails::Address(address) => address.ip.map_or(found.identity.id, |ip| ip.to_string()),
                    AssetDetails::Disk(disk) => disk.bytes.map_or_else(|| found.identity.id.clone(), |bytes| format!("{} of {}", found.identity.id, bytesize::ByteSize(bytes))),
                    AssetDetails::Snapshot(_) | AssetDetails::Image(_) => found.identity.id,
                });
                (described, attached)
            }
            [Segment::Instance(_), Segment::Runtime] => (crate::hosted::find(self.accounts, state, target).await?.map(|server| server.identity.id), None),
            [Segment::Zone(_), Segment::Tunnel] => (edge::find(self.recorded, self.accounts, state, target).await?, None),
            _ => (self.topology().find(state, target).await?, None),
        };
        Ok(match (resource, attached) {
            (Some(_), Some(machine)) => Err(format!("it is attached to machine {machine}")),
            (Some(resource), None) if is_data && !data.contains(&target.to_string()) => Err(format!("it holds data ({resource}). Name `{target}` to delete it")),
            (resource, _) => Ok(Effect::Resource { resource }),
        })
    }

    fn occupant(&self, state: &Snapshot, target: &Address) -> Option<Name> {
        let retiring = |machine: &Id<{ Kind::Machine }>| self.named.retire_machines.iter().any(|request| request.machine == *machine);
        let subnets = self.recorded.networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)));
        let members = subnets.filter(|(network, subnet)| match target.segments() {
            [Segment::Network(name)] => network.id.name() == name,
            [Segment::Network(name), Segment::Subnet(prefix)] => network.id.name() == name && subnet.cidr == *prefix,
            _ => false,
        });
        let is_held = |machine: &&Id<{ Kind::Machine }>| state.record(&(*machine).into()).is_some_and(|record| !record.is_vacant()) && !retiring(machine);
        members.flat_map(|(_, subnet)| &subnet.machines).find(is_held).map(|machine| machine.name().clone())
    }

    fn is_default_subnet(&self, state: &Snapshot, target: &Address) -> Result<bool, DeploymentError> {
        let [Segment::Network(network), Segment::Subnet(subnet)] = target.segments() else { return Ok(false) };
        let stated = self.recorded.networks.iter().filter(|held| held.id.name() == network).flat_map(|held| &held.subnets).any(|held| held.cidr == *subnet && held.origin.id().is_some());
        Ok(!stated && self.is_adopted(state, target)?)
    }

    fn is_adopted(&self, state: &Snapshot, target: &Address) -> Result<bool, DeploymentError> {
        let is_borrowed = self.recorded.assets().any(|asset| asset.address() == *target && *asset.origin() != Origin::Create);
        Ok(is_borrowed || state.output(target, ADOPTED)?.unwrap_or_default())
    }

    pub(super) async fn remove(&self, address: Address, work: Value, claim: &Claim, connections: &Connections<'_>, dockers: &BTreeMap<Id<{ Kind::Machine }>, Docker>) -> Result<(), DeploymentError> {
        let suppliers = Suppliers { topology: self.topology(), connections, project: self.project, ingress: None, claim, dockers };
        suppliers.settle(change(&claim.state(), address, Action::Remove, work)).await
    }
}

fn depends_on(resource: &Address, target: &Address) -> bool {
    let is_peered = matches!((resource.segments(), target.segments()), ([Segment::Network(_), Segment::Peering(peer)], [Segment::Network(name)]) if peer == name);
    target.contains(resource) && resource.segments().len() == 2 || is_peered
}

pub(super) async fn accounts(document: &Document, named: &Environment, recorded: &Environment, state: &Snapshot, host: &Host) -> Result<Accounts, DeploymentError> {
    let databases = state.records.keys().filter_map(|address| if let [Segment::Instance(name), Segment::Runtime] = address.segments() { Some((name, address)) } else { None });
    let offerings = databases
        .filter_map(|(name, address)| {
            let configuration = crate::hosted::configuration(state, address).transpose()?;
            Some(configuration.map(|spec| (name, zirbana::hosting::HostedService::DigitaloceanPostgres(spec.provider))))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut wanted = required(document, recorded, Scope::Deploy(offerings.iter().map(|(name, offering)| (*name, offering)).collect()));
    wanted.extend(required(document, named, Scope::Access));
    let (held, _, native) = crate::inventory::load_inputs(document, recorded, wanted, host).await;
    Ok(Accounts::new(&held.names, native))
}
