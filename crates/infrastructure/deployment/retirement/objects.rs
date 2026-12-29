use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{StreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use serde_json::Value;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::hosting::HostedService;
use zirbana::machine::{Capacity, Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::{ObjectReference, Observation, Provider, Scope, Supplier, is_same};
use zirbana_compute::disks::check_exclusive;
use zirbana_compute::machines::{Machine, MachineDisk, PowerState};
use zirbana_dns::ZoneProvider;
use zirbana_dns::zones::Zone;
use zirbana_edge::Tunnels;
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Request;
use zirbana_provisioning::supplier::Native;
use zirbana_virtual_networks::group::{Goal, Members};

use super::report::{Allocation, Effect, Outcome, ProviderImpact, Reason, Settlement, Target};
use super::selection::Inputs;
use super::workloads::Runtime;
use super::{Difference, RemovalError, Removing, Selection, in_use};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{AssetDetails, provider, retention};
use crate::accounts::providers::{Databases, Place};
use crate::accounts::suppliers::Suppliers;
use crate::errors::refused;
use crate::machines::aliases::Aliases;
use crate::machines::servers::{self, Order};
use crate::machines::storage::AssetWork;
use crate::network::Topology;
use crate::network::ingress::{dns, edge, occupied};
use crate::services::hosted;
use crate::state::Snapshot;
use crate::state::release::Running;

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
            Self::Zone(zones, _) => Some(zones.provider()),
            Self::Tunnel(tunnels) => Some(tunnels.provider()),
        }
    }
}

struct FailedOrder<'opened> {
    owner: Address,
    object: ObjectReference,
    supplied: Supplied<'opened>,
    effect: Effect,
}

