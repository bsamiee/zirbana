use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::machine::{Capacity, Retirement, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::{ObjectReference, Observation, Resource, Supplier};
use zirbana_compute::attachments::Attachment;
use zirbana_compute::machines::{Machine, MachineDisk, PowerState};
use zirbana_dns::zones::Zone;
use zirbana_edge::Tunnel;
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Request;
use zirbana_volumes::filesystems::MountTarget;

use super::hosts::running;
use super::report::{Allocation, Effect, Reason, ServerRemoval};
use super::selection::Survey;
use super::{Removing, in_use, refusal};
use crate::DeploymentError;
use crate::accounts::compute::{AssetDetails, provider, retention};
use crate::errors::refused;
use crate::host::each;
use crate::machines::aliases::Aliases;
use crate::machines::filesystems::hosted;
use crate::machines::servers;
use crate::machines::storage::AssetWork;
use crate::network::ingress::{Entrances, dns};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::volumes::VolumeEntry;
use crate::state::work::certificates::AuthorityAccount;
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};
use crate::suppliers::{Held, Suppliers};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOOKUP]

impl Survey<'_> {
    async fn find(&self, owner: &Address, work: &Work, object: &ObjectReference) -> Result<Option<String>, DeploymentError> {
        match self.as_recorded().held(owner, work, self.state).await? {
            Held::Asset(asset) => self.find_asset(&asset, object).await,
            Held::Network(operator) => component(&operator, self.state, owner, object).await,
            Held::Server(account) => shown(&*account as &dyn Supplier<Server>, object, |server| server.identity.id).await,
            Held::Filesystem(account) => hosted::describe(&*account, object).await,
            Held::MountTarget(account) => shown::<MountTarget>(&*account, object, |target| target.identity.id).await,
            Held::Zone(zones) => shown::<Zone>(&*zones, object, |zone| zone.observed.to_string()).await,
            Held::Tunnel(tunnels) => shown::<Tunnel>(&*tunnels, object, |tunnel| tunnel.identity.id).await,
        }
    }

    async fn find_asset(&self, work: &AssetWork<'_>, object: &ObjectReference) -> Result<Option<String>, DeploymentError> {
        let Some(found) = work.recorded(object).await? else { return Ok(None) };
        let requests = self.operator.environment.retire_machines.iter().filter(|request| provider(&request.capacity) == Some(work.provider()));
        let retiring = requests.filter_map(|request| self.state.object(&(&request.machine).into())).collect::<Vec<_>>();
        let is_retiring =
            |held: &Attachment| retiring.iter().any(|&retired| held.is_at(&retired.into()) && object.account.as_ref().zip(retired.account.as_ref()).is_none_or(|(account, owner)| account == owner));
        match (&found.observed, found.observed.attachments().iter().find(|attached| !is_retiring(attached))) {
            (AssetDetails::Address(_), _) if found.owner.is_none() && found.identity.id == found.identity.immutable =>
                Err(Reason::Stated("the provider cannot identify this address reservation for release".to_owned()).into()),
            (_, Some(attached)) => Err(Reason::Stated(format!("it is attached to machine {}", attached.machine)).into()),
            (AssetDetails::Address(address), None) => Ok(Some(address.ip.map_or_else(|| found.identity.id.clone(), |ip| ip.to_string()))),
            (AssetDetails::Disk(disk), None) => Ok(Some(disk.bytes.map_or_else(|| found.identity.id.clone(), |bytes| format!("{} of {}", found.identity.id, bytesize::ByteSize(bytes))))),
            (AssetDetails::Snapshot(_) | AssetDetails::Image(_), None) => Ok(Some(found.identity.id.clone())),
        }
    }

    pub(super) async fn look(&self, target: &Address) -> Result<Effect, DeploymentError> {
        let request = self.state.current(target).ok_or_else(|| refused(target, "has no recorded request"))?;
        let found = match self.state.object(target) {
            _ if matches!(target.root(), Segment::Network(_)) => self.as_recorded().topology(self.state).find(target).await?,
            None => self.state.outputs::<AuthorityAccount>(target).map(|account| format!("account {account}")),
            Some(object) => self.find(target, &request.work, object).await?,
        };
        Ok(Effect::Object(found))
    }

    pub(super) async fn unnamed(&self, target: &Address) -> Result<Option<String>, DeploymentError> {
        let (state, recorded) = (self.state, self.as_recorded());
        let others = match StepKind::of(target) {
            Some(StepKind::ServerRuntime(_)) => {
                let server = target.parent().and_then(|address| state.services.server(&address));
                let shares = server.and_then(|(_, held)| held.ownership.as_deref()).into_iter().flat_map(|held| &held.shares);
                let known = shares.filter(|(_, owner)| self.is_chosen(owner)).map(|(name, _)| name.as_str()).collect();
                self.operator.administer_former(state, target, state.object(target), async |server| Ok(server.other_databases(&known).await?)).await?.unwrap_or_default()
            }
            Some(StepKind::SharedFilesystem(_)) => recorded.other_mount_targets(target, state).await?,
            Some(StepKind::Zone(_)) => recorded.foreign_records(state, target).await?,
            Some(StepKind::Tunnel(_)) => recorded.foreign_rules(state, target).await?,
            _ if matches!(target.root(), Segment::Network(_)) => recorded.topology(state).others(target, &self.operator.environment.retire_machines, None).await?,
            _ => BTreeSet::new(),
        };
        Ok((!others.is_empty()).then(|| format!("it also holds {}, which nobody named", others.iter().join(", "))))
    }
}

