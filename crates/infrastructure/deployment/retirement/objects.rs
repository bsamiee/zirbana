use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::machine::{Capacity, Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::{ObjectReference, Observation, Provider, Scope, Supplier, is_same};
use zirbana_compute::machines::{AttachedDisks, Machine, MachineDisk, PowerState};
use zirbana_dns::ZoneProvider;
use zirbana_dns::zones::Zone;
use zirbana_edge::Tunnels;
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::supplier::Native;
use zirbana_virtual_networks::topology::Goal;
use zirbana_volumes::filesystems::{MountTarget, SharedFilesystem};
use zirbana_volumes::offers::Offers;

use super::hosts::machine_of;
use super::report::{Allocation, Effect, Outcome, ProviderImpact, Reason, Settlement, Target};
use super::selection::Inputs;
use super::{Difference, RemovalError, Removing, Selection, in_use, removal};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{AssetDetails, provider, retention};
use crate::accounts::providers::{Databases, Place};
use crate::changes::machine_address;
use crate::clusters::namespaces;
use crate::errors::refused;
use crate::machines::aliases::Aliases;
use crate::machines::filesystems;
use crate::machines::servers;
use crate::machines::storage::AssetWork;
use crate::network::Topology;
use crate::network::certificates::{self, Enrollment};
use crate::network::ingress::{Entrances, dns, edge};
use crate::services::hosted;
use crate::state::Snapshot;
use crate::state::volumes::VolumeEntry;
use crate::state::work::branches::ArchiveServer;
use crate::state::work::servers::{CopiedServer, HostedServer, RestoredServer};
use crate::state::work::{Infrastructure, Work};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Generation<'record> {
    Current(Option<&'record ObjectReference>),
    Failed(&'record ObjectReference),
}

impl<'record> Generation<'record> {
    const fn object(self) -> Option<&'record ObjectReference> {
        match self {
            Self::Current(object) => object,
            Self::Failed(object) => Some(object),
        }
    }
}

enum Supplied<'opened> {
    Machine(Box<Capacity>),
    Asset(Box<AssetWork<'opened>>),
    Network(Topology<'opened>),
    Server(Arc<dyn Databases>),
    Filesystem(Arc<dyn Offers>),
    MountTarget(Arc<dyn Offers>),
    Zone(Arc<dyn ZoneProvider>, Box<DnsZone>),
    Tunnel(Tunnels),
}

impl Supplied<'_> {
    fn provider(&self, owner: &Address) -> Option<Provider> {
        match self {
            Self::Machine(capacity) => provider(capacity),
            Self::Asset(work) => Some(work.provider()),
            Self::Network(topology) => {
                let network = topology.provided().find(|network| Address::from(&network.id).contains(owner))?;
                Some(Place::from(network.provider.as_ref()?).provider())
            }
            Self::Server(account) => Some((&**account as &dyn Supplier<Server>).provider()),
            Self::Filesystem(account) | Self::MountTarget(account) => Some(account.provider()),
            Self::Zone(zones, _) => Some(zones.provider()),
            Self::Tunnel(tunnels) => Some(tunnels.provider()),
        }
    }
}

struct FailedOrder<'opened> {
    owner: Address,
    object: ObjectReference,
    is_adopted: bool,
    supplied: Supplied<'opened>,
    effect: Effect,
}

