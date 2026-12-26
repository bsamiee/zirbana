use core::num::NonZero;
use std::collections::BTreeSet;

use futures::{StreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana::hosting::HostedService;
use zirbana::machine::{Capacity, StorageDisposition};
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::{Provider, Recorded, Supplier};
use zirbana_compute::{disks::check_exclusive, machines::PowerState};
use zirbana_managed_databases::servers::Server;
use zirbana_provisioning::execution::{ChangeError, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;
use zirbana_provisioning::supplier::Native;
use zirbana_virtual_networks::group::{Goal, Members};

use super::discovery::Inputs;
use super::report::{Effect, Outcome, Reason, Settlement};
use super::{
    RemovalError, protected,
    resources::{asset, impact},
};
use crate::accounts::compute::retention;
use crate::machines::servers;
use crate::state::Snapshot;
use crate::storage::{AssetWork, refused};
use crate::{
    DeploymentError,
    ingress::{dns, edge},
};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn key(address: &Address) -> Option<(Address, Uuid)> {
    match address.segments() {
        [.., Segment::Order(order)] => Some((address.parent()?, *order)),
        _ => None,
    }
}

pub(super) fn request<'state>(state: &'state Snapshot, owner: &Address, order: Uuid) -> Option<&'state Request<Address>> {
    state.record(owner)?.left.iter().find(|request| request.id == order && matches!(request.outcome, Some(Err(_))))
}

