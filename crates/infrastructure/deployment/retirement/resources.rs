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
use zirbana_placement::postgres::POOLER;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;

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
use crate::record::{Instance, InstanceRecord};
use crate::release::Running;
use crate::services::ServiceTarget;
use crate::state::{ORIGIN, Snapshot, VOLUME};
use crate::storage::AssetWork;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Server<'state> {
    pub(super) address: Address,
    name: &'state Name,
    machine: Option<&'state Name>,
    stored: &'state Instance,
    is_leaving: bool,
}

#[derive(Default)]
pub(super) struct Cleared {
    pub(super) settled: Vec<(Address, Result<Outputs, DeploymentError>)>,
    pub(super) unnamed: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub(crate) fn undeclared(state: &Snapshot, named: &Environment, declares: impl Fn(&Address) -> bool) -> Vec<Address> {
    let is_protected = |address: &Address| state.record(address).is_some_and(Record::is_protected);
    let stays = |address: &Address| crate::hosted::is_managed(state, address) || holds_data(state, address) || is_protected(address);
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

pub(crate) fn holds_data(state: &Snapshot, address: &Address) -> bool {
    let is_emptied = |name: &Name| state.services.instances.get(name).is_some_and(|held| !held.is_shared());
    state.services.home(address).is_some() || volume_of(state, address).is_some_and(is_emptied)
}

fn volume_of<'state>(state: &'state Snapshot, address: &Address) -> Option<&'state Name> { state.volumes.keys().find(|name| state.services.address(name).child(Segment::Runtime) == *address) }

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
        let servers = state.volumes.keys().map(|name| state.services.address(name)).filter(|address| !self.declares(address)).map(|address| address.child(Segment::Runtime));
        let undeclared = undeclared(state, self.named, |address| self.declares(address)).into_iter().filter(|address| !state.is_borrowed(address));
        let undeclared = undeclared.chain(servers.filter(|whole| data.contains(&whole.to_string()))).collect::<BTreeSet<_>>();
        let undeclared = undeclared.into_iter().map(|address| Ok((self.is_default_subnet(state, &address)?, address))).collect::<Result<Vec<_>, DeploymentError>>()?;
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
        let gone = state.records.iter().filter(|(address, record)| record.removed().is_some() && data.contains(&address.to_string()));
        outcomes.extend(gone.map(|(address, _)| Outcome { target: Target::Resource(address.clone()), settlement: Settlement::Absent }));
        let answered = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Absent | Settlement::Unavailable(_) | Settlement::Kept(Reason::Unnamed(_))));
        let answered = answered.map(|outcome| outcome.target.to_string()).chain(leaving.iter().map(ToString::to_string)).collect::<BTreeSet<_>>();
        let unknown = data.difference(&answered).collect::<Vec<_>>();
        unknown.is_empty().ok_or_else(|| {
            let (refused, others): (Vec<_>, Vec<_>) = outcomes.iter().partition(|outcome| unknown.contains(&&outcome.target.to_string()));
            let refused = refused.into_iter().format_with("", |outcome, out| out(&format_args!(". It {outcome}")));
            let others = others.into_iter().map(|outcome| &outcome.target).format(", ");
            DeploymentError::Destination { name: unknown.iter().join(", "), reason: format!("only retained data can be selected for deletion{refused}. Retained resources include {others}") }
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
        let server = self.server(state, target);
        if server.is_none() && state.record(target).is_none_or(|record| record.standing.is_none()) {
            return Ok(Err(Reason::Stated("the provider has not confirmed its creation or adoption".to_owned())));
        }
        if target.kind() != Kind::Disk && !is_named && is_adopted(state, target)? {
            return Ok(Err(Reason::Stated(format!("this environment adopted it. Name `{target}` to delete it"))));
        }
        let is_data = server.is_some() || matches!(target.segments(), [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Image(_)] | [Segment::Instance(_), Segment::Runtime]);
        if server.is_none() && (is_named || !is_data) {
            let kept = match DeploymentError::contained(self.unnamed(state, target, data, bound).await)? {
                Err(error) if is_data => Some(format!("nobody can tell what else it holds: {}", Report::new(error))),
                answered => answered?,
            };
            if let Some(reason) = kept {
                return Ok(Err(Reason::Unnamed(reason)));
            }
        }
        let (object, attached) = match target.segments() {
            _ if let Some(server) = &server => (server.describe(target, data, &self.operator.project, machines).await?, None),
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
            [Segment::Instance(_), Segment::Runtime] => (crate::hosted::find(&self.accounts, state, target).await?.map(|found| found.identity.id), None),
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
        target: &Address,
        data: &BTreeSet<String>,
        bound: NonZero<usize>,
    ) -> Result<Option<String>, DeploymentError> {
        let ownership = |instance: &Address| state.services.instances.iter().find(|(name, held)| held.address(name) == *instance).and_then(|(_, held)| held.ownership.as_deref());
        let answered = match target.segments() {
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

    pub(super) fn server<'state>(&self, state: &'state Snapshot, owner: &Address) -> Option<Server<'state>> {
        let name = state.services.home(owner).map_or_else(|| volume_of(state, owner), |(name, _)| Some(name))?;
        let (address, machine) = (state.services.address(name), state.volumes.get(name));
        let is_leaving = machine.is_some() && !self.declares(&address) && state.protection(&address).is_none();
        Some(Server { address, name, machine, stored: state.services.instances.get(name)?, is_leaving })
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

impl Server<'_> {
    pub(super) fn whole(&self) -> Address { self.address.child(Segment::Runtime) }

    fn shares(&self) -> impl Iterator<Item = (&Address, &str)> { self.stored.ownership.iter().flat_map(|held| &held.shares).map(|(name, owner)| (owner, name.as_str())) }

    fn docker<'runtime>(&self, machines: &'runtime BTreeMap<Name, Runtime>) -> Result<Option<&'runtime Docker>, RemovalError> {
        self.machine.map(|name| machines.get(name).map(|runtime| &runtime.docker).ok_or_else(|| RemovalError::refused(format!("machine:{name} holds it and was not reached")))).transpose()
    }

    async fn describe(&self, owner: &Address, data: &BTreeSet<String>, project: &Project, machines: &BTreeMap<Name, Runtime>) -> Result<Option<String>, DeploymentError> {
        let (unit, is_last) = (project.container_name(self.name), self.shares().all(|(share, _)| data.contains(&share.to_string())));
        let is_missing = match self.docker(machines)?.filter(|_| self.is_leaving) {
            Some(docker) => docker.volume(&unit).await?.is_none(),
            None => false,
        };
        let held = self.shares().find(|(share, _)| *share == owner).map(|(_, name)| format!("{name} of {}", self.address));
        Ok((!is_missing).then(|| match held {
            Some(held) if self.is_leaving && is_last => format!("{held}, and volume {unit} once nothing else is on it"),
            Some(held) => held,
            None => format!("volume {unit} with everything on it"),
        }))
    }

    pub(super) async fn clear(
        &self,
        named: &BTreeSet<&Address>,
        state: &Snapshot,
        (project, accounts): (&Project, &Accounts),
        machines: &BTreeMap<Name, Runtime>,
        (is_blocked, bound): (bool, NonZero<usize>),
    ) -> Result<Cleared, DeploymentError> {
        let Some(docker) = self.docker(machines)? else {
            return Ok(Cleared { settled: self.each(named, bound, async |share| crate::hosted::dispose(&self.address, share, accounts, state, bound).await).await, ..Cleared::default() });
        };
        let target = ServiceTarget { docker, project, stored: InstanceRecord { name: self.name, instance: self.stored }, bound };
        if !self.is_leaving {
            return Ok(Cleared { settled: self.each(named, bound, async |share| target.dispose(share).await).await, ..Cleared::default() });
        }
        let gone = Outputs::default().with(VOLUME, self.name)?;
        let gone = || Cleared { settled: named.iter().map(|&owner| (owner.clone(), Ok(gone.clone()))).collect(), ..Cleared::default() };
        let unit = target.container();
        let (server, volume) = tokio::join!(docker.container(&unit), docker.volume(&unit));
        let (server, volume) = (server?, volume?);
        (!(is_blocked && server.as_ref().is_some_and(is_running))).ok_or_else(in_use)?;
        let Some(volume) = volume else { return Ok(gone()) };
        self.stored.volume_conflict(&unit, Some(&volume)).map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
        docker.stop_and_remove(&crate::ownership::unit(project, self.name, Some(POOLER))?).await?;
        let is_last = self.shares().all(|(share, _)| named.contains(share));
        let cleared = if is_last && named.contains(&self.whole()) {
            None
        } else {
            let clearing = target.reached(server, async |reached| {
                let unnamed = if is_last { reached.unrecorded().await? } else { BTreeSet::new() };
                Ok(if is_last && unnamed.is_empty() { None } else { Some(Cleared { settled: self.each(named, bound, async |share| reached.dispose(share).await).await, unnamed }) })
            });
            Box::pin(clearing).await?
        };
        match cleared {
            Some(cleared) => Ok(cleared),
            None => {
                docker.remove(&unit).await?;
                docker.remove_volume(&unit).await?;
                Ok(gone())
            }
        }
    }

    async fn each(&self, named: &BTreeSet<&Address>, bound: NonZero<usize>, dispose: impl AsyncFn(&str) -> Result<(), DeploymentError>) -> Vec<(Address, Result<Outputs, DeploymentError>)> {
        let shares = self.shares().filter(|(owner, _)| named.contains(owner));
        stream::iter(shares).map(async |(owner, share)| (owner.clone(), dispose(share).await.map(|()| Outputs::default()))).buffer_unordered(bound.get()).collect().await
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
    let held = state.held(&address)?.filter(|held| held.owner.is_some() && held.identity.id == *provider_id).ok_or_else(unmatched)?;
    let is_here = state.output::<Value>(&address, SCOPE)? == Some(provider_scope(capacity)?);
    Ok(is_here.then_some((held, acquired)).ok_or_else(unmatched)?)
}

fn unmatched() -> RemovalError { RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location") }