impl FailedOrder<'_> {
    async fn remove(&self, accounts: &Accounts, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let Self { owner, object, is_adopted, supplied, .. } = self;
        match supplied {
            Supplied::Machine(capacity) if *is_adopted => {
                let account = accounts.compute(capacity, Some(&object.identity.id)).await?;
                Ok(step.release(account.machines(), object).await?)
            }
            Supplied::Machine(capacity) => Box::pin(servers::retire(accounts, capacity, StorageDisposition::Delete, object, step)).await.map(drop),
            Supplied::Asset(work) if *is_adopted => work.release(object, step).await,
            Supplied::Asset(work) => work.remove(object, step).await.map(drop),
            Supplied::Network(topology) => {
                let (native, goal) = (topology.open(state.into()).await?, if *is_adopted { Goal::Released } else { Goal::Absent });
                let group = topology.group(&native, owner, goal)?.ok_or_else(|| refused(owner, "has no recorded network component"))?;
                Ok(group.remove(step, Some(object.clone())).await?)
            }
            Supplied::Server(account) => withdraw(step, &**account as &dyn Supplier<Server>, object, *is_adopted).await,
            Supplied::Filesystem(account) => withdraw::<SharedFilesystem>(step, &**account, object, *is_adopted).await,
            Supplied::MountTarget(account) => withdraw::<MountTarget>(step, &**account, object, *is_adopted).await,
            Supplied::Zone(zones, _) => withdraw::<Zone>(step, &**zones, object, *is_adopted).await,
            Supplied::Tunnel(tunnels) => withdraw(step, tunnels, object, *is_adopted).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOOKUP]

impl Inputs<'_> {
    async fn supplied(&self, state: &Snapshot, owner: &Address, request: &Request<Infrastructure>) -> Result<Option<Supplied<'_>>, DeploymentError> {
        let accounts = self.operator.supplier_accounts().await?;
        Ok(match (owner.segments(), &request.work) {
            ([Segment::Machine(_)], Work::Machine(order)) => Some(Supplied::Machine(Box::new(order.capacity.clone()))),
            ([Segment::Machine(_)], _) => None,
            ([Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)], _) =>
                Some(Supplied::Asset(Box::new(AssetWork::open(owner, &self.recorded, accounts, state.into()).await?))),
            ([Segment::Network(_), ..], _) => Some(Supplied::Network(Topology::new(self.operator.document, &self.recorded, accounts, None))),
            (
                _,
                Work::HostedServer(HostedServer { provider: offering, .. })
                | Work::RestoredServer(RestoredServer { offering, .. })
                | Work::CopiedServer(CopiedServer { offering, .. })
                | Work::ArchiveServer(ArchiveServer { offering, .. }),
            ) => Some(Supplied::Server(accounts.database_account(owner, offering).await?)),
            (_, Work::Zone(zone)) => accounts.zone_provider(zone).await?.map(|zones| Supplied::Zone(zones, Box::new(zone.clone()))),
            (_, Work::HostedFilesystem(_)) => Some(Supplied::Filesystem(filesystems::hosted::recorded(owner, state, accounts).await?)),
            (_, Work::MountTarget(_)) => Some(Supplied::MountTarget(filesystems::hosted::recorded(owner, state, accounts).await?)),
            ([Segment::Zone(_), Segment::Tunnel], _) => Some(Supplied::Tunnel(edge::client(&self.recorded, accounts, owner).await?)),
            _ => return Err(refused(owner, "names nothing a supplier holds")),
        })
    }

    async fn find(&self, state: &Snapshot, owner: &Address, supplied: &Supplied<'_>, generation: Generation<'_>) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let object = generation.object();
        Ok(match supplied {
            Supplied::Machine(capacity) => match generation {
                Generation::Current(_) => Ok(None),
                Generation::Failed(object) => {
                    let account = self.operator.supplier_accounts().await?.compute(capacity, Some(&object.identity.id)).await?;
                    Ok(shown(account.machines(), Some(object), |machine| machine.identity.id).await?)
                }
            },
            Supplied::Asset(work) => self.asset(state, work, generation).await?,
            Supplied::Network(topology) => match generation {
                Generation::Current(_) => Ok(topology.find(state, owner).await?),
                Generation::Failed(object) => component(topology, state, owner, object).await?,
            },
            Supplied::Server(account) => Ok(shown(&**account as &dyn Supplier<Server>, object, |server| server.identity.id).await?),
            Supplied::Filesystem(account) => Ok(filesystems::hosted::describe(&**account, object).await?),
            Supplied::MountTarget(account) => Ok(shown::<MountTarget>(&**account, object, |target| target.identity.id).await?),
            Supplied::Zone(zones, _) => Ok(shown::<Zone>(&**zones, object, |zone| zone.observed.to_string()).await?),
            Supplied::Tunnel(tunnels) => Ok(shown(tunnels, object, |tunnel| tunnel.identity.id).await?),
        })
    }

    async fn asset(&self, state: &Snapshot, work: &AssetWork<'_>, generation: Generation<'_>) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let object = generation.object();
        let retiring = match generation {
            Generation::Current(_) => {
                let requests = self.named.retire_machines.iter().filter(|request| provider(&request.capacity) == Some(work.provider()));
                requests.filter_map(|request| state.object(&(&request.machine).into())).collect::<Vec<_>>()
            }
            Generation::Failed(_) => Vec::new(),
        };
        let is_retiring = |machine: &str| {
            retiring.iter().any(|retired| {
                is_same(work.provider(), &retired.identity.id, machine)
                    && object.and_then(|object| object.account.as_ref()).zip(retired.account.as_ref()).is_none_or(|(account, owner)| account == owner)
            })
        };
        let found = OptionFuture::from(object.map(|object| work.recorded(object))).await.transpose()?.flatten();
        let described = found.map(|found| match (&found.observed, found.observed.attachments().iter().find(|attached| !is_retiring(&attached.machine))) {
            (AssetDetails::Address(_), _) if found.owner.is_none() && found.identity.id == found.identity.immutable =>
                Err(Reason::Stated("the provider cannot identify this address reservation for release".to_owned())),
            (_, Some(attached)) => Err(Reason::Stated(format!("it is attached to machine {}", attached.machine))),
            (AssetDetails::Address(address), None) => Ok(address.ip.map_or(found.identity.id, |ip| ip.to_string())),
            (AssetDetails::Disk(disk), None) => Ok(disk.bytes.map_or_else(|| found.identity.id.clone(), |bytes| format!("{} of {}", found.identity.id, bytesize::ByteSize(bytes)))),
            (AssetDetails::Snapshot(_) | AssetDetails::Image(_), None) => Ok(found.identity.id),
        });
        Ok(described.transpose())
    }
}

