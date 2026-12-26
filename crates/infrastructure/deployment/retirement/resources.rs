use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::machine::{Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::{Observation, Provider, Recorded, is_same};
use zirbana_compute::disks::check_exclusive;
use zirbana_compute::machines::{Machine, MachineDisk, PowerState};
use zirbana_provisioning::record::Record;

use super::report::{Allocation, Effect, Outcome, ProviderImpact, Reason, Settlement, Target};
use super::{RemovalError, in_use, protected};
use super::{data::holds_data, discovery::Inputs, observation::Runtime};
use crate::accounts::compute::{AssetDetails, provider, retention};
use crate::ingress::{dns, edge};
use crate::machines::servers::{SCOPE, provider_scope, standing};
use crate::{DeploymentError, accounts::Accounts};
use crate::{network::Topology, release::Running, state::Snapshot, storage::AssetWork};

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
    state
        .records
        .iter()
        .filter(|(address, record)| address.kind() != Kind::Order && (record.standing.is_some() || record.open().is_some()) && !is_current(address))
        .map(|(address, _)| address.clone())
        .collect()
}

impl Inputs<'_> {
    pub(super) const fn topology<'held>(&'held self, accounts: &'held Accounts) -> Topology<'held> { Topology { backend: &self.operator.document.backend, environment: &self.recorded, accounts, .. } }

    pub(super) async fn objects(
        &self,
        state: &Snapshot,
        hosts: (&BTreeMap<Name, Runtime>, &BTreeSet<Name>),
        data: &BTreeSet<String>,
        orders: BTreeSet<Address>,
        bound: NonZero<usize>,
    ) -> Result<(Vec<(Target, Effect)>, Vec<Outcome>), DeploymentError> {
        let undeclared = undeclared(state, self.named, |address| self.declares(address)).into_iter().filter(|address| address.kind() != Kind::Route && !state.is_borrowed(address));
        let placed = state.stored().flat_map(|(name, on)| {
            let (address, held, has_left) = (state.services.address(name), state.services.instances.get(name), self.has_left(on));
            let shares = held.filter(|_| has_left).and_then(|held| held.ownership.as_deref()).into_iter().flat_map(|held| held.shares.values().cloned());
            shares.chain((has_left || !self.declares(&address)).then(|| address.child(Segment::Runtime)))
        });
        let storage = data.iter().filter_map(|named| named.parse::<Address>().ok()).filter(|address| state.volumes.selected(address).next().is_some()).collect::<Vec<_>>();
        let covered = storage
            .iter()
            .filter(|target| {
                target.kind() == Kind::Replica
                    && storage.iter().any(|other| other.segments().len() < target.segments().len() && state.volumes.selected(target).all(|(point, _)| point.replica.selected(other)))
            })
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>();
        let storage = storage.into_iter().filter(|address| !covered.contains(&address.to_string()));
        let undeclared = undeclared.chain(placed.filter(|named| data.contains(&named.to_string()))).chain(storage).collect::<BTreeSet<_>>();
        let defaults = undeclared.iter().map(|address| Ok(state.is_default(address)?.then(|| address.clone()))).filter_map(Result::transpose);
        let defaults = defaults.collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        let judged = (&undeclared - &defaults).into_iter().map(|target| {
            Ok(match self.refusal(state, &target, data.contains(&target.to_string()))? {
                Some(reason) => Either::Right(Outcome::kept(target, reason)),
                None => Either::Left(target),
            })
        });
        let (open, settled): (BTreeSet<_>, Vec<_>) = judged.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition_map(core::convert::identity);
        let beside = &defaults | &orders;
        let (asked, needed) = self.free(state, open, &beside);
        let reading = stream::iter(&asked).map(async |target| (target.clone(), self.effect(state, hosts, target, data, bound).await));
        let read = reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().map(|(target, effect)| {
            Ok(match DeploymentError::contained(effect)? {
                Ok(Ok(effect)) => Either::Left((target, effect)),
                Ok(Err(reason)) => Either::Right((target, Settlement::Kept(reason))),
                Err(error) => Either::Right((target, Settlement::unavailable(error))),
            })
        });
        let (effects, refused): (BTreeMap<_, _>, Vec<_>) = read.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition_map(core::convert::identity);
        let (leaving, stranded) = self.free(state, effects.keys().cloned().collect(), &beside);
        let gone = &(&leaving | &beside) | &self.retiring();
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
        let answered = answered.map(|outcome| outcome.target.to_string()).chain(leaving.iter().map(ToString::to_string)).chain(covered).collect::<BTreeSet<_>>();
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
        let needed = |target: &Address| {
            let mut users = consumers(state, target, &leaving);
            match target.kind() {
                Kind::Volume =>
                    users.find(|user| self.declares(user) || self.protection(state, user).is_some() || user.parent().is_some_and(|parent| parent.kind() == Kind::Instance && self.declares(&parent))),
                _ => users.next(),
            }
            .cloned()
        };
        let (free, needed): (BTreeSet<_>, Vec<_>) = targets.into_iter().partition_map(|target| match needed(&target) {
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
        let is_confirmed = self.server(state, target).is_some() || state.record(target).is_some_and(|record| record.standing.is_some()) || state.volumes.selected(target).next().is_some();
        Ok(match self.protection(state, target) {
            Some(held) => Some(Reason::Protected(held.clone())),
            None if target.kind() == Kind::Volume && self.declares(target) && !self.is_abandoned(state, target) => Some(Reason::Declared),
            None if !is_confirmed => Some(Reason::Stated("the provider has not confirmed its creation or adoption".to_owned())),
            None if target.kind() != Kind::Disk && !is_named && state.is_adopted(target)? => Some(Reason::Stated(format!("this environment adopted it. Name `{target}` to delete it"))),
            None => None,
        })
    }

    async fn effect(
        &self,
        state: &Snapshot,
        hosts: (&BTreeMap<Name, Runtime>, &BTreeSet<Name>),
        target: &Address,
        data: &BTreeSet<String>,
        bound: NonZero<usize>,
    ) -> Result<Result<Effect, Reason>, DeploymentError> {
        let (server, is_named) = (self.server(state, target), data.contains(&target.to_string()));
        let volumes = state.volumes.selected(target).collect::<Vec<_>>();
        if !volumes.is_empty() {
            return self.storage(state, target, is_named, &volumes, hosts);
        }
        let (machines, _) = hosts;
        let is_data = server.is_some() || holds_data(state, target);
        let asking = (server.is_none() && (is_named || !is_data)).then(|| Box::pin(self.unnamed(state, target, data, bound)));
        let looking = async {
            match &server {
                Some(server) => match server.unread(machines) {
                    None => Ok(Ok(server.describe(target, data, machines)?)),
                    Some(name) => {
                        let machine = crate::changes::machine_address(name, None);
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

    fn storage(
        &self,
        state: &Snapshot,
        target: &Address,
        is_named: bool,
        volumes: &[(&crate::record::MountPoint, &crate::record::Retained)],
        (machines, absent): (&BTreeMap<Name, Runtime>, &BTreeSet<Name>),
    ) -> Result<Result<Effect, Reason>, DeploymentError> {
        let hosts = volumes.iter().filter_map(|(point, _)| point.replica.machine.as_ref()).collect::<BTreeSet<_>>();
        let unqualified = matches!(target.segments(), [Segment::App(_), Segment::Process(_), Segment::Replica(_)]);
        let data = volumes.iter().flat_map(|(_, held)| state.services.occupants(&held.volume)).collect::<BTreeSet<_>>();
        let fault = match (is_named, hosts.len(), unqualified) {
            (false, ..) => Some(Reason::Data(BTreeSet::from([target.clone()]))),
            (true, 2.., true) => Some(Reason::Stated(format!("more than one machine has `{target}`. Insert `/machine:<name>` before the replica number"))),
            (true, ..) => data.iter().find(|owner| self.declares(owner) && !self.is_abandoned(state, owner)).map(needed_by),
        };
        if let Some(reason) = fault {
            return Ok(Err(reason));
        }
        let volumes = volumes
            .iter()
            .map(|&(point, held)| {
                let machine = match &held.backing {
                    Some(backing) => crate::storage::attached_machine(&(&backing.disk).into(), state)?.map(Name::from),
                    None => point.replica.machine.clone().filter(|on| {
                        !absent.contains(on)
                            && (!self.has_left(on) || state.hosts.contains_key(on) || state.record(&crate::changes::machine_address(on, None)).is_some_and(|record| !record.is_vacant()))
                    }),
                };
                let point = crate::record::MountPoint { replica: crate::record::Replica { machine, ..point.replica.clone() }, ..point.clone() };
                let directory = held.backing.as_ref().filter(|_| point.replica.machine.is_some()).map(|backing| crate::storage::volume_path(state, &backing.disk, &backing.directory)).transpose()?;
                Ok::<_, DeploymentError>((point, held, directory))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let volumes = volumes.into_iter().map(|(point, held, directory)| {
            let Some(on) = &point.replica.machine else {
                return match &held.backing {
                    Some(backing) => Err(Reason::Unnamed(format!("attach {} to a reachable machine before deleting {point}", backing.disk))),
                    None => Ok((point, held.clone())),
                };
            };
            let runtime = machines.get(on).ok_or_else(|| Reason::Unnamed(format!("machine:{on} holds {point} and was not reached")))?;
            let standing = runtime.view.volumes.iter().find(|volume| volume.name == held.volume);
            let remade = standing.and_then(|standing| held.refusal(&point, Some(standing))).filter(|_| held.backing.is_none());
            let is_used = runtime.view.listed.iter().any(|container| container.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&held.volume)));
            match remade {
                Some(reason) => Err(Reason::Stated(reason)),
                None if standing.is_some_and(|volume| !self.operator.project.owns_volume(volume, directory.as_deref())) =>
                    Err(Reason::Stated(format!("{} no longer matches the storage of {point}", held.volume))),
                None if is_used && self.declares(&point.replica.owner) => Err(Reason::Stated(format!("a declared workload still mounts {}", held.volume))),
                None => Ok((point, held.clone())),
            }
        });
        Ok(volumes.collect::<Result<Vec<_>, _>>().map(|volumes| Effect::Storage { volumes, data }))
    }

    pub(super) async fn look(&self, state: &Snapshot, target: &Address) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let held = state.removable(target)?;
        let accounts = self.operator.supplier_accounts().await?;
        match target.segments() {
            [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => {
                let work = AssetWork::open(target, &self.recorded, accounts, state.into()).await?;
                let retiring = self.named.retire_machines.iter().filter(|request| provider(&request.capacity) == Some(work.provider())).map(|request| state.held(&(&request.machine).into()));
                let retiring = retiring.filter_map(Result::transpose).collect::<Result<Vec<_>, DeploymentError>>()?;
                let stays = |machine: &str| {
                    !retiring.iter().any(|retired| {
                        is_same(work.provider(), &retired.identity.id, machine)
                            && held.as_ref().and_then(|held| held.account.as_ref()).zip(retired.account.as_ref()).is_none_or(|(account, owner)| account == owner)
                    })
                };
                asset(&work, held.as_ref(), stays).await
            }
            [Segment::Instance(_), Segment::Runtime] => Ok(Ok(crate::hosted::Opened::of(accounts, state, target, held).await?.map(|opened| opened.server.identity.id))),
            [Segment::Zone(_)] => Ok(Ok(dns::held(accounts, state, target).await?.map(|(zone, _)| zone.zone().observed.to_string()))),
            [Segment::Zone(_), Segment::Tunnel] => Ok(Ok(edge::find(&self.recorded, accounts, target, held).await?)),
            _ => Ok(Ok(self.topology(accounts).find(state, target).await?)),
        }
    }

    pub(super) async fn unnamed(&self, state: &Snapshot, target: &Address, data: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Option<String>, DeploymentError> {
        let others = match target.segments() {
            [instance @ Segment::Instance(_), Segment::Runtime] => {
                let instance = Address::from(instance.clone());
                let shares = state.services.instances.iter().filter(|(name, held)| held.address(name) == instance).flat_map(|(_, held)| &held.ownership).flat_map(|held| &held.shares);
                let known = shares.filter(|(_, owner)| data.contains(&owner.to_string())).map(|(name, _)| name.as_str()).collect();
                crate::hosted::others(target, &known, self.operator.supplier_accounts().await?, state, bound).await?
            }
            [Segment::Network(_), ..] => self.topology(self.operator.supplier_accounts().await?).others(state, target, &self.named.retire_machines, None).await?,
            [Segment::Zone(_)] => dns::others(self.operator.supplier_accounts().await?, state, target).await?,
            _ => BTreeSet::new(),
        };
        Ok((!others.is_empty()).then(|| format!("it also holds {}, which nobody named", others.iter().join(", "))))
    }
}

pub(super) async fn asset(work: &AssetWork<'_>, held: Option<&Recorded>, stays: impl Fn(&str) -> bool) -> Result<Result<Option<String>, Reason>, DeploymentError> {
    let found = OptionFuture::from(held.map(|held| work.recorded(held))).await.transpose()?.flatten();
    Ok(found
        .map(|found| match (&found.observed, found.observed.attachments().iter().find(|attached| stays(&attached.machine))) {
            (AssetDetails::Address(_), _) if found.owner.is_none() && found.identity.id == found.identity.immutable =>
                Err(Reason::Stated("the provider cannot identify this address reservation for release".to_owned())),
            (_, Some(attached)) => Err(Reason::Stated(format!("it is attached to machine {}", attached.machine))),
            (AssetDetails::Address(address), None) => Ok(address.ip.map_or(found.identity.id, |ip| ip.to_string())),
            (AssetDetails::Disk(disk), None) => Ok(disk.bytes.map_or_else(|| found.identity.id.clone(), |bytes| format!("{} of {}", found.identity.id, bytesize::ByteSize(bytes)))),
            (AssetDetails::Snapshot(_) | AssetDetails::Image(_), None) => Ok(found.identity.id),
        })
        .transpose())
}

pub(crate) fn consumer(state: &Snapshot, removed: &Address, leaving: &BTreeSet<Address>) -> Option<Address> { consumers(state, removed, leaving).next().cloned() }

fn consumers<'state>(state: &'state Snapshot, removed: &Address, leaving: &BTreeSet<Address>) -> impl Iterator<Item = &'state Address> {
    let is_tracked = |address: &Address| {
        matches!(address.segments(), [_] | [Segment::Network(_), Segment::Subnet(_) | Segment::Peering(_)] | [.., Segment::Gateway | Segment::Tunnel] | [Segment::Instance(_), Segment::Runtime])
    };
    let is_left = move |address: &Address| leaving.contains(address) || !is_tracked(address) && leaving.iter().any(|held| held.contains(address));
    let is_served = move |needed: &BTreeSet<Address>| matches!(removed.segments(), [Segment::Instance(_), Segment::Runtime]) && removed.parent().is_some_and(|server| needed.contains(&server));
    let volume = state.volumes.0.iter().filter_map(move |(point, held)| {
        let disk = Address::from(&held.backing.as_ref()?.disk);
        (removed.contains(&disk) && !is_left(&point.replica.owner)).then_some(&point.replica.owner)
    });
    let staying = state.records.iter().filter_map(move |(address, record)| {
        let needs = |required: &BTreeSet<Address>| required.contains(removed) || is_served(required);
        let failed = record.left.iter().any(|request| needs(&request.dependencies) && !leaving.contains(&address.child(Segment::Order(request.id))));
        let active = !is_left(address)
            && !matches!(
                (address.segments(), removed.kind()),
                ([.., Segment::Attachment] | [Segment::Network(_), Segment::Ingress] | [Segment::Route(_)], _) | ([Segment::Disk(_), ..], Kind::Machine)
            )
            && record.standing.iter().chain(record.open()).any(|request| needs(&request.dependencies));
        (failed || active).then_some(address)
    });
    volume.chain(staying)
}

fn needed_by(consumer: &Address) -> Reason { Reason::Stated(format!("{consumer} needs it")) }

// --- [MACHINES]

impl Inputs<'_> {
    pub(super) async fn retirable(&self, request: &Retirement, state: &Snapshot) -> Result<ProviderImpact, DeploymentError> {
        let Retirement { machine, capacity, storage, .. } = request;
        let volumes = state.volumes.on(machine.name()).cloned().collect::<BTreeSet<_>>();
        let protected_data = || volumes.iter().filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(state, owner));
        self.protection(state, &machine.into()).or_else(protected_data).map_or(Ok(()), |held| Err(RemovalError::refused(protected(held))))?;
        let provider = provider(capacity).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
        let target = owned(request, provider, state)?;
        let account = self.operator.supplier_accounts().await?.compute(capacity, None).await?;
        let (found, disposition) = (standing(account.machines(), &target).await?, retention(*storage));
        if let Some(server) = found.as_ref().filter(|found| found.observed.power != PowerState::Deleting) {
            (!serves(state, machine)? && !crate::ingress::occupied(state, machine)?).ok_or_else(in_use)?;
            self.operator.connections(self.named).exclusive(state, machine.name(), capacity, &target).await?;
            match storage {
                StorageDisposition::Retain if server.observed.disks.iter().any(|disk| disk.id.is_none()) =>
                    Err(RemovalError::refused("its provider cannot keep the disk it boots from. State `delete` as its `storage` to lose that disk with the server")),
                StorageDisposition::Delete if !volumes.is_empty() => Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", ")))),
                _ => Ok(()),
            }?;
            OptionFuture::from(account.compute().suppliers().disks.map(|disks| check_exclusive(disks, server, Some(disposition)))).await.transpose()?;
        }
        Ok(impact(provider, target, *storage, volumes, found))
    }
}