impl FailedOrder<'_> {
    async fn remove(&self, accounts: &Accounts, state: &Snapshot, step: &mut Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let Self { owner, object, supplied, .. } = self;
        match supplied {
            Supplied::Machine(capacity) => Box::pin(servers::retire(accounts, capacity, StorageDisposition::Delete, object, step)).await.map(drop),
            Supplied::Asset(work) => work.remove(object, step).await.map(drop),
            Supplied::Network(topology) => {
                let native = topology.open(state.into()).await?;
                let group = topology.group(&native, owner, Goal::Absent)?.ok_or_else(|| refused(owner, "has no recorded network component"))?;
                Ok(step.remove(&group as &dyn Supplier<Members>, object).await?)
            }
            Supplied::Server(account) => Ok(step.remove(&**account as &dyn Supplier<Server>, object).await?),
            Supplied::Zone(zones, _) => Ok(step.remove::<Zone>(&**zones, object).await?),
            Supplied::Tunnel(tunnels) => Ok(step.remove(tunnels, object).await?),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOOKUP]

impl Inputs<'_> {
    async fn supplied(&self, state: &Snapshot, owner: &Address, request: &Request<Address>) -> Result<Option<Supplied<'_>>, DeploymentError> {
        let accounts = self.operator.supplier_accounts().await?;
        Ok(match owner.segments() {
            [Segment::Machine(_)] => Order::recorded(request)?.map(|order| Supplied::Machine(Box::new(order.capacity))),
            [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] =>
                Some(Supplied::Asset(Box::new(AssetWork::open(owner, &self.recorded, accounts, state.into()).await?))),
            [Segment::Network(_), ..] => Some(Supplied::Network(Topology { backend: &self.operator.document.backend, environment: &self.recorded, accounts, .. })),
            [Segment::Instance(_), Segment::Runtime | Segment::Backup] => {
                let offering = request.work.get("provider").or_else(|| request.work.get("offering")).unwrap_or(&Value::Null);
                let offering = serde_path_to_error::deserialize::<_, HostedService>(offering)?;
                Some(Supplied::Server(accounts.database_account(owner, &offering).await?))
            }
            [Segment::Zone(_)] => {
                let zone = serde_path_to_error::deserialize::<_, DnsZone>(&request.work)?;
                accounts.zone_provider(&zone).await?.map(|zones| Supplied::Zone(zones, Box::new(zone)))
            }
            [Segment::Zone(_), Segment::Tunnel] => Some(Supplied::Tunnel(edge::client(&self.recorded, accounts, owner).await?)),
            _ => return Err(refused(owner, "names nothing a supplier holds")),
        })
    }

    async fn find(&self, state: &Snapshot, owner: &Address, supplied: &Supplied<'_>, generation: Generation<'_>) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let object = generation.object();
        Ok(match supplied {
            Supplied::Machine(_) => Ok(None),
            Supplied::Asset(work) => self.asset(state, work, generation).await?,
            Supplied::Network(topology) => match generation {
                Generation::Current(_) => Ok(topology.find(state, owner).await?),
                Generation::Failed(object) => component(topology, state, owner, object).await?,
            },
            Supplied::Server(account) => Ok(shown(&**account as &dyn Supplier<Server>, object, |server| server.identity.id).await?),
            Supplied::Zone(zones, _) => Ok(shown::<Zone>(&**zones, object, |zone| zone.observed.to_string()).await?),
            Supplied::Tunnel(tunnels) => Ok(shown(tunnels, object, |tunnel| tunnel.identity.id).await?),
        })
    }

    async fn asset(&self, state: &Snapshot, work: &AssetWork<'_>, generation: Generation<'_>) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let object = generation.object();
        let retiring = match generation {
            Generation::Current(_) => {
                let requests = self.named.retire_machines.iter().filter(|request| provider(&request.capacity) == Some(work.provider()));
                requests.filter_map(|request| state.held(&(&request.machine).into()).transpose()).collect::<Result<Vec<_>, _>>()?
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
    let supplier: &dyn Supplier<Members> = &group;
    let Some(found) = supplier.recorded(object).await? else { return Ok(Ok(None)) };
    let is_direct = topology.keys(owner).iter().any(|key| found.observed.found.get(key).is_some_and(|member| member.is(supplier.provider(), &object.identity)));
    let is_separate = is_direct && !found.observed.is_default();
    Ok(is_separate.then_some(Some(found.identity.id)).ok_or_else(|| Reason::Stated("the recorded network component cannot be removed independently".to_owned())))
}

// --- [CURRENT_OBJECTS]

impl Inputs<'_> {
    pub(super) async fn look(&self, state: &Snapshot, target: &Address) -> Result<Result<Option<String>, Reason>, DeploymentError> {
        let request = state.record(target).and_then(|record| record.current.as_ref()).ok_or_else(|| refused(target, "has no recorded request"))?;
        let object = state.removable(target)?;
        if object.is_none() && !matches!(target.root(), Segment::Network(_)) {
            return Ok(Ok(None));
        }
        match self.supplied(state, target, request).await? {
            Some(supplied) => self.find(state, target, &supplied, Generation::Current(object.as_ref())).await,
            None => Ok(Ok(None)),
        }
    }

    pub(super) async fn unnamed(&self, state: &Snapshot, target: &Address, data: &BTreeSet<String>, bound: NonZero<usize>) -> Result<Option<String>, DeploymentError> {
        let others = match target.segments() {
            [instance @ Segment::Instance(_), Segment::Runtime] => {
                let instance = Address::from(instance.clone());
                let shares = state.services.instances.iter().filter(|(name, held)| held.address(name) == instance).flat_map(|(_, held)| &held.ownership).flat_map(|held| &held.shares);
                let known = shares.filter(|(_, owner)| data.contains(&owner.to_string())).map(|(name, _)| name.as_str()).collect();
                hosted::others(target, &known, self.operator.supplier_accounts().await?, state, bound).await?
            }
            [Segment::Network(_), ..] => {
                let accounts = self.operator.supplier_accounts().await?;
                let topology = Topology { backend: &self.operator.document.backend, environment: &self.recorded, accounts, .. };
                topology.others(state, target, &self.named.retire_machines, None).await?
            }
            [Segment::Zone(_)] => dns::others(self.operator.supplier_accounts().await?, state, target).await?,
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

pub(super) fn failed<'state>(state: &'state Snapshot, owner: &Address, order: Uuid) -> Option<&'state Request<Address>> { state.record(owner)?.abandoned.iter().find(|request| request.id == order) }

impl Inputs<'_> {
    pub(super) async fn orders(&self, state: &Snapshot, data: &BTreeSet<String>, bound: NonZero<usize>) -> Vec<Result<(Target, Effect), Outcome>> {
        let selected = data.iter().filter_map(|text| text.parse::<Address>().ok().filter(|target| key(target).is_some())).collect::<BTreeSet<_>>();
        let retained = state
            .records
            .iter()
            .flat_map(|(owner, record)| record.abandoned.iter().filter(|request| request.object().is_ok_and(|object| object.is_some())).map(|request| owner.child(Segment::Order(request.id))));
        let reviewing = stream::iter(&selected).map(async |target| match self.failed_order(state, target).await {
            Ok(order) => Ok((target.clone().into(), order.effect)),
            Err(_) if key(target).is_some_and(|(owner, order)| failed(state, &owner, order).is_none()) && state.record(target).is_some_and(|record| record.removed().is_some()) =>
                Err(Outcome { target: target.clone().into(), settlement: Settlement::Absent }),
            Err(error) => Err(Outcome::unavailable(target.clone(), error)),
        });
        let reviewed = reviewing.buffered(bound.get()).collect::<Vec<_>>().await;
        let kept = retained.filter(|target| !selected.contains(target)).map(|target| {
            let reason = Reason::Stated(format!("a failed supplier order remains. Name `{target}` with `--delete` to retire it"));
            Err(Outcome::kept(target, reason))
        });
        reviewed.into_iter().chain(kept).collect()
    }

    async fn failed_order(&self, state: &Snapshot, target: &Address) -> Result<FailedOrder<'_>, DeploymentError> {
        let (owner, order) = key(target).ok_or_else(|| refused(target, "names no order"))?;
        let request = failed(state, &owner, order).ok_or_else(|| refused(target, "has no recorded failed order"))?;
        let object = request.object()?;
        let object = object.filter(|object| object.owner == Some(order)).ok_or_else(|| refused(target, "has no verified object of its failed order"))?;
        self.protection(state, &owner).map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
        let is_settled = state.record(&owner).and_then(|record| record.open()).is_none_or(|open| open.action == Action::Remove);
        is_settled.ok_or_else(|| refused(target, "the resource has an unfinished request"))?;

        let independent = || refused(target, "has no supplier that can remove this generation independently");
        let supplied = self.supplied(state, &owner, request).await?.ok_or_else(independent)?;
        let provider = supplied.provider(&owner).ok_or_else(independent)?;
        let active = state.standing().filter(|address| Kind::from(address.root()) == Kind::from(owner.root())).filter_map(|address| state.removable(address).transpose());
        let is_active = active.process_results(|mut active| active.any(|current| current.owner == object.owner || object.same_resource(provider, &current)))?;
        (!is_active).ok_or_else(|| refused(target, "the object is still recorded by an active resource"))?;

        let machine = match (owner.segments(), &supplied) {
            ([Segment::Machine(name)], Supplied::Machine(capacity)) => Some(self.failed_machine(state, target, (&owner, name), capacity, &object).await?),
            _ => None,
        };
        let found = match &machine {
            Some(impact) => impact.allocation.as_ref().map(|_| object.identity.id.clone()),
            None => self.find(state, &owner, &supplied, Generation::Failed(&object)).await?.map_err(|reason| refused(target, reason.to_string()))?,
        };
        let occupants = match (&supplied, &found) {
            (Supplied::Network(topology), Some(_)) => topology.others(state, &owner, &[], Some(&object)).await?,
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
                (!dns::routed_resources(state, |_| true)?.contains(&owner)).ok_or_else(|| refused(target, "a route still awaits DNS withdrawal"))?;
                BTreeSet::new()
            }
            _ => BTreeSet::new(),
        };
        occupants.is_empty().ok_or_else(|| refused(target, format!("it still holds {}", occupants.iter().format(", "))))?;
        let effect = Effect::Order { object: object.clone(), found, machine };
        Ok(FailedOrder { owner, object, supplied, effect })
    }

    async fn failed_machine(&self, state: &Snapshot, target: &Address, (owner, name): (&Address, &Name), capacity: &Capacity, object: &ObjectReference) -> Result<ProviderImpact, DeploymentError> {
        let impact = self.allocation(state, name, capacity, StorageDisposition::Delete, object).await?;
        let is_separate = impact.allocation.is_none() || state.held(owner)?.is_some() || state.volumes.on(name).next().is_none();
        is_separate.then_some(impact).ok_or_else(|| refused(target, "durable storage still belongs to this machine address"))
    }
}