async fn shown<T: Native>(supplier: &dyn Supplier<T>, object: Option<&ObjectReference>, show: impl FnOnce(Observation<T>) -> String) -> Result<Option<String>, DeploymentError> {
    let Some(object) = object else { return Ok(None) };
    Ok(supplier.recorded(object).await?.map(show))
}

async fn component(topology: &Topology<'_>, state: &Snapshot, owner: &Address, object: &ObjectReference) -> Result<Result<Option<String>, Reason>, DeploymentError> {
    let native = topology.open(state.into()).await?;
    let group = topology.group(&native, owner, Goal::Absent)?.ok_or_else(|| refused(owner, "has no recorded network component"))?;
    let Some(found) = group.recorded(Some(object.clone())).await? else { return Ok(Ok(None)) };
    let is_direct = topology.keys(owner).iter().any(|key| found.observed.parts.get(key).is_some_and(|member| member.is(group.provider(), &object.identity)));
    let is_separate = is_direct && !found.observed.is_default();
    Ok(is_separate.then_some(Some(found.identity.id)).ok_or_else(|| Reason::Stated("the recorded network component cannot be removed independently".to_owned())))
}

// --- [CURRENT_OBJECTS]

impl Inputs<'_> {
    pub(super) async fn look(&self, state: &Snapshot, target: &Address) -> Result<Result<Effect, Reason>, DeploymentError> {
        let request = state.record(target).and_then(|record| record.current.as_ref()).ok_or_else(|| refused(target, "has no recorded request"))?;
        let object = state.object(target);
        if object.is_none() && !matches!(target.root(), Segment::Network(_)) {
            return Ok(Ok(Effect::Object(None)));
        }
        Ok(match self.supplied(state, target, request).await? {
            Some(supplied) => self.find(state, target, &supplied, Generation::Current(object)).await?.map(Effect::Object),
            None => Ok(Effect::Object(None)),
        })
    }

    pub(super) async fn unnamed(&self, state: &Snapshot, target: &Address, data: &BTreeSet<Address>, bound: NonZero<usize>) -> Result<Option<String>, DeploymentError> {
        let others = match target.segments() {
            [instance @ Segment::Instance(_), Segment::Runtime] => {
                let instance = Address::from(instance.clone());
                let shares = state.services.instances.iter().filter(|(name, held)| held.address(name) == instance).flat_map(|(_, held)| &held.ownership).flat_map(|held| &held.shares);
                let known = shares.filter(|(_, owner)| data.contains(*owner)).map(|(name, _)| name.as_str()).collect();
                hosted::others(target, &known, &self.operator, state, bound).await?
            }
            [Segment::Network(_), ..] => {
                let accounts = self.operator.supplier_accounts().await?;
                let topology = Topology::new(self.operator.document, &self.recorded, accounts, None);
                topology.others(state, target, &self.named.retire_machines, None).await?
            }
            [Segment::SharedFilesystem(_)] => filesystems::hosted::others(target, state, self.operator.supplier_accounts().await?).await?,
            [Segment::Zone(_)] => dns::others(self.operator.supplier_accounts().await?, state, target).await?,
            [Segment::Zone(_), Segment::Tunnel] => edge::others((&self.recorded, &self.operator.project), self.operator.supplier_accounts().await?, state, target).await?,
            _ => BTreeSet::new(),
        };
        Ok((!others.is_empty()).then(|| format!("it also holds {}, which nobody named", others.iter().join(", "))))
    }
}

