use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_docker::Project;

use super::data::Stored;
use super::discovery::Runtime;
use super::report::{Effect, Location, Outcome, Target};
use super::{protected, unavailable};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::AssetDetails;
use crate::accounts::requirements::{Scope, required};
use crate::host::Host;
use crate::ingress::{dns, edge};
use crate::network::{ADOPTED, Topology};
use crate::state::{ORIGIN, Snapshot};
use crate::storage::AssetWork;

// --- [DISCOVERY] -----------------------------------------------------------------------

pub(crate) fn undeclared(state: &Snapshot, named: &Environment, declares: impl Fn(&Address) -> bool) -> Vec<Address> {
    let is_protected = |address: &Address| state.record(address).and_then(|record| record.standing.as_ref()).is_some_and(|request| request.protected);
    let stays = |address: &Address| crate::hosted::is_managed(state, address) || state.contents.record.home(address).is_some() || is_protected(address);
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
    let recorded = state.records.iter().filter(|(address, record)| !record.is_vacant() && !is_current(address)).map(|(address, _)| address.clone());
    recorded.collect()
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
    pub(super) const fn topology(&self) -> Topology<'_> { Topology { backend: self.backend, environment: self.recorded, accounts: self.accounts } }

    pub(super) async fn discover(
        &self,
        state: &Snapshot,
        (declared, machines): (&BTreeSet<Address>, &BTreeMap<Id<{ Kind::Machine }>, Runtime>),
        data: &BTreeSet<String>,
    ) -> Result<(Vec<(Target, Effect)>, Vec<Outcome>), DeploymentError> {
        let (mut effects, mut outcomes, mut defaults) = (Vec::new(), Vec::new(), Vec::new());
        let mut waiting = undeclared(state, self.named, |address| declared.contains(address))
            .into_iter()
            .filter(|address| !state.is_borrowed(address))
            .sorted_by_key(|address| address.segments().len())
            .collect::<Vec<_>>();
        while let Some(target) = waiting.pop() {
            if self.is_default_subnet(state, &target)? {
                defaults.push(target);
                continue;
            }
            if let Some(consumer) = self.consumer(state, &target, effects.iter().map(|(removed, _)| removed).chain(&waiting).chain(&defaults)) {
                outcomes.push(Outcome::Kept { target: Target::Resource(target), reason: format!("{consumer} needs it") });
                continue;
            }
            match self.effect(state, &target, (declared, machines), data).await {
                Ok(Ok(effect)) => effects.push((target, effect)),
                Ok(Err(reason)) => outcomes.push(Outcome::Kept { target: Target::Resource(target), reason }),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => outcomes.push(unavailable(Location::Native(Target::Resource(target)), error)),
            }
        }
        while let Some((position, consumer)) =
            effects.iter().enumerate().find_map(|(position, (target, _))| Some((position, self.consumer(state, target, effects.iter().map(|(leaving, _)| leaving).chain(&defaults))?)))
        {
            let (kept, _) = effects.swap_remove(position);
            outcomes.push(Outcome::Kept { target: Target::Resource(kept), reason: format!("{consumer} needs it") });
        }
        let retained = defaults.into_iter().filter(|subnet| !effects.iter().any(|(target, _)| target.contains(subnet)));
        outcomes.extend(retained.map(|target| Outcome::Kept { target: Target::Resource(target), reason: "the default subnet belongs to its network".to_owned() }));
        let unknown = data.iter().filter(|name| !effects.iter().any(|(target, _)| target.to_string() == **name)).join(", ");
        if !unknown.is_empty() {
            let reason = format!(
                "only retained data can be selected for deletion. Retained resources include {}",
                outcomes.iter().filter_map(|outcome| if let Outcome::Kept { target, .. } = outcome { Some(target) } else { None }).join(", ")
            );
            return Err(DeploymentError::Destination { name: unknown, reason });
        }
        Ok((effects.into_iter().map(|(target, effect)| (Target::Resource(target), effect)).collect(), outcomes))
    }

    async fn effect(
        &self,
        state: &Snapshot,
        target: &Address,
        (declared, machines): (&BTreeSet<Address>, &BTreeMap<Id<{ Kind::Machine }>, Runtime>),
        data: &BTreeSet<String>,
    ) -> Result<Result<Effect, String>, DeploymentError> {
        if let Some(held) = state.protection(target) {
            return Ok(Err(protected(held)));
        }
        if state.record(target).is_none_or(|record| record.standing.is_none()) {
            return Ok(Err("the provider has not confirmed its creation or adoption".to_owned()));
        }
        if target.kind() != Kind::Disk && !data.contains(&target.to_string()) && Self::is_adopted(state, target)? {
            return Ok(Err(format!("this environment adopted it. Name `{target}` to delete it")));
        }
        let stored = Stored::find(state, target, declared, data);
        let is_data = stored.is_some() || matches!(target.segments(), [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] | [Segment::Instance(_), Segment::Runtime]);
        let (resource, attached) = match target.segments() {
            _ if let Some(stored) = &stored => (stored.describe(state, self.project, machines).await?, None),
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
            [Segment::Zone(_)] => (dns::held(self.accounts, state, target).await?.map(|(bound, _)| bound.zone().observed.to_string()), None),
            [Segment::Zone(_), Segment::Tunnel] => (edge::find(self.recorded, self.accounts, state, target).await?, None),
            _ => (self.topology().find(state, target).await?, None),
        };
        Ok(match (resource, attached) {
            (Some(_), Some(machine)) if !self.is_retiring(state, &machine)? => Err(format!("it is attached to machine {machine}")),
            (Some(resource), _) if is_data && !data.contains(&target.to_string()) => Err(format!("it holds data ({resource}). Name `{target}` to delete it")),
            (resource, _) => Ok(Effect::Resource { resource }),
        })
    }

    fn consumer<'leaving>(&self, state: &Snapshot, removed: &Address, leaving: impl IntoIterator<Item = &'leaving Address>) -> Option<Address> {
        let retiring = self.named.retire_machines.iter().map(|request| Address::from(&request.machine));
        let leaving = leaving.into_iter().cloned().chain(retiring).chain([removed.clone()]).collect::<Vec<_>>();
        let is_tracked = |address: &Address| {
            matches!(address.segments(), [_] | [Segment::Network(_), Segment::Subnet(_) | Segment::Peering(_)] | [.., Segment::Gateway | Segment::Tunnel] | [Segment::Instance(_), Segment::Runtime])
        };
        let is_left = |address: &Address| leaving.contains(address) || !is_tracked(address) && leaving.iter().any(|held| held.contains(address));
        let stays = |address: &Address| !matches!(address.segments(), [.., Segment::Attachment] | [Segment::Route(_)]) && !is_left(address);
        let held = state.records.iter().filter(|(address, _)| stays(address));
        held.flat_map(|(address, record)| record.standing.iter().chain(record.open()).map(move |request| (address, request)))
            .find(|(_, request)| request.dependencies.contains(removed))
            .map(|(address, _)| address.clone())
    }

    fn is_retiring(&self, state: &Snapshot, native: &str) -> Result<bool, DeploymentError> {
        let held = self.named.retire_machines.iter().map(|request| Ok(state.held(&(&request.machine).into())?.is_some_and(|held| held.identity.id == native)));
        held.collect::<Result<Vec<_>, DeploymentError>>().map(|held| held.contains(&true))
    }

    fn is_default_subnet(&self, state: &Snapshot, target: &Address) -> Result<bool, DeploymentError> {
        let [Segment::Network(network), Segment::Subnet(subnet)] = target.segments() else { return Ok(false) };
        let stated = self.recorded.networks.iter().filter(|held| held.id.name() == network).flat_map(|held| &held.subnets).any(|held| held.cidr == *subnet && held.origin.id().is_some());
        Ok(!stated && Self::is_adopted(state, target)?)
    }

    fn is_adopted(state: &Snapshot, target: &Address) -> Result<bool, DeploymentError> {
        Ok(matches!(state.output(target, ORIGIN)?, Some(Origin::Adopt(_))) || state.output(target, ADOPTED)?.unwrap_or_default())
    }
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
