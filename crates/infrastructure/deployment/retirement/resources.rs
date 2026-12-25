use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::{Observation, Recorded, is_same};
use zirbana_compute::disks::check_exclusive;
use zirbana_compute::machines::{Machine, MachineDisk, PowerState};
use zirbana_provisioning::record::Record;

use super::data::holds_data;
use super::discovery::Inputs;
use super::observation::Runtime;
use super::report::{Allocation, Effect, Outcome, ProviderImpact, Reason, Settlement, Target};
use super::{RemovalError, in_use, protected};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{AssetDetails, provider, retention};
use crate::ingress::{dns, edge};
use crate::machines::servers::{SCOPE, provider_scope, standing};
use crate::network::Topology;
use crate::release::Running;
use crate::state::Snapshot;
use crate::storage::AssetWork;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub(crate) fn undeclared(state: &Snapshot, named: &Environment, declares: impl Fn(&Address) -> bool) -> Vec<Address> {
    let stays = |address: &Address| holds_data(state, address) || state.record(address).is_some_and(Record::is_protected);
    let network = |name: &Name| named.networks.iter().find(|network| network.id.name() == name && network.provider.is_some());
    let subnet = |name: &Name, cidr| network(name).and_then(|network| network.subnets.iter().find(|held| held.cidr == cidr));
    let is_current = |address: &Address| match address.segments() {
        [Segment::Network(name)] => network(name).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr)] => subnet(name, *cidr).is_some(),
        [Segment::Network(name), Segment::Subnet(cidr), Segment::Gateway] => subnet(name, *cidr).is_some_and(|held| held.nat.is_some()),
        [Segment::Network(left), Segment::Peering(right)] => network(left).zip(network(right)).is_some_and(|(first, second)| first.peers.contains(&second.id) || second.peers.contains(&first.id)),
        [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => named.assets().any(|asset| asset.address() == *address),
        [Segment::Zone(_)] => dns::declared(named).any(|(zone, ..)| zone == *address),
        [Segment::Zone(_), Segment::Tunnel] => edge::tunnels(named).contains_key(address),
        [Segment::Machine(_), ..] | [Segment::App(_), Segment::Process(_)] => true,
        [Segment::Route(_)] => declares(address),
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
        let undeclared = undeclared(state, self.named, |address| self.declares(address)).into_iter().filter(|address| address.kind() != Kind::Route && !state.is_borrowed(address));
        let placed = state.stored().flat_map(|(name, on)| {
            let (address, held, has_left) = (state.services.address(name), state.services.instances.get(name), self.has_left(on));
            let shares = held.filter(|_| has_left).and_then(|held| held.ownership.as_deref()).into_iter().flat_map(|held| held.shares.values().cloned());
            shares.chain((has_left || !self.declares(&address)).then(|| address.child(Segment::Runtime)))
        });
        let undeclared = undeclared.chain(placed.filter(|named| data.contains(&named.to_string()))).collect::<BTreeSet<_>>();
        let defaults = undeclared.iter().map(|address| Ok(state.is_default(address)?.then(|| address.clone()))).filter_map(Result::transpose);
        let defaults = defaults.collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        let judged = (&undeclared - &defaults).into_iter().map(|target| {
            Ok(match self.refusal(state, &target, data.contains(&target.to_string()))? {
                Some(reason) => Either::Right(Outcome::kept(target, reason)),
                None => Either::Left(target),
            })
        });
        let (open, settled): (BTreeSet<_>, Vec<_>) = judged.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition_map(core::convert::identity);
        let (asked, needed) = self.free(state, open, &defaults);
        let reading = stream::iter(&asked).map(async |target| (target.clone(), self.effect(state, machines, target, data, bound).await));
        let read = reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().map(|(target, effect)| {
            Ok(match DeploymentError::contained(effect)? {
                Ok(Ok(effect)) => Either::Left((target, effect)),
                Ok(Err(reason)) => Either::Right((target, Settlement::Kept(reason))),
                Err(error) => Either::Right((target, Settlement::unavailable(error))),
            })
        });
        let (effects, refused): (BTreeMap<_, _>, Vec<_>) = read.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition_map(core::convert::identity);
        let (leaving, stranded) = self.free(state, effects.keys().cloned().collect(), &defaults);
        let gone = &(&leaving | &defaults) | &self.retiring();
        let refused = refused.into_iter().map(|(target, settlement)| {
            let others = consumer(state, &target, &(&gone | &BTreeSet::from([target.clone()])));
            let settlement = others.map_or(settlement, |consumer| Settlement::Kept(needed_by(&consumer)));
            Outcome { target: Target::Resource(target), settlement }
        });
        let retained = defaults.into_iter().filter(|subnet| !leaving.iter().any(|target| target.contains(subnet)));
        let retained = retained.map(|subnet| Outcome::kept(subnet, Reason::Stated("the default subnet belongs to its network".to_owned())));
        let absent = state.records.iter().filter(|(address, record)| record.removed().is_some() && data.contains(&address.to_string()));
        let absent = absent.map(|(address, _)| Outcome { target: Target::Resource(address.clone()), settlement: Settlement::Absent });
        let outcomes = settled.into_iter().chain(needed).chain(refused).chain(stranded).chain(retained).chain(absent).collect::<Vec<_>>();
        let answered = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Absent | Settlement::Unavailable(_) | Settlement::Kept(Reason::Unnamed(_))));
        let answered = answered.map(|outcome| outcome.target.to_string()).chain(leaving.iter().map(ToString::to_string)).collect::<BTreeSet<_>>();
        let unknown = data.difference(&answered).collect::<Vec<_>>();
        unknown.is_empty().ok_or_else(|| {
            let (chosen, others): (Vec<_>, Vec<_>) = outcomes.iter().partition(|outcome| unknown.contains(&&outcome.target.to_string()));
            let reasons = chosen.into_iter().format_with("", |outcome, out| out(&format_args!(". It {outcome}")));
            let stored = others.into_iter().map(|outcome| &outcome.target).format(", ");
            DeploymentError::Destination { name: unknown.iter().join(", "), reason: format!("only retained data can be selected for deletion{reasons}. Retained resources include {stored}") }
        })?;
        Ok((effects.into_iter().filter(|(target, _)| leaving.contains(target)).map(|(target, effect)| (Target::Resource(target), effect)).collect(), outcomes))
    }

    fn free(&self, state: &Snapshot, targets: BTreeSet<Address>, beside: &BTreeSet<Address>) -> (BTreeSet<Address>, Vec<Outcome>) {
        let leaving = targets.iter().chain(beside).cloned().chain(self.retiring()).collect::<BTreeSet<_>>();
        let (free, needed): (BTreeSet<_>, Vec<_>) = targets.into_iter().partition_map(|target| match consumer(state, &target, &leaving) {
            None => Either::Left(target),
            Some(_) if self.is_abandoned(state, &target) => Either::Left(target),
            Some(consumer) => Either::Right(Outcome::kept(target, needed_by(&consumer))),
        });
        match needed.as_slice() {
            [] => (free, needed),
            _ => {
                let (free, further) = self.free(state, free, beside);
                (free, iter::chain(needed, further).collect())
            }
        }
    }

    fn refusal(&self, state: &Snapshot, target: &Address, is_named: bool) -> Result<Option<Reason>, DeploymentError> {
        let is_confirmed = self.server(state, target).is_some() || state.record(target).is_some_and(|record| record.standing.is_some());
        Ok(match self.protection(state, target) {
            Some(held) => Some(Reason::Protected(held.clone())),
            None if !is_confirmed => Some(Reason::Stated("the provider has not confirmed its creation or adoption".to_owned())),
            None if target.kind() != Kind::Disk && !is_named && state.is_adopted(target)? => Some(Reason::Stated(format!("this environment adopted it. Name `{target}` to delete it"))),
            None => None,
        })
    }

    async fn effect(&self, state: &Snapshot, machines: &BTreeMap<Name, Runtime>, target: &Address, data: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Result<Effect, Reason>, DeploymentError> {
        let (server, is_named) = (self.server(state, target), data.contains(&target.to_string()));
        let is_data = server.is_some() || holds_data(state, target);
        let asking = (server.is_none() && (is_named || !is_data)).then(|| Box::pin(self.unnamed(state, target, data, bound)));
        let looking = async {
            match &server {
                Some(server) => match server.unread(machines) {
                    None => Ok(Ok(server.describe(target, data, machines)?)),
                    Some(name) => {
                        let machine = crate::changes::machine(name, None);
                        Ok(Err(Reason::Unnamed(format!("{machine} left the definition and was not read. Run `destroy` once it answers, or forget both with `--delete {target} --delete {machine}`"))))
                    }
                },
                None => Box::pin(self.look(state, target)).await.map(|found| found.map(Effect::Object)),
            }
        };
        let (unnamed, found) = tokio::join!(OptionFuture::from(asking), looking);
        let unnamed = match DeploymentError::contained(unnamed.transpose())? {
            Err(error) if is_data => Some(format!("nobody can tell what else it holds: {}", Report::new(error))),
            answered => answered?.flatten(),
        };
        match unnamed {
            Some(reason) => Ok(Err(Reason::Unnamed(reason))),
            None => Ok(match found? {
                Ok(Effect::Object(Some(object))) if is_data && !is_named => Err(Reason::Stated(format!("it holds data ({object}). Name `{target}` to delete it"))),
                Ok(Effect::Abandoned(machine)) if !is_named => Err(Reason::Stated(format!("its data was on {machine}, which left the definition. Name `{target}` to forget it"))),
                found => found,
            }),
        }
    }

    // --- [OBJECTS]

    async fn look(&self, state: &Snapshot, target: &Address) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let held = state.removable(target)?;
        match target.segments() {
            [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => self.asset(state, target, held).await,
            [Segment::Instance(_), Segment::Runtime] => Ok(Ok(crate::hosted::Opened::of(&self.accounts, state, target, held).await?.map(|opened| opened.server.identity.id))),
            [Segment::Zone(_)] => Ok(Ok(dns::held(&self.accounts, state, target).await?.map(|(zone, _)| zone.zone().observed.to_string()))),
            [Segment::Zone(_), Segment::Tunnel] => Ok(Ok(edge::find(&self.recorded, &self.accounts, target, held).await?)),
            _ => Ok(Ok(self.topology().find(state, target).await?)),
        }
    }

    async fn asset(&self, state: &Snapshot, target: &Address, held: Option<Recorded>) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let work = AssetWork::open(target, &self.recorded, &self.accounts, state.into()).await?;
        let found = OptionFuture::from(held.as_ref().map(|held| work.recorded(held))).await.transpose()?.flatten();
        let retiring = self.named.retire_machines.iter().map(|request| Ok(provider(&request.capacity).zip(state.held(&(&request.machine).into())?)));
        let retiring = retiring.filter_map(Result::transpose).collect::<Result<Vec<_>, DeploymentError>>()?;
        let described = found.map(|found| {
            let stays = |machine: &str| !retiring.iter().any(|(supplier, retired)| is_same(*supplier, &retired.identity.id, machine));
            match (&found.observed, found.observed.attachments().iter().find(|attached| stays(&attached.machine))) {
                (AssetDetails::Address(_), _) if found.owner.is_none() && found.identity.id == found.identity.immutable =>
                    Err(Reason::Stated("the provider cannot identify this address reservation for release".to_owned())),
                (_, Some(attached)) => Err(Reason::Stated(format!("it is attached to machine {}", attached.machine))),
                (AssetDetails::Address(address), None) => Ok(address.ip.map_or(found.identity.id, |ip| ip.to_string())),
                (AssetDetails::Disk(disk), None) => Ok(disk.bytes.map_or_else(|| found.identity.id.clone(), |bytes| format!("{} of {}", found.identity.id, bytesize::ByteSize(bytes)))),
                (AssetDetails::Snapshot(_) | AssetDetails::Image(_), None) => Ok(found.identity.id),
            }
        });
        Ok(described.transpose())
    }

    pub(super) async fn unnamed(&self, state: &Snapshot, target: &Address, data: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Option<String>, DeploymentError> {
        let others = match target.segments() {
            [instance @ Segment::Instance(_), Segment::Runtime] => {
                let instance = Address::from(instance.clone());
                let shares = state.services.instances.iter().filter(|(name, held)| held.address(name) == instance).flat_map(|(_, held)| &held.ownership).flat_map(|held| &held.shares);
                let known = shares.filter(|(_, owner)| data.contains(&owner.to_string())).map(|(name, _)| name.as_str()).collect();
                crate::hosted::others(target, &known, &self.accounts, state, bound).await?
            }
            [Segment::Network(name)] => self.topology().others(state, target, name, &self.named.retire_machines).await?,
            [Segment::Network(name), Segment::Subnet(_)] => self.topology().occupants(state, target, name, &self.named.retire_machines).await?,
            [Segment::Zone(_)] => dns::others(&self.accounts, state, target).await?,
            _ => BTreeSet::new(),
        };
        Ok((!others.is_empty()).then(|| format!("it also holds {}, which nobody named", others.iter().join(", "))))
    }
}