// --- [FAILED_ORDERS]

pub(super) fn key(address: &Address) -> Option<(Address, Uuid)> {
    match address.segments() {
        [.., Segment::Order(order)] => Some((address.parent()?, *order)),
        _ => None,
    }
}

pub(super) fn failed<'state>(state: &'state Snapshot, owner: &Address, order: Uuid) -> Option<&'state Request<Infrastructure>> {
    state.record(owner)?.abandoned.iter().find(|request| request.id == order)
}

pub(super) fn order_at(state: &Snapshot, owner: &Address) -> Option<Address> {
    let mut removed = state.records.iter().filter(|(held, record)| record.removed().is_some() && key(held).is_some_and(|(parent, _)| parent == *owner)).map(|(held, _)| held.clone());
    match (state.lone_order(owner), state.record(owner)) {
        (Some(order), _) => Some(owner.child(Segment::Order(order.id))),
        (None, None) => removed.next(),
        (None, Some(_)) => None,
    }
}

pub(super) fn was_removed(state: &Snapshot, target: &Address) -> bool {
    let is_removed = |address: &Address| state.record(address).is_some_and(|record| record.removed().is_some());
    key(target).is_some_and(|(owner, order)| failed(state, &owner, order).is_none() && (is_removed(target) || is_removed(&owner)))
}

pub(super) fn without<'state, 'found>(state: &'state Snapshot, actions: impl IntoIterator<Item = &'found (Target, Effect)>) -> Cow<'state, Snapshot> {
    actions.into_iter().filter_map(|(target, _)| key(target.resource()?)).fold(Cow::Borrowed(state), |mut state, (owner, order)| {
        state.to_mut().forget_order(&owner, order);
        state
    })
}

async fn withdraw<T: Native>(step: &mut Step<'_, Infrastructure, DeploymentError>, supplier: &dyn Supplier<T>, object: &ObjectReference, is_adopted: bool) -> Result<(), DeploymentError> {
    let withdrawn = if is_adopted { step.release(supplier, object).await } else { step.remove(supplier, object).await };
    Ok(withdrawn?)
}

