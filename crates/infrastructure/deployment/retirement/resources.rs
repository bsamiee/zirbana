use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_accounts::Recorded;
use zirbana_docker::containers::is_running;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::POOLER;
use zirbana_provisioning::graph::Action;

use super::discovery::Inputs;
use super::observation::Runtime;
use super::report::{Effect, Outcome, ProviderImpact, Reason, Settlement, Target};
use super::{RemovalError, in_use, protected, unavailable};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{AssetDetails, deletes_boot_disk, is_ordered, provider};
use crate::ingress::{dns, edge};
use crate::machines::servers::{SCOPE, provider_scope, standing};
use crate::network::{ADOPTED, Topology};
use crate::ownership::unit;
use crate::release::Running;
use crate::services::{ServiceTarget, seaweedfs, valkey};
use crate::state::{ORIGIN, Snapshot};
use crate::storage::AssetWork;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Stored<'state> {
    instance: &'state Name,
    engine: ServiceEngine,
    name: &'state str,
    machine: Option<&'state Name>,
    is_leaving: bool,
    unselected: Vec<&'state Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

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
        let kept = |target: Address, reason: Reason| Outcome { target: Target::Resource(target), settlement: Settlement::Kept(reason) };
        let undeclared = undeclared(state, self.named, |address| self.declares(address)).into_iter().filter(|address| !state.is_borrowed(address));
        let undeclared = undeclared.map(|address| Ok((self.is_default_subnet(state, &address)?, address))).collect::<Result<Vec<_>, DeploymentError>>()?;
        let (defaults, others): (Vec<_>, Vec<_>) = undeclared.into_iter().partition(|(is_default, _)| *is_default);
        let defaults = defaults.into_iter().map(|(_, address)| address).collect::<BTreeSet<_>>();
        let mut waiting = others.into_iter().map(|(_, address)| (address.segments().len(), address)).into_group_map().into_iter().collect::<BTreeMap<_, _>>();
        let (mut effects, mut outcomes) = (BTreeMap::new(), Vec::new());
        while let Some((_, targets)) = waiting.pop_last() {
            let beside = effects.keys().chain(waiting.values().flatten()).chain(&defaults).cloned().collect();
            let (free, needed) = self.free(state, targets, &beside);
            outcomes.extend(needed);
            let read = stream::iter(&free).map(async |target| (target.clone(), self.effect(state, machines, target, data, bound).await)).buffered(bound.get()).collect::<Vec<_>>().await;
            for (target, effect) in read {
                match DeploymentError::contained(effect)? {
                    Ok(Ok(effect)) => drop(effects.insert(target, effect)),
                    Ok(Err(reason)) => outcomes.push(kept(target, reason)),
                    Err(error) => outcomes.push(unavailable(Target::Resource(target), error)),
                }
            }
        }
        let (leaving, needed) = self.free(state, effects.keys().cloned().collect(), &defaults);
        outcomes.extend(needed);
        effects.retain(|target, _| leaving.contains(target));
        let retained = defaults.into_iter().filter(|subnet| !leaving.iter().any(|target| target.contains(subnet)));
        outcomes.extend(retained.map(|subnet| kept(subnet, Reason::Stated("the default subnet belongs to its network".to_owned()))));
        let answered = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Kept(Reason::Unnamed(_)))).map(|outcome| outcome.target.to_string());
        let answered = answered.chain(leaving.iter().map(ToString::to_string)).collect::<BTreeSet<_>>();
        let unknown = data.difference(&answered).join(", ");
        unknown.is_empty().ok_or_else(|| DeploymentError::Destination {
            name: unknown,
            reason: format!("only retained data can be selected for deletion. Retained resources include {}", outcomes.iter().map(|outcome| &outcome.target).join(", ")),
        })?;
        Ok((effects.into_iter().map(|(target, effect)| (Target::Resource(target), effect)).collect(), outcomes))
    }

    fn free(&self, state: &Snapshot, mut leaving: Vec<Address>, beside: &BTreeSet<Address>) -> (Vec<Address>, Vec<Outcome>) {
        let (retiring, mut needed) = (self.retiring(), Vec::new());
        let stranded = |targets: &[Address]| {
            let left = targets.iter().chain(beside).chain(&retiring).collect::<Vec<_>>();
            targets.iter().enumerate().find_map(|(position, target)| Some((position, consumer(state, target, &left)?)))
        };
        while let Some((position, consumer)) = stranded(&leaving) {
            needed.push(Outcome { target: Target::Resource(leaving.swap_remove(position)), settlement: Settlement::Kept(Reason::Stated(format!("{consumer} needs it"))) });
        }
        (leaving, needed)
    }

    async fn effect(&self, state: &Snapshot, machines: &BTreeMap<Name, Runtime>, target: &Address, data: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Result<Effect, Reason>, DeploymentError> {
        let is_named = data.contains(&target.to_string());
        if let Some(held) = state.protection(target) {
            return Ok(Err(Reason::Stated(protected(held))));
        }
        if state.record(target).is_none_or(|record| record.standing.is_none()) {
            return Ok(Err(Reason::Stated("the provider has not confirmed its creation or adoption".to_owned())));
        }
        if target.kind() != Kind::Disk && !is_named && is_adopted(state, target)? {
            return Ok(Err(Reason::Stated(format!("this environment adopted it. Name `{target}` to delete it"))));
        }
        let stored = Stored::find(state, target, |address| self.declares(address), data);
        let is_data = stored.is_some() || matches!(target.segments(), [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] | [Segment::Instance(_), Segment::Runtime]);
        if is_named || !is_data {
            let kept = match DeploymentError::contained(self.unnamed(state, machines, target, data, bound).await)? {
                Err(error) if is_data => Some(format!("nobody can tell what else it holds: {}", Report::new(error))),
                answered => answered?,
            };
            if let Some(reason) = kept {
                return Ok(Err(Reason::Unnamed(reason)));
            }
        }
        let (object, attached) = match target.segments() {
            _ if let Some(stored) = &stored => (stored.describe(state, &self.operator.project, machines).await?, None),
            [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => {
                let found = AssetWork::open(target, &self.recorded, &self.accounts, state).await?.look().await?;
                if found.as_ref().is_some_and(|asset| matches!(asset.observed, AssetDetails::Address(_)) && asset.owner.is_none() && asset.identity.id == asset.identity.immutable) {
                    return Ok(Err(Reason::Stated("the provider cannot identify this address reservation for release".to_owned())));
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
            [Segment::Zone(_)] => (dns::held(&self.accounts, state, target).await?.map(|(zone, _)| zone.zone().observed.to_string()), None),
            [Segment::Zone(_), Segment::Tunnel] => (edge::find(&self.recorded, &self.accounts, state, target).await?, None),
            _ => (self.topology().find(state, target).await?, None),
        };
        let retiring = self.retiring().iter().map(|machine| Ok(state.held(machine)?.map(|held| held.identity.id))).collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        Ok(match (object, attached) {
            (Some(_), Some(machine)) if !retiring.contains(&Some(machine.clone())) => Err(Reason::Stated(format!("it is attached to machine {machine}"))),
            (Some(object), _) if is_data && !is_named => Err(Reason::Stated(format!("it holds data ({object}). Name `{target}` to delete it"))),
            (object, _) => Ok(Effect::Object(object)),
        })
    }

    pub(super) async fn unnamed(
        &self,
        state: &Snapshot,
        machines: &BTreeMap<Name, Runtime>,
        target: &Address,
        data: &BTreeSet<String>,
        bound: NonZero<usize>,
    ) -> Result<Option<String>, DeploymentError> {
        let ownership = |instance: &Address| state.services.instances.iter().find(|(name, held)| held.address(name) == *instance).and_then(|(_, held)| held.ownership.as_deref());
        let answered = match target.segments() {
            _ if let Some(stored) = Stored::find(state, target, |address| self.declares(address), data) => stored.others(state, &self.operator.project, machines, bound).await,
            [instance @ Segment::Instance(_), Segment::Runtime] => {
                let shares = ownership(&instance.clone().into()).into_iter().flat_map(|held| &held.shares).filter(|(_, owner)| data.contains(&owner.to_string()));
                crate::hosted::others(target, &shares.map(|(name, _)| name.as_str()).collect(), &self.accounts, state, bound).await
            }
            [Segment::Network(name)] => self.topology().others(state, target, name).await,
            [Segment::Zone(_)] => dns::others(&self.accounts, state, target).await,
            _ => Ok(BTreeSet::new()),
        };
        let others = answered?;
        Ok((!others.is_empty()).then(|| format!("it also holds {}, which nobody named", others.iter().join(", "))))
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
    let is_served = |needed: &BTreeSet<Address>| matches!(removed.segments(), [Segment::Instance(_), Segment::Runtime]) && removed.parent().is_some_and(|server| needed.contains(&server));
    let mut staying = state.records.iter().filter(|(address, _)| !matches!(address.segments(), [.., Segment::Attachment] | [Segment::Route(_)]) && !is_left(address));
    staying
        .find(|(_, record)| record.standing.iter().chain(record.open()).any(|request| request.dependencies.contains(removed) || is_served(&request.dependencies)))
        .map(|(address, _)| address.clone())
}

fn is_adopted(state: &Snapshot, target: &Address) -> Result<bool, DeploymentError> {
    Ok(matches!(state.output(target, ORIGIN)?, Some(Origin::Adopt(_))) || state.output(target, ADOPTED)?.unwrap_or_default())
}

// --- [DATA]

impl<'state> Stored<'state> {
    pub(super) fn find(state: &'state Snapshot, owner: &Address, declares: impl Fn(&Address) -> bool, selected: &BTreeSet<String>) -> Option<Self> {
        let (instance, name) = state.services.home(owner)?;
        let ownership = state.services.instances.get(instance)?.ownership.as_deref()?;
        let machine = state.volumes.get(instance);
        let address = state.services.address(instance);
        let is_leaving = machine.is_some() && !declares(&address) && state.protection(&address).is_none();
        let unselected = ownership.shares.values().filter(|share| !selected.contains(&share.to_string())).collect();
        Some(Self { instance, engine: ownership.engine, name, machine, is_leaving, unselected })
    }

    fn docker<'runtime>(&self, machines: &'runtime BTreeMap<Name, Runtime>) -> Result<Option<&'runtime Docker>, RemovalError> {
        self.machine.map(|name| machines.get(name).map(|runtime| &runtime.docker).ok_or_else(|| RemovalError::refused(format!("machine:{name} holds it and was not reached")))).transpose()
    }

    pub(super) async fn describe(&self, state: &Snapshot, project: &Project, machines: &BTreeMap<Name, Runtime>) -> Result<Option<String>, DeploymentError> {
        let volume = project.container_name(self.instance);
        match self.docker(machines)? {
            Some(docker) if self.is_leaving => Ok(docker.volume(&volume).await?.map(|held| format!("volume {}", held.name))),
            _ => Ok(Some(format!("{} of {}", self.name, state.services.address(self.instance)))),
        }
    }

    async fn others(&self, state: &Snapshot, project: &Project, machines: &BTreeMap<Name, Runtime>, bound: NonZero<usize>) -> Result<BTreeSet<String>, DeploymentError> {
        let Some(docker) = self.docker(machines)?.filter(|_| self.is_leaving) else { return Ok(BTreeSet::new()) };
        let (server, stored) = (project.container_name(self.instance), state.services.stored(self.instance)?);
        let Some(volume) = docker.volume(&server).await? else { return Ok(BTreeSet::new()) };
        stored.instance.volume_conflict(&server, Some(&volume)).map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
        let unasked =
            || RemovalError::refused(format!("{server} does not run, and gave no answer for this volume when it last stopped. To find out, declare its server and apply, then remove it again"));
        let names = match docker.container(&server).await? {
            Some(held) if is_running(&held) => ServiceTarget { docker, project, stored, bound }.unrecorded().await?,
            held => stored.instance.unrecorded.as_ref().filter(|answer| answer.answers(&volume, held.as_ref())).ok_or_else(unasked)?.names.clone(),
        };
        Ok(self.unselected.iter().map(ToString::to_string).chain(names).collect())
    }

    pub(super) async fn dispose(&self, state: &Snapshot, (project, accounts): (&Project, &Accounts), machines: &BTreeMap<Name, Runtime>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let Some(docker) = self.docker(machines)? else { return crate::hosted::dispose(&state.services.address(self.instance), self.name, accounts, state, bound).await };
        if self.is_leaving {
            docker.stop_and_remove(&unit(project, self.instance, Some(POOLER))?).await?;
            let arrived = self.others(state, project, machines, bound).await?;
            arrived.is_empty().ok_or_else(|| RemovalError::refused(format!("it also holds {}, which nobody named", arrived.iter().join(", "))))?;
            docker.stop_and_remove(&unit(project, self.instance, None)?).await?;
            return Ok(docker.remove_volume(&project.container_name(self.instance)).await?);
        }
        let target = ServiceTarget { docker, project, stored: state.services.stored(self.instance)?, bound };
        match self.engine {
            ServiceEngine::Postgres => Ok(target.postgres()?.drop_database(self.name, &crate::services::postgres::role_names(self.name)).await?),
            ServiceEngine::Seaweedfs => seaweedfs::dispose(target, self.name).await,
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::dispose(target, self.name).await,
            engine => Err(RemovalError::refused(format!("{engine} keeps no data that can be selected")).into()),
        }
    }

    pub(super) fn forget(&self, next: &mut Snapshot) {
        let address = next.services.address(self.instance);
        if self.is_leaving {
            next.services.instances.remove(self.instance);
            next.volumes.remove(self.instance);
            next.records.retain(|held, _| !address.contains(held));
        } else if let Some(held) = next.services.instances.get_mut(self.instance) {
            held.ownership.iter_mut().for_each(|ownership| drop(ownership.shares.remove(self.name)));
            let roles = crate::services::postgres::role_names(self.name);
            held.shares.retain(|login, _| login != self.name && roles.iter().all(|role| role != login));
        }
    }
}

// --- [MACHINES]

pub(super) async fn retirable(request: &Retirement, accounts: &Accounts, state: &Snapshot) -> Result<ProviderImpact, DeploymentError> {
    let Retirement { machine, capacity, storage, .. } = request;
    state.protection(&machine.into()).map_or(Ok(()), |held| Err(RemovalError::refused(protected(held))))?;
    let (target, origin) = owned(request, state)?;
    let provider = provider(capacity).filter(|_| !is_ordered(capacity)).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let volumes = state.volumes.iter().filter(|(_, on)| *on == machine.name()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
    let account = accounts.compute(capacity, None).await?;
    let standing = standing(account.machines(), &target).await?;
    if let Some(instance) = &standing {
        (!serves(request, state, origin)? && !crate::ingress::occupied(state, machine)?).ok_or_else(in_use)?;
        match storage {
            StorageDisposition::Retain if deletes_boot_disk(capacity) => Err(RemovalError::refused("the provider deletes the root disk when retiring this machine")),
            StorageDisposition::Delete if !volumes.is_empty() => Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", ")))),
            _ => account.machines().owns(instance, target.owner).ok_or_else(unmatched),
        }?;
    }
    Ok(ProviderImpact { provider, id: target.identity.id, immutable_id: target.identity.immutable, storage: *storage, volumes, power: standing.map(|instance| instance.observed.power) })
}