// --- [MACHINES]

impl Inputs<'_> {
    pub(super) async fn retired(&self, state: &Snapshot, bound: NonZero<usize>) -> Vec<Result<(Target, Effect), Outcome>> {
        let is_retired = |request: &&Retirement| state.record(&(&request.machine).into()).is_some_and(|record| record.removed().is_some());
        let requests = self.named.retire_machines.iter().filter(|request| !is_retired(request));
        let reviewing = stream::iter(requests).map(async |request| answered(Address::from(&request.machine).into(), self.retirable(request, state).await.map(Effect::Machine)));
        reviewing.buffered(bound.get()).collect().await
    }

    async fn retirable(&self, request: &Retirement, state: &Snapshot) -> Result<ProviderImpact, DeploymentError> {
        let Retirement { machine, capacity, storage, .. } = request;
        let volumes = state.volumes.on(machine.name()).cloned().collect::<BTreeSet<_>>();
        let protected_data = || volumes.iter().filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(state, owner));
        self.protection(state, &machine.into()).or_else(protected_data).map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
        let object = owned(request, state)?;
        let impact = self.allocation(state, machine.name(), capacity, *storage, &object).await?;
        if let Some(Allocation { disks, .. }) = impact.allocation.as_ref().filter(|allocation| allocation.power != PowerState::Deleting) {
            (!serves(state, machine)? && !occupied(state, machine)?).ok_or_else(in_use)?;
            match storage {
                StorageDisposition::Retain if disks.iter().any(|disk| disk.id.is_none()) =>
                    Err(RemovalError::refused("its provider cannot keep the disk it boots from. State `delete` as its `storage` to lose that disk with the server")),
                StorageDisposition::Delete if !volumes.is_empty() => Err(RemovalError::refused(format!("retirement would erase durable storage for {}", volumes.iter().join(", ")))),
                StorageDisposition::Retain | StorageDisposition::Delete => Ok(()),
            }?;
        }
        Ok(ProviderImpact { volumes, ..impact })
    }

    async fn allocation(&self, state: &Snapshot, name: &Name, capacity: &Capacity, storage: StorageDisposition, object: &ObjectReference) -> Result<ProviderImpact, DeploymentError> {
        let account = self.operator.supplier_accounts().await?.compute(capacity, Some(&object.identity.id)).await?;
        let (machines, disposition) = (account.machines(), retention(storage));
        let found = servers::current(machines, object).await?;
        if let Some(server) = found.as_ref().filter(|found| found.observed.power != PowerState::Deleting) {
            Aliases::read(&self.operator.connections(self.named), state).await?.exclusive(name, capacity, object)?;
            OptionFuture::from(account.compute().suppliers().disks.map(|disks| check_exclusive(disks, server, Some(disposition)))).await.transpose()?;
        }
        let allocation = found.map(|Observation { observed: Machine { power, removal, disks, .. }, .. }| Allocation {
            power,
            removal,
            disks: disks.into_iter().map(|disk| MachineDisk { retention: disposition.for_disk(&disk), ..disk }).collect(),
        });
        let (id, immutable_id) = (object.identity.id.clone(), object.identity.immutable.clone());
        Ok(ProviderImpact { provider: machines.provider(), id, immutable_id, storage, volumes: BTreeSet::new(), allocation })
    }
}