async fn shown<T: Resource>(supplier: &dyn Supplier<T>, object: &ObjectReference, show: impl FnOnce(Observation<T>) -> String) -> Result<Option<String>, DeploymentError> {
    Ok(supplier.recorded(object).await?.map(show))
}

async fn component(operator: &Operator<'_>, state: &Snapshot, owner: &Address, object: &ObjectReference) -> Result<Option<String>, DeploymentError> {
    let topology = operator.topology(state);
    let native = topology.open(state.into()).await?;
    let keys = topology.components(&native, owner)?;
    let joined = || Reason::Stated("the recorded network component cannot be removed independently".to_owned());
    let [key] = keys.as_slice() else { return Err(joined().into()) };
    let Some(found) = native.recorded(key, Some(object)).await? else { return Ok(None) };
    let is_separate = found.identity == object.identity && !found.observed.is_default();
    is_separate.then_some(Some(found.identity.id)).ok_or_else(|| joined().into())
}

// --- [FAILED_ORDERS]

pub(super) fn failed<'state>(state: &'state Snapshot, owner: &Address, order: Uuid) -> Option<&'state Request<Infrastructure>> {
    state.record(owner)?.abandoned.iter().find(|request| request.id == order)
}

pub(super) fn order_at(state: &Snapshot, owner: &Address) -> Option<Address> {
    let mut removed = state.records.iter().filter(|(held, record)| record.removed().is_some() && held.order().is_some_and(|(parent, _)| parent == *owner)).map(|(held, _)| held.clone());
    match (state.lone_order(owner), state.record(owner)) {
        (Some(order), _) => Some(owner.child(Segment::Order(order.id))),
        (None, None) => removed.next(),
        (None, Some(_)) => None,
    }
}

pub(super) fn was_removed(state: &Snapshot, target: &Address) -> bool {
    let is_removed = |address: &Address| state.record(address).is_some_and(|record| record.removed().is_some());
    target.order().map_or_else(|| is_removed(target), |(owner, order)| failed(state, &owner, order).is_none() && (is_removed(target) || is_removed(&owner)))
}

pub(super) fn without<'state, 'found>(state: &'state Snapshot, removed: impl IntoIterator<Item = &'found Address>) -> Cow<'state, Snapshot> {
    removed.into_iter().filter_map(Address::order).fold(Cow::Borrowed(state), |mut state, (owner, order)| {
        state.to_mut().forget_order(&owner, order);
        state
    })
}

impl<'run> Survey<'run> {
    pub(super) async fn orders(&self) -> Vec<(Address, Result<Effect, DeploymentError>)> {
        let left = self.state.all_records().filter(|(owner, _)| !self.retires_order(self.state, owner));
        let left = left.flat_map(|(owner, record)| record.abandoned.iter().filter(|request| request.object().is_some()).map(move |request| (owner.child(Segment::Order(request.id)), request.action)));
        let left = left.collect::<BTreeMap<_, _>>();
        let selected = match self.selection.data() {
            Some(data) => data.iter().filter(|target| target.order().is_some()).collect::<BTreeSet<_>>(),
            None if self.is_disposable() => left.keys().collect(),
            None => return Vec::new(),
        };
        let kept = left.iter().filter(|(target, _)| !selected.contains(target)).map(|(target, action)| {
            let reason = match action {
                Action::Adopt => format!("its adoption failed, and the object stays as it is. Name `{target}` with `--delete` to release it, or adopt it by its ID"),
                _ => format!("a failed supplier order remains. Name `{target}` with `--delete` to retire it"),
            };
            (target.clone(), Err(Reason::Stated(reason).into()))
        });
        let standing = selected.iter().copied().filter(|target| !was_removed(self.state, target));
        let reviewed = each(standing, self.operator.run.parallel, async |target| (target.clone(), self.failed_order(target).await)).await;
        reviewed.into_iter().chain(kept).collect()
    }