impl Inputs<'_> {
    pub(super) async fn orders(&self, state: &Snapshot, data: &BTreeSet<Address>, bound: NonZero<usize>) -> Vec<Result<(Target, Effect), Outcome>> {
        let selected = data.iter().filter(|target| key(target).is_some()).cloned().collect::<BTreeSet<_>>();
        let left = state.all_records().filter(|(owner, _)| !self.retires_order(state, owner));
        let retained =
            left.flat_map(|(owner, record)| record.abandoned.iter().filter(|request| request.object().is_some()).map(move |request| (owner.child(Segment::Order(request.id)), request.action)));
        let reviewing = stream::iter(&selected).map(async |target| match self.failed_order(state, target).await {
            Ok(order) => Ok((target.clone().into(), order.effect)),
            Err(_) if was_removed(state, target) => Err(Outcome { target: target.clone().into(), settlement: Settlement::Absent }),
            Err(error) => Err(Outcome::unavailable(target.clone(), error)),
        });
        let reviewed = reviewing.buffered(bound.get()).collect::<Vec<_>>().await;
        let kept = retained.filter(|(target, _)| !selected.contains(target)).map(|(target, action)| {
            let reason = match action {
                Action::Adopt => Reason::Stated(format!("its adoption failed, and the object stays as it is. Name `{target}` with `--delete` to release it, or adopt it by its ID")),
                _ => Reason::Stated(format!("a failed supplier order remains. Name `{target}` with `--delete` to retire it")),
            };
            Err(Outcome::kept(target, reason))
        });
        reviewed.into_iter().chain(kept).collect()
    }

    async fn failed_order(&self, state: &Snapshot, target: &Address) -> Result<FailedOrder<'_>, DeploymentError> {
        let unrecorded = || refused(target, "has no recorded failed order");
        let (owner, order) = key(target).or_else(|| Some((target.clone(), state.lone_order(target)?.id))).ok_or_else(unrecorded)?;
        let request = failed(state, &owner, order).ok_or_else(unrecorded)?;
        let object = request.object().filter(|object| object.owner == Some(request.id)).ok_or_else(|| refused(target, "has no verified object of its failed order"))?;
        let is_settled = state.record(&owner).and_then(|record| record.open()).is_none_or(|open| open.action == Action::Remove);
        is_settled.ok_or_else(|| refused(target, "the resource has an unfinished request"))?;

        let independent = || refused(target, "has no supplier that can remove this generation independently");
        let supplied = self.supplied(state, &owner, request).await?.ok_or_else(independent)?;
        let is_adopted = request.action == Action::Adopt;
        let provider = supplied.provider(&owner).ok_or_else(independent)?;
        let mut active = state.resources().filter(|address| Kind::from(address.root()) == Kind::from(owner.root())).filter_map(|address| state.object(address));
        let is_active = !is_adopted && active.any(|current| current.owner == object.owner || object.same_resource(provider, current));
        (!is_active).ok_or_else(|| refused(target, "the object is still recorded by an active resource"))?;

        let machine = match (owner.segments(), &supplied) {
            ([Segment::Machine(name)], Supplied::Machine(capacity)) if !is_adopted => Some(self.failed_machine(state, target, (&owner, name), capacity, object).await?),
            _ => None,
        };
        let found = match (&machine, &supplied) {
            (Some(impact), _) => impact.allocation.as_ref().map(|_| object.identity.id.clone()),
            (None, _) if is_adopted => Some(object.identity.id.clone()),
            (None, _) => self.find(state, &owner, &supplied, Generation::Failed(object)).await?.map_err(|reason| refused(target, reason.to_string()))?,
        };
        let occupants = match (&supplied, &found) {
            _ if is_adopted => BTreeSet::new(),
            (Supplied::Network(topology), Some(_)) => topology.others(state, &owner, &[], Some(object)).await?,
            (Supplied::Zone(_, zone), Some(id)) => {
                let bound = dns::opened(self.operator.supplier_accounts().await?, zone, &object.identity.id, object.account.as_deref()).await?;
                bound
                    .ok_or_else(|| refused(target, format!("{id} is gone at its supplier. Review the removal again")))?
                    .other_records(&BTreeSet::new())
                    .await?
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            }
            (Supplied::Tunnel(_), _) => {
                (!dns::routed_resources(state, |_| true).contains(&owner)).ok_or_else(|| refused(target, "a route still awaits DNS withdrawal"))?;
                BTreeSet::new()
            }
            _ => BTreeSet::new(),
        };
        occupants.is_empty().ok_or_else(|| refused(target, format!("it still holds {}", occupants.iter().format(", "))))?;
        let effect = Effect::Order { object: Box::new(object.clone()), is_adopted, found, machine: machine.map(Box::new) };
        Ok(FailedOrder { owner, object: object.clone(), is_adopted, supplied, effect })
    }

    async fn failed_machine(&self, state: &Snapshot, target: &Address, (owner, name): (&Address, &Name), capacity: &Capacity, object: &ObjectReference) -> Result<ProviderImpact, DeploymentError> {
        let impact = self.allocation(state, name, capacity, StorageDisposition::Delete, object).await?;
        let is_separate = impact.allocation.is_none() || state.object(owner).is_some() || state.volumes.stored_on(name).next().is_none();
        is_separate.then_some(impact).ok_or_else(|| refused(target, "durable storage still belongs to this machine address"))
    }
}