pub(super) fn impact(provider: Provider, target: Recorded, storage: StorageDisposition, volumes: BTreeSet<Address>, found: Option<Observation<Machine>>) -> ProviderImpact {
    let disposition = retention(storage);
    let allocation = found.map(|Observation { observed: Machine { power, removal, disks, .. }, .. }| Allocation {
        power,
        removal,
        disks: disks.into_iter().map(|disk| MachineDisk { retention: disposition.for_disk(&disk), ..disk }).collect(),
    });
    ProviderImpact { provider, id: target.identity.id, immutable_id: target.identity.immutable, storage, volumes, allocation }
}

pub(super) fn is_retired(request: &Retirement, state: &Snapshot) -> bool { state.record(&(&request.machine).into()).is_some_and(|record| record.removed().is_some()) }

fn serves(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let (name, on) = (machine.name(), serde_json::to_value(machine)?);
    let released = state.releasing().filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
    let mut units = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_) | Segment::Daemon(_)])).flat_map(|(_, record)| record.live());
    Ok(released.iter().any(|running| running.on(name).next().is_some()) || units.any(|request| request.work.get("on") == Some(&on)))
}

fn owned(Retirement { machine, capacity, provider_id, .. }: &Retirement, provider: Provider, state: &Snapshot) -> Result<Recorded, DeploymentError> {
    let address = Address::from(machine);
    let held = state.removable(&address)?.filter(|held| held.owner.is_some() && is_same(provider, &held.identity.id, provider_id.as_ref())).ok_or_else(unmatched)?;
    let ordered = state.record(&address).and_then(|record| record.standing.as_ref()?.work.get("capacity")).map(serde_path_to_error::deserialize).transpose()?;
    let scope = state.output::<Value>(&address, SCOPE)?.or(ordered.as_ref().map(provider_scope).transpose()?);
    let is_here = scope == Some(provider_scope(capacity)?);
    Ok(is_here.then_some(held).ok_or_else(unmatched)?)
}

fn unmatched() -> RemovalError { RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location") }
