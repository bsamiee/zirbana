use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Origin, Segment};

use super::data::Stored;
use super::discovery::Inputs;
use super::observation::Runtime;
use super::report::{Effect, Outcome, Reason, Settlement, Target};
use super::{protected, unavailable};
use crate::DeploymentError;
use crate::accounts::compute::AssetDetails;
use crate::ingress::{dns, edge};
use crate::network::{ADOPTED, Topology};
use crate::state::{ORIGIN, Snapshot};
use crate::storage::AssetWork;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn undeclared(state: &Snapshot, named: &Environment, declares: impl Fn(&Address) -> bool) -> Vec<Address> {
    let is_protected = |address: &Address| state.record(address).and_then(|record| record.standing.as_ref()).is_some_and(|request| request.protected);
    let stays = |address: &Address| crate::hosted::is_managed(state, address) || state.services.home(address).is_some() || is_protected(address);
    let network = |name: &Name| named.networks.iter().find(|network| network.id.name() == name && network.provider.is_some());
    let subnet = |name: &Name, cidr| network(name).and_then(|network| network.subnets.iter().find(|held| held.cidr == cidr));
    let is_current = |address: &Address| match address.segments() {
        [Segment::Network(name)] => network(name).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr)] => subnet(name, *cidr).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr), Segment::Gateway] => subnet(name, *cidr).is_some_and(|held| held.nat.is_some()),
        [Segment::Network(left), Segment::Peering(right)] => network(left).zip(network(right)).is_some_and(|(first, second)| first.peers.contains(&second.id) || second.peers.contains(&first.id)),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => named.assets().any(|asset| asset.address() == *address),
        [Segment::Zone(_)] => dns::adopted(named).any(|(zone, ..)| zone == *address),
        [Segment::Zone(_), Segment::Tunnel] => edge::tunnels(named).contains_key(address),
        [Segment::Machine(_), ..] | [Segment::App(_), Segment::Process(_)] => true,
        [owner, Segment::Runtime | Segment::Release | Segment::Ingress] => !stays(address) || declares(&owner.clone().into()),
        _ => !stays(address) || declares(address),
    };
    state.records.iter().filter(|(address, record)| !record.is_vacant() && !is_current(address)).map(|(address, _)| address.clone()).collect()
}