    fn failed_request(&self, target: &Address) -> Result<(Address, &'run Request<Infrastructure>, &'run ObjectReference), DeploymentError> {
        let state = self.state;
        let unrecorded = || refused(target, "has no recorded failed order");
        let (owner, order) = target.order().or_else(|| Some((target.clone(), state.lone_order(target)?.id))).ok_or_else(unrecorded)?;
        let request = failed(state, &owner, order).ok_or_else(unrecorded)?;
        let object = request.object().filter(|object| object.owner == Some(request.id)).ok_or_else(|| refused(target, "has no verified object of its failed order"))?;
        let is_settled = state.record(&owner).and_then(|record| record.open()).is_none_or(|open| open.action == Action::Remove);
        is_settled.then_some((owner, request, object)).ok_or_else(|| refused(target, "the resource has an unfinished request"))
    }

    async fn failed_order(&self, target: &Address) -> Result<Effect, DeploymentError> {
        let (state, (owner, request, object)) = (self.state, self.failed_request(target)?);
        if request.action == Action::Adopt {
            return Ok(Effect::Release(located(&object.identity.id, object)));
        }
        let mut active = state.resources().filter(|address| Kind::from(address.root()) == Kind::from(owner.root())).filter_map(|address| state.object(address));
        let is_active = active.any(|current| current.owner == object.owner || object.same_resource(current));
        (!is_active).ok_or_else(|| refused(target, "the object is still recorded by an active resource"))?;
        if let (Some(StepKind::Machine(name)), Work::Machine(order)) = (StepKind::of(&owner), &request.work) {
            let removal = self.server_removal(name, &order.capacity, StorageDisposition::Delete, object).await?;
            let is_separate = removal.allocation.is_none() || state.object(&owner).is_some() || state.volumes.stored_on(name).next().is_none();
            is_separate.ok_or_else(|| refused(target, "durable storage still belongs to this machine address"))?;
            return Ok(if removal.allocation.is_some() { Effect::Server(removal) } else { Effect::Object(None) });
        }
        let found = self.find(&owner, &request.work, object).await.map_err(|error| error.at(target.clone()))?;
        let occupants = match &request.work {
            Work::Network(_) if found.is_some() => self.as_recorded().topology(state).others(&owner, &[], Some(object)).await?,
            Work::Zone(zone) if found.is_some() => {
                let zone = self.operator.accounts.recorded_zone(zone, &object.identity.id, object.account.as_deref()).await?;
                let zone = zone.ok_or_else(|| refused(target, "is gone at its supplier. Review the removal again"))?;
                zone.contents().await?.into_iter().map(|row| row.observed.key.to_string()).collect()
            }
            Work::Tunnel(_) if dns::routed_resources(state, |_| true).contains(&owner) => return Err(refused(target, "a route still awaits DNS withdrawal")),
            _ => BTreeSet::new(),
        };
        occupants.is_empty().ok_or_else(|| refused(target, format!("it still holds {}", occupants.iter().format(", "))))?;
        Ok(Effect::Object(found.map(|found| located(&format!("{found} of the failed order"), object))))
    }
}

fn located(found: &str, object: &ObjectReference) -> String {
    let provider = object.scope.iter().map(|scope| format!(" at {}", scope.supplier()));
    let account = object.account.iter().map(|account| format!(" in account {account}"));
    format!("{found}{}", provider.chain(account).format(""))
}

// --- [MACHINES]