pub(crate) fn consumer(state: &Snapshot, removed: &Address, leaving: &BTreeSet<Address>) -> Option<Address> {
    let is_tracked = |address: &Address| {
        matches!(address.segments(), [_] | [Segment::Network(_), Segment::Subnet(_) | Segment::Peering(_)] | [.., Segment::Gateway | Segment::Tunnel] | [Segment::Instance(_), Segment::Runtime])
    };
    let is_left = |address: &Address| leaving.contains(address) || !is_tracked(address) && leaving.iter().any(|held| held.contains(address));
    let is_served = |needed: &BTreeSet<Address>| matches!(removed.segments(), [Segment::Instance(_), Segment::Runtime]) && removed.parent().is_some_and(|server| needed.contains(&server));
    let mut staying =
        state.records.iter().filter(|(address, _)| !matches!(address.segments(), [.., Segment::Attachment] | [Segment::Network(_), Segment::Ingress] | [Segment::Route(_)]) && !is_left(address));
    staying.find(|(_, record)| record.live().any(|request| request.dependencies.contains(removed) || is_served(&request.dependencies))).map(|(address, _)| address.clone())
}

fn needed_by(consumer: &Address) -> Reason { Reason::Stated(format!("{consumer} needs it")) }

// --- [MACHINES]