fn serves(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let (name, on) = (machine.name(), serde_json::to_value(machine)?);
    let released = state.releasing().filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
    let mut units = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_) | Segment::Daemon(_)])).flat_map(|(_, record)| record.live());
    Ok(released.iter().any(|running| running.on(name).next().is_some()) || units.any(|request| request.work.get("on") == Some(&on)))
}

fn owned(Retirement { machine, capacity, provider_id, .. }: &Retirement, state: &Snapshot) -> Result<ObjectReference, DeploymentError> {
    let unmatched = || RemovalError::refused("the machine has no matching native allocation or adoption record for this account and location");
    let provider = provider(capacity).ok_or_else(|| RemovalError::refused("the provider does not expose retirement of this machine"))?;
    let address = Address::from(machine);
    let object = state.removable(&address)?.filter(|object| object.owner.is_some() && is_same(provider, &object.identity.id, provider_id.as_ref())).ok_or_else(unmatched)?;
    let order = state.record(&address).and_then(|record| record.current.as_ref()).map(Order::recorded).transpose()?.flatten();
    let is_here = order.is_some_and(|order| order.capacity.provider_scope() == capacity.provider_scope());
    Ok(is_here.then_some(object).ok_or_else(unmatched)?)
}

// --- [ROUTES]

impl Inputs<'_> {
    pub(super) async fn withdrawn(
        &self,
        state: &Snapshot,
        selection: &Selection,
        (machines, unread): (&BTreeMap<Name, Runtime>, &[Outcome]),
        bound: NonZero<usize>,
    ) -> Vec<Result<(Target, Effect), Outcome>> {
        let obsolete = state.records.iter().filter(|(address, record)| !record.is_vacant() && address.kind() == Kind::Route && !self.declares(address));
        let is_unread = |machine: &Id<{ Kind::Machine }>| unread.iter().any(|outcome| outcome.blocks_retirement() && outcome.target == Target::Resource(machine.into()));
        let gateway = |machine: &Id<{ Kind::Machine }>| match (selection, machines.get(machine.name())) {
            (_, None) if is_unread(machine) => Err(DeploymentError::from(RemovalError::refused(format!(
                "{machine} answers for this name and could not be read. Run `destroy` once it is back, or drop it from `machines` if it is gone"
            )))),
            (Selection::Workloads, _) | (_, None) => Ok(None),
            (Selection::Obsolete { .. }, Some(runtime)) => Ok(Some(&runtime.docker)),
        };
        let reading = stream::iter(obsolete).map(async |(address, _)| match self.protection(state, address) {
            Some(reason) => Some(Err(Outcome::kept(address.clone(), reason))),
            None => {
                let records = dns::withdrawn(&self.operator, gateway, address, state).await.transpose()?;
                Some(answered(address.clone().into(), records.map(Effect::Records)))
            }
        });
        reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().flatten().collect()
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
    pub(super) async fn expired(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        match dns::expiry(&self.suppliers.claim.state(), |_| true)? {
            None => Ok(()),
            Some(left) => Ok(step.idle(sleep(left)).await?),
        }
    }

    pub(super) async fn supply(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        let reviewed = self.reviewed(address)?;
        let is_allocated = matches!(reviewed, Effect::Machine(ProviderImpact { allocation: Some(_), .. }));
        (!(self.is_blocked && is_allocated)).ok_or_else(in_use)?;
        let state = self.suppliers.claim.state();
        if matches!(address.kind(), Kind::Tunnel | Kind::Zone) && dns::routed_resources(&state, |_| true)?.contains(address) {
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
                Some(Effect::Machine(self.inputs.retirable(request, &state).await?))
            }
            (_, Kind::Disk | Kind::Snapshot | Kind::Address | Kind::Image) =>
                Some(Effect::Object(self.inputs.look(&state, address).await?.map_err(|reason| RemovalError::refused(reason.to_string()))?)),
            _ => None,
        };
        current.is_none_or(|current| reviewed.is_confirmed(&current)).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        Box::pin(Suppliers { state: &state, ..self.suppliers }.perform(step, None)).await
    }

    pub(super) async fn order(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let (target, state) = (&step.change.address, &self.suppliers.claim.state());
        let reviewed = self.reviewed(target)?;
        let order = self.inputs.failed_order(state, target).await?;
        reviewed.is_confirmed(&order.effect).ok_or_else(|| refused(target, "its observed object changed after review"))?;
        order.remove(self.inputs.operator.supplier_accounts().await?, state, step).await
    }
}