pub(super) fn is_retired(request: &Retirement, state: &Snapshot) -> bool {
    let vacant = state.record(&(&request.machine).into()).filter(|record| record.is_vacant()).and_then(|record| record.latest.as_ref());
    vacant.is_some_and(|latest| latest.action == Action::Remove && matches!(latest.outcome, Some(Ok(_))))
}

fn serves(request: &Retirement, state: &Snapshot, origin: Timestamp) -> Result<bool, DeploymentError> {
    let running = state.releasing().filter(|held| held.ended.unwrap_or(held.at) >= origin).filter_map(|held| Running::read(held).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(running.iter().any(|running| running.on(request.machine.name()).next().is_some()))
}

fn owned(Retirement { machine, capacity, provider_id, .. }: &Retirement, state: &Snapshot) -> Result<(Recorded, Timestamp), DeploymentError> {
    let address = Address::from(machine);
    let acquired = state.record(&address).and_then(|record| record.standing.as_ref()).ok_or_else(unmatched)?.at;
    let held = state.held(&address)?.filter(|held| held.owner.is_some() && held.identity.id == provider_id.as_ref()).ok_or_else(unmatched)?;
    let is_here = state.output::<Value>(&address, SCOPE)? == Some(provider_scope(capacity)?);
    Ok(is_here.then_some((held, acquired)).ok_or_else(unmatched)?)
}

fn unmatched() -> RemovalError { RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location") }