pub(super) async fn retirable(request: &Retirement, accounts: &Accounts, state: &Snapshot) -> Result<ProviderImpact, DeploymentError> {
    let Retirement { machine, capacity, storage, .. } = request;
    state.protection(&machine.into()).map_or(Ok(()), |held| Err(RemovalError::refused(protected(held))))?;
    let target = owned(request, state)?;
    let provider = provider(capacity).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let volumes = state.volumes.0.iter().filter(|(point, _)| point.machine.as_ref() == Some(machine.name())).map(|(point, _)| point.owner.clone()).collect::<BTreeSet<_>>();
    let account = accounts.compute(capacity, None).await?;
    let (found, disposition) = (standing(account.machines(), &target).await?, retention(*storage));
    if let Some(server) = found.as_ref().filter(|found| found.observed.power != PowerState::Deleting) {
        (!serves(state, machine)? && !crate::ingress::occupied(state, machine)?).ok_or_else(in_use)?;
        match storage {
            StorageDisposition::Retain if server.observed.disks.iter().any(|disk| disk.id.is_none()) =>
                Err(RemovalError::refused("its provider cannot keep the disk it boots from. State `delete` as its `storage` to lose that disk with the server")),
            StorageDisposition::Delete if !volumes.is_empty() => Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", ")))),
            _ => Ok(()),
        }?;
        OptionFuture::from(account.stock().stock().disks.map(|disks| check_exclusive(disks, server, Some(disposition)))).await.transpose()?;
    }
    let allocation = found.map(|Observation { observed: Machine { power, removal, disks, .. }, .. }| Allocation {
        power,
        removal,
        disks: disks.into_iter().map(|disk| MachineDisk { retention: disposition.for_disk(&disk), ..disk }).collect(),
    });
    Ok(ProviderImpact { provider, id: target.identity.id, immutable_id: target.identity.immutable, storage: *storage, volumes, allocation })
}