// --- [MACHINES]

impl Inputs<'_> {
    pub(super) async fn retired(&self, state: &Snapshot, bound: NonZero<usize>) -> Vec<Result<(Target, Effect), Outcome>> {
        let is_retired = |request: &&Retirement| state.record(&(&request.machine).into()).is_some_and(|record| record.removed().is_some());
        let requests = self.named.retire_machines.iter().filter(|request| !is_retired(request));
        let reviewing = stream::iter(requests).map(async |request| answered(Address::from(&request.machine).into(), self.retirable(request, state).await));
        reviewing.buffered(bound.get()).collect().await
    }

    async fn retirable(&self, request: &Retirement, state: &Snapshot) -> Result<Effect, DeploymentError> {
        let Retirement { machine, capacity, storage, .. } = request;
        let volumes = state.volumes.stored_on(machine.name()).map(VolumeEntry::owner).collect::<BTreeSet<_>>();
        let protected_data = || volumes.iter().filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(state, owner));
        let stranding = || self.stranding(&machine.into(), |name| self.is_leaving(name));
        self.protection(state, &machine.into()).or_else(protected_data).or_else(stranding).map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
        let (address, object) = (Address::from(machine), owned(request, state)?);
        if state.lone_order(&address).is_some_and(|order| order.action == Action::Adopt) {
            return Ok(self.failed_order(state, &address).await?.effect);
        }
        let impact = self.allocation(state, machine.name(), capacity, *storage, object).await?;
        if let Some(Allocation { disks, .. }) = impact.allocation.as_ref().filter(|allocation| allocation.power != PowerState::Deleting) {
            (!serves(state, machine) && !state.is_occupied(machine)).ok_or_else(in_use)?;
            let served = filesystems::exports::mounted_elsewhere(state, machine.name(), |client| self.is_leaving(client) || self.retiring().contains(&machine_address(client, None)));
            served.map_or(Ok(()), |served| Err(RemovalError::refused(served)))?;
            match storage {
                StorageDisposition::Retain if disks.iter().any(|disk| disk.id.is_none()) =>
                    Err(RemovalError::refused("its provider cannot keep the disk it boots from. State `delete` as its `storage` to lose that disk with the server")),
                StorageDisposition::Delete if !volumes.is_empty() => Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", ")))),
                StorageDisposition::Retain | StorageDisposition::Delete => Ok(()),
            }?;
        }
        Ok(Effect::Machine(ProviderImpact { volumes, ..impact }))
    }

    async fn allocation(&self, state: &Snapshot, name: &Name, capacity: &Capacity, storage: StorageDisposition, object: &ObjectReference) -> Result<ProviderImpact, DeploymentError> {
        let account = self.operator.supplier_accounts().await?.compute(capacity, Some(&object.identity.id)).await?;
        let (machines, disposition) = (account.machines(), retention(storage));
        let found = servers::current(machines, object).await?;
        if let Some(server) = found.as_ref().filter(|found| found.observed.power != PowerState::Deleting) {
            Aliases::read(&self.operator.connections(self.named), state).await?.exclusive(name, capacity, object)?;
            OptionFuture::from(account.compute().suppliers().disks.map(|disks| disks.check_exclusive(server, Some(disposition)))).await.transpose()?;
        }
        let allocation = found.map(|Observation { observed: Machine { power, lifecycle, disks, .. }, .. }| Allocation {
            power,
            lifecycle,
            disks: disks.into_iter().map(|disk| MachineDisk { retention: disposition.for_disk(&disk), ..disk }).collect(),
        });
        let (id, immutable_id) = (object.identity.id.clone(), object.identity.immutable.clone());
        Ok(ProviderImpact { provider: machines.provider(), id, immutable_id, storage, volumes: BTreeSet::new(), allocation })
    }
}