impl Inputs<'_> {
    pub(super) async fn orders(&self, state: &Snapshot, data: &BTreeSet<String>, bound: NonZero<usize>) -> Vec<Result<(super::report::Target, Effect), Outcome>> {
        let selected = data.iter().filter_map(|text| text.parse::<Address>().ok().filter(|target| key(target).is_some())).collect::<BTreeSet<_>>();
        let retained = state
            .records
            .iter()
            .flat_map(|(owner, record)| record.left.iter().filter(|request| request.object().is_ok_and(|held| held.is_some())).map(|request| owner.child(Segment::Order(request.id))));
        let results = stream::iter(&selected).map(async |target| {
            let result = match key(target).and_then(|(owner, id)| request(state, &owner, id).map(|request| (owner, request))) {
                Some((owner, request)) => self.order(state, target, &owner, request, None).await,
                None if state.record(target).is_some_and(|record| record.removed().is_some()) => return Err(Outcome { target: target.clone().into(), settlement: Settlement::Absent }),
                None => Err(refused(target, "has no recorded failed order")),
            };
            result.map(|effect| (target.clone().into(), effect)).map_err(|error| Outcome::unavailable(target.clone(), error))
        });
        let mut results = results.buffered(bound.get()).collect::<Vec<_>>().await;
        results.extend(retained.filter(|target| !selected.contains(target)).map(|target| {
            let reason = Reason::Stated(format!("a failed supplier order remains. Name `{target}` with `--delete` to retire it"));
            Err(Outcome::kept(target, reason))
        }));
        results
    }

    pub(super) async fn order(
        &self,
        state: &Snapshot,
        target: &Address,
        owner: &Address,
        request: &Request<Address>,
        effect: Option<(&Effect, &mut Step<'_, Address, DeploymentError>)>,
    ) -> Result<Effect, DeploymentError> {
        let object = request
            .object()
            .map_err(|fault| ChangeError { address: owner.clone(), request: Some(request.id), fault })?
            .filter(|held| held.owner == Some(request.id))
            .ok_or_else(|| refused(target, "has no verified object of its failed order"))?;
        self.protection(state, owner).map_or(Ok(()), |held| Err(RemovalError::refused(protected(held))))?;
        state.record(owner).and_then(|record| record.open()).is_none_or(|open| open.action == Action::Remove).then_some(()).ok_or_else(|| refused(target, "the resource has an unfinished request"))?;
        let unreferenced = |provider: Provider| {
            let active = state.standing().filter(|held| Kind::from(held.root()) == Kind::from(owner.root())).map(|address| state.removable(address)).filter_map(Result::transpose);
            let in_use = active.process_results(|mut active| active.any(|held| held.owner == object.owner || object.same_resource(provider, &held)))?;
            (!in_use).ok_or_else(|| refused(target, "the object is still recorded by an active resource"))
        };

        let accounts = self.operator.supplier_accounts().await?;
        match owner.segments() {
            [Segment::Machine(name)] => {
                let capacity = &serde_path_to_error::deserialize::<_, Capacity>(request.work.get("capacity").unwrap_or(&serde_json::Value::Null))?;
                let account = accounts.compute(capacity, Some(&object.identity.id)).await?;
                let machines = account.machines();
                unreferenced(machines.provider())?;
                let found = servers::standing(machines, &object).await?;
                if found.is_some() {
                    self.operator.connections(self.named).exclusive(state, name, capacity, &object).await?;
                }
                let storage = StorageDisposition::Delete;
                (found.is_none() || state.held(owner)?.is_some() || state.volumes.on(name).next().is_none()).ok_or_else(|| refused(target, "durable storage still belongs to this machine address"))?;
                if let Some(server) = found.as_ref().filter(|found| found.observed.power != PowerState::Deleting)
                    && let Some(disks) = account.compute().suppliers().disks
                {
                    check_exclusive(disks, server, Some(retention(storage))).await?;
                }
                let machine = impact(machines.provider(), object.clone(), storage, BTreeSet::new(), found);
                let native = machine.allocation.as_ref().map(|_| object.identity.id.clone());
                let (observed, step) = approved(target, &object, native, Some(machine), effect)?;
                if let Some(step) = step {
                    Box::pin(servers::retire(accounts, capacity, storage, &object, step)).await?;
                }
                Ok(observed)
            }
            [Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)] => {
                let work = AssetWork::open(owner, &self.recorded, accounts, state.into()).await?;
                unreferenced(work.provider())?;
                let found = asset(&work, Some(&object), |_| true).await?.map_err(|reason| refused(target, reason.to_string()))?;
                let (observed, step) = approved(target, &object, found, None, effect)?;
                if let Some(step) = step {
                    work.remove(&object, step).await?;
                }
                Ok(observed)
            }
            [Segment::Network(_), ..] => {
                let topology = self.topology(accounts);
                let native = topology.open(state.into()).await?;
                let group = topology.group(&native, owner, Goal::Absent)?.ok_or_else(|| refused(target, "has no recorded network component"))?;
                let supplier: &dyn Supplier<Members> = &group;
                unreferenced(supplier.provider())?;
                let found = supplier.recorded(&object).await?;
                if let Some(found) = &found {
                    let direct = topology.keys(owner).iter().any(|key| found.observed.found.get(key).is_some_and(|member| member.is(supplier.provider(), &object.identity)));
                    (direct && !found.observed.is_default()).ok_or_else(|| refused(target, "the recorded network component cannot be removed independently"))?;
                    let occupants = topology.others(state, owner, &[], Some(&object)).await?;
                    occupants.is_empty().ok_or_else(|| refused(target, format!("it still holds {}", occupants.iter().format(", "))))?;
                }
                let (observed, step) = approved(target, &object, found.map(|found| found.identity.id), None, effect)?;
                if let Some(step) = step {
                    step.remove(supplier, &object).await?;
                }
                Ok(observed)
            }
            [Segment::Instance(_), Segment::Runtime | Segment::Backup] => {
                let provider = request.work.get("provider").or_else(|| request.work.get("offering")).unwrap_or(&serde_json::Value::Null);
                let offering: HostedService = serde_path_to_error::deserialize(provider)?;
                let account = accounts.database_account(owner, &offering).await?;
                let supplier: &dyn Supplier<Server> = &*account;
                unreferenced(supplier.provider())?;
                resolve(supplier, target, object, effect).await
            }
            [Segment::Zone(_)] => {
                let zone = serde_path_to_error::deserialize::<_, DnsZone>(&request.work)?;
                let client = accounts.zone_provider(&zone).await?.ok_or_else(|| refused(target, "has no recorded zone provider"))?;
                unreferenced(client.provider())?;
                if let Some(bound) = dns::opened(accounts, &zone, &object.identity.id, object.account.as_deref()).await? {
                    bound.other_records(&BTreeSet::new()).await?.is_empty().ok_or_else(|| refused(target, "the zone still holds DNS records"))?;
                }
                resolve::<zirbana_dns::zones::Zone>(&*client, target, object, effect).await
            }
            [Segment::Zone(_), Segment::Tunnel] => {
                let tunnels = edge::client(&self.recorded, accounts, owner).await?;
                unreferenced(tunnels.provider())?;
                (!dns::routed_resources(state, |_| true)?.contains(owner)).ok_or_else(|| refused(target, "a route still awaits DNS withdrawal"))?;
                resolve(&*tunnels, target, object, effect).await
            }
            _ => Err(refused(target, "has no supplier that can remove this generation independently")),
        }
    }
}

fn approved<'step, 'run>(
    target: &Address,
    object: &Recorded,
    found: Option<String>,
    machine: Option<super::report::ProviderImpact>,
    effect: Option<(&Effect, &'step mut Step<'run, Address, DeploymentError>)>,
) -> Result<(Effect, Option<&'step mut Step<'run, Address, DeploymentError>>), DeploymentError> {
    let observed = Effect::Order { object: object.clone(), found, machine };
    match effect {
        Some((reviewed, _)) if !reviewed.is_confirmed(&observed) => Err(refused(target, "its observed object changed after review")),
        _ => Ok((observed, effect.map(|(_, step)| step))),
    }
}

async fn resolve<T: Native>(supplier: &dyn Supplier<T>, target: &Address, object: Recorded, effect: Option<(&Effect, &mut Step<'_, Address, DeploymentError>)>) -> Result<Effect, DeploymentError> {
    let found = supplier.recorded(&object).await?.map(|found| found.identity.id);
    let (observed, step) = approved(target, &object, found, None, effect)?;
    if let Some(step) = step {
        step.remove(supplier, &object).await?;
    }
    Ok(observed)
}