pub(super) fn is_retired(request: &Retirement, state: &Snapshot) -> bool { state.record(&(&request.machine).into()).is_some_and(|record| record.removed().is_some()) }

fn serves(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let (name, on) = (machine.name(), serde_json::to_value(machine)?);
    let released = state.releasing().filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
    let mut units = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_) | Segment::Daemon(_)])).flat_map(|(_, record)| record.live());
    Ok(released.iter().any(|running| running.on(name).next().is_some()) || units.any(|request| request.work.get("on") == Some(&on)))
}

fn owned(Retirement { machine, capacity, provider_id, .. }: &Retirement, state: &Snapshot) -> Result<Recorded, DeploymentError> {
    let address = Address::from(machine);
    let held = state.removable(&address)?.filter(|held| held.owner.is_some() && held.identity.id == provider_id.as_ref()).ok_or_else(unmatched)?;
    let ordered = state.record(&address).and_then(|record| record.standing.as_ref()?.work.get("capacity")).map(serde_path_to_error::deserialize).transpose()?;
    let scope = state.output::<Value>(&address, SCOPE)?.or(ordered.as_ref().map(provider_scope).transpose()?);
    let is_here = scope == Some(provider_scope(capacity)?);
    Ok(is_here.then_some(held).ok_or_else(unmatched)?)
}

fn unmatched() -> RemovalError { RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location") }