fn serves(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool {
    let mut units = state.records.values().flat_map(Record::live);
    state.copies().any(|(_, on, _)| on.try_as_machine_ref() == Some(machine)) || units.any(|request| machine_of(&request.work) == Some(machine))
}

fn owned<'state>(Retirement { machine, capacity, provider_id, .. }: &Retirement, state: &'state Snapshot) -> Result<&'state ObjectReference, DeploymentError> {
    let unmatched = || RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location");
    let provider = provider(capacity).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let address = Address::from(machine);
    let object = state.removable(&address).filter(|object| object.owner.is_some() && is_same(provider, &object.identity.id, provider_id.as_ref())).ok_or_else(unmatched)?;
    let work = state.work(&address).or_else(|| Some(&state.lone_order(&address)?.work));
    let is_here = matches!(work, Some(Work::Machine(order)) if order.capacity.provider_scope() == capacity.provider_scope());
    Ok(is_here.then_some(object).ok_or_else(unmatched)?)
}

// --- [ROUTES]

impl Inputs<'_> {
    pub(super) async fn withdrawn(&self, state: &Snapshot, selection: &Selection, bound: NonZero<usize>) -> Vec<Result<(Target, Effect), Outcome>> {
        let applied = state.records.iter().filter(|(_, record)| !record.is_vacant()).filter_map(|(address, _)| if let [Segment::Route(host)] = address.segments() { Some(host) } else { None });
        let hosts = applied.chain(state.names().map(|(host, _)| host)).map(|host| (Address::from(Segment::Route(host.clone())), host)).collect::<BTreeMap<_, _>>();
        let obsolete = hosts.into_iter().filter(|(address, _)| !self.declares(address));
        let reading = stream::iter(obsolete).map(async |(address, host)| {
            let is_answered = matches!(selection, Selection::Obsolete { .. }) && state.leads(host);
            let reviewed = match self.protection(state, &address) {
                Some(reason) => return Err(Outcome::kept(address, reason)),
                None if is_answered => Err(refused(&address, "is still answered by an entrance. Run `apply` to take its route down first")),
                None => dns::withdrawn(&self.operator, state, host).await,
            };
            answered(address.into(), reviewed.map(Effect::Records))
        });
        let declared = self.placed.as_ref().map(|placed| (self.named, placed.routes.as_slice()));
        let issued = certificates::left(state, declared).map(|(address, held)| match self.protection(state, address) {
            Some(reason) => Err(Outcome::kept(address.clone(), reason)),
            None if matches!(selection, Selection::Obsolete { .. }) && state.is_presented(address) =>
                Err(Outcome::unavailable(address.clone(), refused(address, "still answers at a hostname. Run `apply` to take its route down first"))),
            None => Ok((address.clone().into(), Effect::Object(Some(held)))),
        });
        reading.buffered(bound.get()).chain(stream::iter(issued)).collect().await
    }
}