impl Survey<'_> {
    pub(super) async fn retired(&self) -> Vec<(Address, Result<Effect, DeploymentError>)> {
        let is_retired = |request: &&Retirement| self.state.record(&(&request.machine).into()).is_some_and(|record| record.removed().is_some());
        let requests = self.retiring.values().copied().filter(|request| !is_retired(request));
        each(requests, self.operator.run.parallel, async |request| (Address::from(&request.machine), self.retirable(request).await)).await
    }

    async fn retirable(&self, request: &Retirement) -> Result<Effect, DeploymentError> {
        let (state, Retirement { machine, capacity, storage, .. }) = (self.state, request);
        let volumes = state.volumes.stored_on(machine.name()).map(VolumeEntry::owner).collect::<BTreeSet<_>>();
        let protected_data = || volumes.iter().filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(owner));
        let stranding = || self.stranding(&machine.into(), |name| self.departing.contains_key(name));
        self.protection(&machine.into()).or_else(protected_data).or_else(stranding).map_or(Ok(()), |reason| Err(refusal(reason.to_string())))?;
        let (address, object) = (Address::from(machine), owned(request, state)?);
        if state.lone_order(&address).is_some_and(|order| order.action == Action::Adopt) {
            return self.failed_order(&address).await;
        }
        let removal = self.server_removal(machine.name(), capacity, *storage, object).await?;
        if let Some(Allocation { disks, .. }) = removal.allocation.as_ref().filter(|allocation| allocation.power != PowerState::Deleting) {
            (!state.is_occupied(machine) && running(state).all(|(on, _)| on != machine)).ok_or_else(in_use)?;
            let leaving = self.leaving();
            state.mounted_elsewhere(machine.name(), |client| leaving.contains(client)).map_or(Ok(()), |served| Err(refusal(served)))?;
            match storage {
                StorageDisposition::Retain if disks.iter().any(|disk| disk.id.is_none()) =>
                    Err(refusal("its provider cannot keep the disk it boots from. State `delete` as its `storage` to lose that disk with the server")),
                StorageDisposition::Delete if !volumes.is_empty() => Err(refusal(format!("retirement would erase durable storage for {}", volumes.iter().join(", ")))),
                StorageDisposition::Retain | StorageDisposition::Delete => Ok(()),
            }?;
        }
        Ok(Effect::Server(ServerRemoval { volumes, ..removal }))
    }

    async fn server_removal(&self, name: &Name, capacity: &Capacity, storage: StorageDisposition, object: &ObjectReference) -> Result<ServerRemoval, DeploymentError> {
        let account = self.operator.accounts.compute(capacity, Some(&object.identity.id)).await?;
        let (machines, disposition) = (account.machines(), retention(storage));
        let found = servers::current(machines, object).await?;
        if let Some(server) = found.as_ref().filter(|found| found.observed.power != PowerState::Deleting) {
            Aliases::read(self.operator, self.state).await?.exclusive(name, capacity, object)?;
            account.compute().check_disks(server, disposition).await?;
        }
        let allocation = found.map(|Observation { observed: Machine { power, lifecycle, disks, .. }, .. }| Allocation {
            power,
            lifecycle,
            disks: disks.into_iter().map(|disk| MachineDisk { retention: disposition.for_disk(&disk), ..disk }).collect(),
        });
        let (id, immutable_id) = (object.identity.id.clone(), object.identity.immutable.clone());
        Ok(ServerRemoval { provider: machines.provider(), id, immutable_id, storage, volumes: BTreeSet::new(), allocation })
    }
}

fn owned<'state>(Retirement { machine, capacity, provider_id, .. }: &Retirement, state: &'state Snapshot) -> Result<&'state ObjectReference, DeploymentError> {
    let unmatched = || refusal("the machine has no matching native allocation or adoption record for this account and location");
    provider(capacity).is_some().ok_or_else(|| refusal("the provider does not expose retirement of this machine"))?;
    let address = Address::from(machine);
    let object = state.removable(&address).filter(|object| object.owner.is_some() && object.identity.id.eq_ignore_ascii_case(provider_id.as_ref())).ok_or_else(unmatched)?;
    let work = state.work(&address).or_else(|| Some(&state.lone_order(&address)?.work));
    let is_here = matches!(work, Some(Work::Machine(order)) if order.capacity.shares_location(capacity));
    is_here.then_some(object).ok_or_else(unmatched)
}

// --- [NAMES]