impl Inputs<'_> {
    pub(super) const fn topology(&self) -> Topology<'_> { Topology { backend: &self.operator.document.backend, environment: &self.recorded, accounts: &self.accounts } }

    pub(super) async fn objects(
        &self,
        state: &Snapshot,
        machines: &BTreeMap<Name, Runtime>,
        data: &BTreeSet<String>,
        bound: NonZero<usize>,
    ) -> Result<(Vec<(Target, Effect)>, Vec<Outcome>), DeploymentError> {
        let kept = |target: Address, reason: String| Outcome { target: Target::Resource(target), settlement: Settlement::Kept(Reason::Stated(reason)) };
        let undeclared = undeclared(state, self.named, |address| self.desired.declared.contains(address)).into_iter().filter(|address| !state.is_borrowed(address));
        let undeclared = undeclared.map(|address| Ok((self.is_default_subnet(state, &address)?, address))).collect::<Result<Vec<_>, DeploymentError>>()?;
        let (defaults, leaving): (Vec<_>, Vec<_>) = undeclared.into_iter().partition(|(is_default, _)| *is_default);
        let defaults = defaults.into_iter().map(|(_, address)| address).collect::<BTreeSet<_>>();
        let mut waiting = leaving.into_iter().map(|(_, address)| (address.segments().len(), address)).into_group_map().into_iter().collect::<BTreeMap<_, _>>();
        let (mut effects, mut outcomes) = (BTreeMap::new(), Vec::new());
        while let Some((_, targets)) = waiting.pop_last() {
            let beside = effects.keys().chain(waiting.values().flatten()).chain(&defaults).cloned().collect();
            let (free, needed) = self.free(state, targets, &beside);
            outcomes.extend(needed);
            let read = stream::iter(&free).map(async |target| (target.clone(), self.effect(state, machines, target, data).await)).buffered(bound.get()).collect::<Vec<_>>().await;
            for (target, effect) in read {
                match DeploymentError::contained(effect)? {
                    Ok(Ok(effect)) => drop(effects.insert(target, effect)),
                    Ok(Err(reason)) => outcomes.push((target.clone(), kept(target, reason))),
                    Err(error) => outcomes.push((target.clone(), unavailable(Target::Resource(target), error))),
                }
            }
        }
        let (leaving, needed) = self.free(state, effects.keys().cloned().collect(), &defaults);
        outcomes.extend(needed);
        effects.retain(|target, _| leaving.contains(target));
        let retained = defaults.into_iter().filter(|subnet| !leaving.iter().any(|target| target.contains(subnet)));
        outcomes.extend(retained.map(|subnet| (subnet.clone(), kept(subnet, "the default subnet belongs to its network".to_owned()))));
        let unknown = data.iter().filter(|name| !leaving.iter().any(|target| target.to_string() == **name)).join(", ");
        unknown.is_empty().ok_or_else(|| DeploymentError::Destination {
            name: unknown,
            reason: format!("only retained data can be selected for deletion. Retained resources include {}", outcomes.iter().map(|(target, _)| target).join(", ")),
        })?;
        Ok((effects.into_iter().map(|(target, effect)| (Target::Resource(target), effect)).collect(), outcomes.into_iter().map(|(_, outcome)| outcome).collect()))
    }

    fn free(&self, state: &Snapshot, mut leaving: Vec<Address>, beside: &BTreeSet<Address>) -> (Vec<Address>, Vec<(Address, Outcome)>) {
        let (retiring, mut needed) = (self.retiring(), Vec::new());
        let stranded = |leaving: &[Address]| {
            let left = leaving.iter().chain(beside).chain(&retiring).collect::<Vec<_>>();
            leaving.iter().enumerate().find_map(|(position, target)| Some((position, consumer(state, target, &left)?)))
        };
        while let Some((position, consumer)) = stranded(&leaving) {
            let target = leaving.swap_remove(position);
            needed.push((target.clone(), Outcome { target: Target::Resource(target), settlement: Settlement::Kept(Reason::Stated(format!("{consumer} needs it"))) }));
        }
        (leaving, needed)
    }

    async fn effect(&self, state: &Snapshot, machines: &BTreeMap<Name, Runtime>, target: &Address, data: &BTreeSet<String>) -> Result<Result<Effect, String>, DeploymentError> {
        let is_named = data.contains(&target.to_string());
        if let Some(held) = state.protection(target) {
            return Ok(Err(protected(held)));
        }
        if state.record(target).is_none_or(|record| record.standing.is_none()) {
            return Ok(Err("the provider has not confirmed its creation or adoption".to_owned()));
        }
        if target.kind() != Kind::Disk && !is_named && is_adopted(state, target)? {
            return Ok(Err(format!("this environment adopted it. Name `{target}` to delete it")));
        }
        let stored = Stored::find(state, target, &self.desired.declared, data);
        let is_data = stored.is_some() || matches!(target.segments(), [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] | [Segment::Instance(_), Segment::Runtime]);
        let (object, attached) = match target.segments() {
            _ if let Some(stored) = &stored => (stored.describe(state, &self.operator.project, machines).await?, None),
            [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => {
                let found = AssetWork::open(target, &self.recorded, &self.accounts, state).await?.look().await?;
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
            [Segment::Instance(_), Segment::Runtime] => (crate::hosted::find(&self.accounts, state, target).await?.map(|server| server.identity.id), None),
            [Segment::Zone(_)] => (dns::held(&self.accounts, state, target).await?.map(|(bound, _)| bound.zone().observed.to_string()), None),
            [Segment::Zone(_), Segment::Tunnel] => (edge::find(&self.recorded, &self.accounts, state, target).await?, None),
            _ => (self.topology().find(state, target).await?, None),
        };
        let retiring = self.retiring().iter().map(|machine| Ok(state.held(machine)?.map(|held| held.identity.id))).collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        Ok(match (object, attached) {
            (Some(_), Some(machine)) if !retiring.contains(&Some(machine.clone())) => Err(format!("it is attached to machine {machine}")),
            (Some(object), _) if is_data && !is_named => Err(format!("it holds data ({object}). Name `{target}` to delete it")),
            (object, _) => Ok(Effect::Object(object)),
        })
    }

    fn is_default_subnet(&self, state: &Snapshot, target: &Address) -> Result<bool, DeploymentError> {
        let [Segment::Network(network), Segment::Subnet(subnet)] = target.segments() else { return Ok(false) };
        let declared = self.recorded.networks.iter().filter(|held| held.id.name() == network).flat_map(|held| &held.subnets);
        Ok(!declared.into_iter().any(|held| held.cidr == *subnet && held.origin.id().is_some()) && is_adopted(state, target)?)
    }
}

fn consumer(state: &Snapshot, removed: &Address, leaving: &[&Address]) -> Option<Address> {
    let is_tracked = |address: &Address| {
        matches!(address.segments(), [_] | [Segment::Network(_), Segment::Subnet(_) | Segment::Peering(_)] | [.., Segment::Gateway | Segment::Tunnel] | [Segment::Instance(_), Segment::Runtime])
    };
    let is_left = |address: &Address| leaving.contains(&address) || !is_tracked(address) && leaving.iter().any(|held| held.contains(address));
    let mut staying = state.records.iter().filter(|(address, _)| !matches!(address.segments(), [.., Segment::Attachment] | [Segment::Route(_)]) && !is_left(address));
    staying.find(|(_, record)| record.standing.iter().chain(record.open()).any(|request| request.dependencies.contains(removed))).map(|(address, _)| address.clone())
}

fn is_adopted(state: &Snapshot, target: &Address) -> Result<bool, DeploymentError> {
    Ok(matches!(state.output(target, ORIGIN)?, Some(Origin::Adopt(_))) || state.output(target, ADOPTED)?.unwrap_or_default())
}