fn answered(target: Target, reviewed: Result<Effect, DeploymentError>) -> Result<(Target, Effect), Outcome> {
    match reviewed {
        Ok(effect) => Ok((target, effect)),
        Err(error) => Err(Outcome::unavailable(target, error)),
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn expired(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        match dns::expiry(&self.claim.state(), |_| true) {
            None => Ok(()),
            Some(left) => Ok(step.idle(sleep(left)).await?),
        }
    }

    pub(super) async fn supply(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let reviewed = self.reviewed(address)?;
        if let Effect::Order { .. } = reviewed {
            return Box::pin(self.order(step)).await.map(|()| Outputs::default());
        }
        let is_allocated = matches!(reviewed, Effect::Machine(ProviderImpact { allocation: Some(_), .. }));
        (!(self.is_blocked && is_allocated)).ok_or_else(in_use)?;
        let state = self.claim.state();
        if matches!(address.kind(), Kind::Tunnel | Kind::Zone) && dns::routed_resources(&state, |_| true).contains(address) {
            return Err(RemovalError::refused("a route still awaits DNS withdrawal").into());
        }
        if let Selection::Obsolete { data } = &self.plan.selection {
            let unnamed = self.inputs.unnamed(&state, address, data, self.bound).await?;
            unnamed.map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
        }
        if is_allocated {
            self.expired(step).await?;
        }
        let current = match (reviewed, address.kind()) {
            (Effect::Machine(_), _) => {
                let request = self.inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *address).ok_or_else(|| self.plan.stale(Difference::Observed))?;
                Some(self.inputs.retirable(request, &state).await?)
            }
            (_, Kind::Disk | Kind::Snapshot | Kind::Address | Kind::Image | Kind::SharedFilesystem) =>
                Some(self.inputs.look(&state, address).await?.map_err(|reason| RemovalError::refused(reason.to_string()))?),
            _ => None,
        };
        current.is_none_or(|current| reviewed.is_confirmed(&current)).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        let removed = match address.segments() {
            [Segment::Route(host)] => Some(Box::pin(Entrances::new(self.connections, self.claim).withdraw_name(host, step)).await?),
            [Segment::Cluster(_)] if matches!(reviewed, Effect::Cluster(removal) if removal.is_forgotten()) => Some(Outputs::default()),
            [Segment::Cluster(_)] => Some(Box::pin(namespaces::remove(self.connections, self.claim, step)).await?),
            [Segment::Route(_), Segment::Certificate] if step.change.action != Action::Remove =>
                Some(Box::pin(Enrollment::new(self.connections.operator, self.connections.environment, &[], self.claim).issue(None, step)).await?),
            [Segment::Route(subject), Segment::Certificate] => Some(Box::pin(Entrances::new(self.connections, self.claim).withdraw_certificate(subject)).await.map(|()| Outputs::default())?),
            [Segment::Ingress, Segment::Certificate] => Some(certificates::deactivate(&state, step).await?),
            _ => Box::pin(removal::remove(self.connections, (self.claim, &state, &self.inputs.leaving()), self.machines.values().map(|runtime| &runtime.docker), step)).await?,
        };
        removed.ok_or_else(|| refused(address, "names nothing a supplier holds"))
    }

    pub(super) async fn order(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (target, state) = (&step.change.address, &self.claim.state());
        let reviewed = self.reviewed(target)?;
        let order = self.inputs.failed_order(state, target).await?;
        reviewed.is_confirmed(&order.effect).ok_or_else(|| refused(target, "its observed object changed after review"))?;
        order.remove(self.inputs.operator.supplier_accounts().await?, state, step).await
    }
}