impl Survey<'_> {
    pub(super) async fn withdrawn(&self) -> Vec<(Address, Result<Effect, DeploymentError>)> {
        let (state, is_whole) = (self.state, self.selection.is_whole());
        let applied = state.occupied().filter_map(|address| if let [Segment::Route(host)] = address.segments() { Some(host) } else { None });
        let hosts = applied.chain(state.names().map(|(host, _)| host)).map(|host| (Address::from(StepKind::Route(host)), host)).collect::<BTreeMap<_, _>>();
        let obsolete = hosts.into_iter().filter(|(address, _)| !self.declares(address));
        let require_unused = |address: &Address, is_used: bool| match self.protection(address) {
            Some(reason) => Err(DeploymentError::from(reason)),
            None => (is_whole || !is_used).ok_or_else(|| refused(address, "still answers at a hostname. Run `apply` to take its route down first")),
        };
        let reading = each(obsolete, self.operator.run.parallel, async |(address, host)| {
            let reviewing = async {
                require_unused(&address, state.leads(host))?;
                self.operator.withdrawn_records(state, host).await.map(Effect::Records)
            };
            (address.clone(), reviewing.await)
        });
        let declared = self.placed.as_ref().map_or_default(|_| self.operator.route_certificates());
        let issued = state.undeclared_certificates(&declared).map(|(address, held)| (address.clone(), require_unused(address, state.is_presented(address)).map(|()| Effect::Object(Some(held)))));
        reading.await.into_iter().chain(issued).collect()
    }
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn supply(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, effect: &Effect) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (claimed, state) = (&self.claimed, self.claimed.state());
        let (address, survey) = (&step.change.address, self.survey(&state));
        let is_allocated = matches!(effect, Effect::Server(ServerRemoval { allocation: Some(_), .. }));
        (!(self.is_blocked && is_allocated)).ok_or_else(in_use)?;
        if matches!(address.kind(), Kind::Tunnel | Kind::Zone) && dns::routed_resources(&state, |_| true).contains(address) {
            return Err(refusal("a route still awaits DNS withdrawal"));
        }
        let unnamed = OptionFuture::from(self.plan.selection.data().map(|_| survey.unnamed(address))).await.transpose()?.flatten();
        unnamed.map_or(Ok(()), |reason| Err(refusal(reason)))?;
        if is_allocated {
            dns::await_expiry(step, &state, |_| true).await?;
        }
        let kind = StepKind::of(address);
        let current = match (effect, kind) {
            (Effect::Server(_), _) => Some(survey.retirable(self.inputs.retiring.get(address).ok_or_else(|| self.plan.changed(address))?).await?),
            (_, Some(StepKind::Asset(_) | StepKind::SharedFilesystem(_))) => Some(survey.look(address).await?),
            _ => None,
        };
        current.is_none_or(|current| effect.is_confirmed(&current)).ok_or_else(|| self.plan.changed(address))?;
        match (kind, effect) {
            (Some(StepKind::Route(host)), _) => Box::pin(Entrances::new(claimed).withdraw_name(host, step)).await,
            (Some(StepKind::Certificate(_)), _) if step.change.action != Action::Remove => Box::pin(claimed.enrollment().issue(None, step)).await,
            (Some(StepKind::Certificate(host)), _) => Box::pin(Entrances::new(claimed).withdraw_certificate(host)).await.map(|()| Outputs::default()),
            (Some(StepKind::Cluster(_)), Effect::Forgotten(_)) => Ok(Outputs::default()),
            (Some(StepKind::Cluster(_)), _) => Box::pin(claimed.remove_cluster(step)).await,
            _ => {
                let dockers = self.machines.iter().map(|(machine, runtime)| (machine.clone(), runtime.docker.clone())).collect();
                let suppliers = Suppliers { claimed: *claimed, state: &state, dockers: &dockers, leaving: self.inputs.leaving(), .. };
                Box::pin(suppliers.perform(step, None)).await
            }
        }
    }

    pub(super) async fn order(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, effect: &Effect) -> Result<(), DeploymentError> {
        let (target, state, accounts) = (&step.change.address, self.claimed.state(), &self.claimed.accounts);
        let survey = self.survey(&state);
        effect.is_confirmed(&survey.failed_order(target).await?).ok_or_else(|| refused(target, "its observed object changed after review"))?;
        let (owner, request, object) = survey.failed_request(target)?;
        let is_adopted = request.action == Action::Adopt;
        match &request.work {
            Work::Machine(order) if is_adopted => {
                let account = accounts.compute(&order.capacity, Some(&object.identity.id)).await?;
                Ok(step.release(account.machines(), object).await?)
            }
            Work::Machine(order) => Box::pin(servers::retire(accounts, &order.capacity, StorageDisposition::Delete, object, step)).await.map(drop),
            work => self.claimed.held(&owner, work, &state).await?.remove(&owner, object, is_adopted, &state, step).await,
        }
    }
}
