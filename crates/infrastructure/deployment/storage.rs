use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use petgraph::algo::toposort;
use petgraph::graph::DiGraph;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::assets::{AddressSource, Asset, AssetKey, DiskPlacement, DiskSlot, DiskSource, SnapshotSource};
use zirbana::machine::{Capacity, Machine, Server};
use zirbana::names::Name;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_vendors::account::Accounts;
use zirbana_vendors::compute::Instance;
use zirbana_vendors::compute::assets::{Assets, Change, Details, Identity, Lookup, Object, Receipt, Resource};
use zirbana_vendors::compute::lifecycle::{Completion, OwnedInstance};

use crate::DeploymentError;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Evidence {
    scope: serde_json::Value,
    submitted: Option<Receipt>,
    observed: Option<Identity>,
}

#[derive(Debug, thiserror::Error)]
enum WaitError {
    #[error("the provider has yet to confirm the requested effect")]
    Pending,
    #[error(transparent)]
    Provider(#[from] DeploymentError),
}

struct AssetWork<'definition> {
    asset: &'definition Asset,
    scope: &'definition Machine,
    api: Assets<'definition>,
    environment: &'definition Environment,
    deadline: Option<Instant>,
}

impl<'definition> AssetWork<'definition> {
    fn open(asset: &'definition Asset, environment: &'definition Environment, accounts: &Accounts, deadline: Option<Instant>) -> Result<Self, DeploymentError> {
        let location = scope_asset(environment, asset)?;
        let placement = match location {
            Asset::Disk(disk) => disk.placement.clone(),
            Asset::Address(address) => address.resource_group.clone().map(DiskPlacement::ResourceGroup),
            Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        let scope = location.scope().ok_or_else(|| refused(environment.id.name(), "the asset has no provider scope"))?;
        let scope = environment.machines.iter().find(|machine| machine.id == *scope).ok_or_else(|| refused(scope.name(), "the asset's provider scope is missing"))?;
        let placement = placement.or_else(|| match (&scope.capacity, &scope.server) {
            (_, Some(Server::VirtualMachine(spec))) => Some(DiskPlacement::ResourceGroup(spec.resource_group.clone())),
            (Capacity::Azure(_), Some(Server::Existing { id, .. })) =>
                id.split('/').tuple_windows().find_map(|(part, group)| part.eq_ignore_ascii_case("resourceGroups").then(|| DiskPlacement::ResourceGroup(group.to_owned()))),
            (_, Some(Server::Incus(spec))) => spec.pool.clone().map(DiskPlacement::StoragePool),
            _ => None,
        });
        Ok(Self { asset, scope, api: Assets::new(&scope.capacity, placement, location.credential_scope(), accounts), environment, deadline })
    }

    fn target(&self) -> OperationTarget { target(self.asset.key()) }

    fn fingerprint(&self, action: OperationAction) -> Result<serde_json::Value, DeploymentError> {
        let identity = (self.api.scope(), self.asset.scope(), self.asset.dependency(), self.native_id());
        match (action, self.asset) {
            (OperationAction::Create, Asset::Address(address)) if let AddressSource::Allocate { family } = &address.source => Ok(serde_json::to_value((identity, family))?),
            (OperationAction::Attach | OperationAction::Detach, Asset::Disk(disk)) => Ok(serde_json::to_value((identity, &disk.attachment))?),
            (OperationAction::Assign | OperationAction::Detach, Asset::Address(address)) => Ok(serde_json::to_value((identity, &address.attachment))?),
            (OperationAction::Grow, Asset::Disk(disk)) => Ok(serde_json::to_value((identity, disk.source.size()))?),
            _ => Ok(serde_json::to_value(identity)?),
        }
    }

    fn evidence(&self, id: &OperationId, operation: Option<&Operation>) -> Result<Option<Evidence>, DeploymentError> {
        let evidence = operation
            .and_then(|held| held.receipts().last())
            .map(|receipt| match receipt {
                NativeReceipt::ProviderAllocation { receipt, .. } => serde_path_to_error::deserialize::<_, Evidence>(receipt).map_err(DeploymentError::from),
                _ => Err(self.refuse("the saved receipt does not describe this provider resource")),
            })
            .transpose()?;
        let current = self.fingerprint(id.action)?;
        evidence.map(|evidence| (evidence.scope == current).then_some(evidence).ok_or_else(|| self.refuse("the declared intent differs from the recorded provider operation"))).transpose()
    }

    fn birth<'state>(&self, state: &'state Snapshot) -> Option<(&'state OperationId, &'state Operation)> { birth(state, &self.target()) }

    fn source_identity(&self, state: &Snapshot) -> Result<Option<Identity>, DeploymentError> {
        let Some(source) = self.asset.dependency() else { return Ok(None) };
        let declared = self.environment.machine_assets.assets().find(|asset| asset.key() == source).ok_or_else(|| self.refuse("its declared source asset is missing"))?;
        let located = scope_asset(self.environment, declared)?;
        let source_scope = located.scope();
        let source_machine =
            source_scope.and_then(|id| self.environment.machines.iter().find(|machine| machine.id == *id)).ok_or_else(|| self.refuse("the source has no configured provider location"))?;
        self.api.accepts(&source_machine.capacity, declared, located.credential_scope()).then_some(()).ok_or_else(|| self.refuse("the source and destination have incompatible provider locations"))?;
        let operation = birth(state, &target(source));
        let held = operation.and_then(|(_, operation)| operation.receipts().last());
        held.map(|receipt| match receipt {
            NativeReceipt::ProviderAllocation { receipt, .. } => Ok(serde_path_to_error::deserialize::<_, Evidence>(receipt)?.observed),
            _ => Err(self.refuse("the source asset lacks a native allocation receipt")),
        })
        .transpose()
        .map(Option::flatten)
    }

    fn native_id(&self) -> Option<&str> {
        match self.asset {
            Asset::Disk(disk) if let DiskSource::Adopt { id, .. } = &disk.source => Some(id),
            Asset::Snapshot(snapshot) if let SnapshotSource::AdoptSnapshot { id, .. } = &snapshot.source => Some(id),
            Asset::Address(address) if let AddressSource::Adopt { id } = &address.source => Some(id),
            _ => None,
        }
    }

    async fn read(&self, state: &Snapshot) -> Result<Option<Resource>, DeploymentError> {
        let held = self.birth(state);
        let evidence = held.map(|(id, operation)| self.evidence(id, Some(operation))).transpose()?.flatten();
        let submitted = evidence.as_ref().and_then(|evidence| evidence.submitted.as_ref());
        let observed = evidence.as_ref().and_then(|evidence| evidence.observed.as_ref());
        let known = observed.map(|identity| identity.id.as_str()).or_else(|| submitted.and_then(|receipt| receipt.id.as_deref()));
        let declared = self.native_id();
        let lookup = known.or(declared).map(Lookup::Native).or_else(|| held.map(|(_, operation)| Lookup::Attempt(operation.request())));
        let Some(lookup) = lookup else { return Ok(None) };
        let disk = self.source_identity(state)?;
        let machine = managed(self.scope, state);
        let found = self
            .api
            .find(
                match self.asset {
                    Asset::Disk(_) => Object::Disk,
                    Asset::Snapshot(_) => Object::Snapshot { disk: disk.as_ref() },
                    Asset::Address(_) => Object::Address,
                    Asset::Image(_) => Object::Image { machine },
                },
                lookup,
            )
            .await?;
        match &found {
            Some(found) if observed.is_some_and(|identity| !self.api.same_id(&identity.id, &found.identity.id) || !self.api.same_id(&identity.immutable, &found.identity.immutable)) =>
                Err(self.refuse("the native resource identity changed")),
            Some(found) if declared.zip(known).is_some_and(|(declared, known)| !self.api.same_id(declared, known)) =>
                Err(self.refuse(format!("the declared ID differs from the recorded resource {}", found.identity.id))),
            _ => Ok(found),
        }
    }

    async fn ensure(&self, revision: Revision, claim: &mut Claim<'_>, accounts: &Accounts) -> Result<(), DeploymentError> {
        let prior = self.birth(claim.state());
        let found = self.read(claim.state()).await?;
        let source = self.source_identity(claim.state())?;
        let source_owner = self.asset.dependency().and_then(|dependency| birth(claim.state(), &target(dependency))).map(|(_, operation)| operation.request());
        let image_source =
            matches!(self.asset, Asset::Image(_)).then(|| managed(self.scope, claim.state())).flatten().map(|machine| (machine.id.to_owned(), machine.immutable_id.to_owned(), machine.allocation));
        let (action, change) = match self.asset {
            Asset::Disk(disk) => match &disk.source {
                DiskSource::New { size } => (OperationAction::Create, Some(Change::CreateDisk { size: *size, snapshot: None })),
                DiskSource::Restore { size, .. } =>
                    (OperationAction::Create, Some(Change::CreateDisk { size: *size, snapshot: Some(source.as_ref().ok_or_else(|| self.refuse("the source snapshot is not ready"))?) })),
                DiskSource::Adopt { .. } => (OperationAction::Adopt, Some(Change::AdoptDisk { disk: &found.as_ref().ok_or_else(|| self.refuse("the declared disk was not found"))?.identity })),
            },
            Asset::Snapshot(snapshot) => match snapshot.source {
                SnapshotSource::AdoptSnapshot { .. } => (OperationAction::Adopt, None),
                SnapshotSource::CopyDisk { .. } =>
                    (OperationAction::Capture, Some(Change::CaptureSnapshot { disk: source.as_ref().ok_or_else(|| self.refuse("the source disk is not ready"))?, owner: source_owner })),
            },
            Asset::Address(address) => match address.source {
                AddressSource::Adopt { .. } => (OperationAction::Adopt, None),
                AddressSource::Allocate { family } => (OperationAction::Create, Some(Change::ReserveAddress { family })),
            },
            Asset::Image(_) => {
                let (id, immutable_id, allocation) = image_source.as_ref().ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                let machine = OwnedInstance { id, immutable_id, allocation: *allocation };
                if prior.is_none() {
                    let observed = accounts.locate(&self.scope.capacity, machine.id).await?;
                    (self.api.same_id(&observed.id, machine.immutable_id) && observed.stopped())
                        .then_some(())
                        .ok_or_else(|| self.refuse("capture requires the recorded source machine to be stopped"))?;
                }
                (OperationAction::Capture, Some(Change::CaptureImage { machine }))
            }
        };
        let operation = match prior {
            Some((id, _)) if id.action == action => id.clone(),
            Some(_) => return Err(self.refuse("the asset has a different recorded source")),
            None => OperationId { revision, target: self.target(), action },
        };
        let requires_owner = matches!(self.asset, Asset::Disk(_));
        let found = self.transition(&operation, change, found.clone(), |found, attempt| found.ready && (!requires_owner || found.owner == Some(attempt)), claim).await?;
        let owner = claim.state().journal().get(&operation).map(Operation::request);
        let detached = self.detach(found, owner, accounts, revision, claim).await?;
        if let Asset::Disk(disk) = self.asset {
            let grow = self.operation(claim.state(), revision, OperationAction::Grow);
            let size = disk.source.size();
            let sufficient = |resource: &Resource| matches!(resource.details, Details::Disk { bytes: Some(bytes), .. } if resource.ready && size.is_some_and(|size| bytes >= size.0.get()));
            let pending = claim.state().journal().get(&grow).is_some_and(|held| held.outcome().is_none());
            match size {
                Some(_) if matches!(detached.details, Details::Disk { bytes: None, .. }) => return Err(self.refuse("the provider did not report the recorded disk's capacity")),
                Some(size) if !sufficient(&detached) || pending => {
                    let identity = detached.identity.clone();
                    let growth = Change::GrowDisk { disk: &identity, size, owner };
                    self.transition(&grow, Some(growth), Some(detached), |resource, _| sufficient(resource), claim).await?;
                }
                None if pending => return Err(self.refuse("the pending growth's requested size was removed")),
                _ => (),
            }
        }
        Ok(())
    }

    fn operation(&self, state: &Snapshot, revision: Revision, action: OperationAction) -> OperationId {
        let target = self.target();
        state.journal().unsettled_for(&target, action).map(|(id, _)| id.clone()).unwrap_or(OperationId { revision, target, action })
    }

    async fn detach(&self, found: Resource, owner: Option<Uuid>, accounts: &Accounts, revision: Revision, claim: &mut Claim<'_>) -> Result<Resource, DeploymentError> {
        let Some(writers) = found.details.attachments() else { return Ok(found) };
        let operation = self.operation(claim.state(), revision, OperationAction::Detach);
        let detached = |resource: &Resource, _| resource.ready && resource.details.attachments().is_some_and(<[_]>::is_empty);
        let same = self.asset.attachment().and_then(|wanted| self.environment.machines.iter().find(|machine| machine.id == *wanted)).and_then(|machine| {
            managed(machine, claim.state()).map(|held| held.id).or(match &machine.server {
                Some(Server::Existing { id, .. }) => Some(id.as_str()),
                _ => None,
            })
        });
        let interface = interface(self.asset);
        let pending = claim.state().journal().get(&operation).is_some_and(|held| held.outcome().is_none());
        let writer = match (writers, same) {
            ([] | [_], _) if pending => return self.transition(&operation, None, Some(found), detached, claim).await,
            ([], _) => return Ok(found),
            ([_], Some(same)) if attached(&self.api, &found, same, interface.as_deref()) => return Ok(found),
            ([writer], _) => writer,
            _ => return Err(self.refuse("the resource has multiple provider attachments")),
        };
        let original = match found.details {
            Details::Disk { .. } => OperationAction::Attach,
            _ => OperationAction::Assign,
        };
        let target = self.target();
        let prior = claim.state().journal().latest_where(&target, |id, entry| id.action == original && entry.outcome() == Some(&OperationOutcome::Applied)).and_then(|(_, entry)| entry.machine());
        let previous = prior.and_then(|id| self.environment.machines.iter().find(|machine| machine.id == *id));
        let Some(previous) = previous else {
            return match self.asset.attachment() {
                None => Ok(found),
                Some(_) => Err(self.refuse("the resource is attached to a different machine whose attachment was never recorded")),
            };
        };
        let recorded =
            managed(previous, claim.state()).filter(|machine| self.api.same_id(machine.id, &writer.machine)).ok_or_else(|| self.refuse("the current machine differs from the recorded attachment"))?;
        let observed = accounts.locate(&previous.capacity, recorded.id).await?;
        (self.api.same_id(&observed.id, recorded.immutable_id) && observed.stopped()).then_some(()).ok_or_else(|| self.refuse("the recorded machine must be stopped before moving its attachment"))?;
        let (id, immutable_id, allocation) = (recorded.id.to_owned(), recorded.immutable_id.to_owned(), recorded.allocation);
        let machine = OwnedInstance { id: &id, immutable_id: &immutable_id, allocation };
        let (identity, device) = (found.identity.clone(), writer.interface.clone());
        let change = match original {
            OperationAction::Attach => Change::DetachDisk { disk: &identity, machine, interface: device.as_deref(), owner },
            _ => Change::UnassignAddress { address: &identity, machine, interface: device.as_deref() },
        };
        self.transition(&operation, Some(change), Some(found), detached, claim).await
    }

    async fn transition(
        &self,
        operation: &OperationId,
        change: Option<Change<'_>>,
        found: Option<Resource>,
        reached: impl Fn(&Resource, Uuid) -> bool,
        claim: &mut Claim<'_>,
    ) -> Result<Resource, DeploymentError> {
        let held = claim.state().journal().get(operation);
        let evidence = self.evidence(operation, held)?;
        let dispatched = evidence.as_ref().and_then(|evidence| evidence.submitted.clone());
        match held.and_then(Operation::outcome) {
            Some(OperationOutcome::Applied) => {
                let attempt = held.map(Operation::request).ok_or_else(|| self.refuse("the operation has no request identity"))?;
                return found.filter(|resource| reached(resource, attempt)).ok_or_else(|| self.refuse("the provider no longer reports the applied operation"));
            }
            Some(OperationOutcome::Rejected { reason }) => return Err(self.refuse(reason)),
            None => (),
        }
        let can_dispatch = held.is_none();
        let machine = match operation.action {
            OperationAction::Attach | OperationAction::Assign => self.asset.attachment(),
            _ => Some(&self.scope.id),
        };
        let attempt = claim.intend(operation, Timestamp::now(), machine.cloned()).await?;
        if can_dispatch {
            claim.receive(operation, self.receipt(operation.action, attempt, None, None)?).await?;
        }
        let sent = match (found.as_ref().is_some_and(|resource| reached(resource, attempt)), can_dispatch, change.as_ref()) {
            (false, true, Some(change)) => match self.api.change(*change, attempt).await {
                Ok(receipt) => {
                    claim.receive(operation, self.receipt(operation.action, attempt, Some(receipt.clone()), None)?).await?;
                    Some(receipt)
                }
                Err(error) if error.rejected() => {
                    claim.finish(operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                    return Err(error.into());
                }
                Err(error) => return Err(error.into()),
            },
            _ => dispatched,
        };
        let settle = async || match sent.as_ref() {
            Some(receipt) if self.api.ready(receipt).await.map_err(DeploymentError::from)? == Completion::Pending => Err(WaitError::Pending),
            _ => self.read(claim.state()).await?.filter(|resource| reached(resource, attempt)).ok_or(WaitError::Pending),
        };
        let current = match self.deadline {
            Some(deadline) => timeout_at(deadline, settle.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, WaitError::Pending)))
                .await
                .map_err(|_| self.refuse("the provider has not confirmed the requested effect before the operation deadline"))?,
            None => settle().await,
        }
        .map_err(|error| match error {
            WaitError::Provider(error) => error,
            WaitError::Pending => self.refuse(error),
        })?;
        let receipt = self.receipt(operation.action, attempt, sent, Some(current.identity.clone()))?;
        claim.complete(operation, receipt, Timestamp::now()).await?;
        Ok(current)
    }

    fn receipt(&self, action: OperationAction, attempt: Uuid, submitted: Option<Receipt>, observed: Option<Identity>) -> Result<NativeReceipt, DeploymentError> {
        let evidence = Evidence { scope: self.fingerprint(action)?, submitted, observed };
        Ok(NativeReceipt::ProviderAllocation { identity: attempt.to_string(), receipt: serde_json::to_value(evidence)? })
    }

    fn refuse(&self, reason: impl core::fmt::Display) -> DeploymentError { refused(self.scope.id.name(), format!("{}: {reason}", self.asset.key())) }
}

pub(crate) async fn observe(environment: &Environment, accounts: &Accounts, state: &Snapshot, bound: NonZero<usize>) -> Vec<(AssetKey, Result<Option<Resource>, DeploymentError>)> {
    stream::iter(environment.machine_assets.assets())
        .map(async |asset| {
            let found = match AssetWork::open(asset, environment, accounts, None) {
                Ok(work) => work.read(state).await,
                Err(error) => Err(error),
            };
            (asset.key(), found)
        })
        .buffered(bound.get())
        .collect()
        .await
}

pub(crate) async fn prepare(
    environment: &Environment,
    accounts: &Accounts,
    planned: &[(AssetKey, Option<Resource>)],
    revision: Revision,
    claim: &mut Claim<'_>,
    (bound, deadline): (NonZero<usize>, Instant),
) -> Result<(), DeploymentError> {
    let mut observed = observe(environment, accounts, claim.state(), bound).await.into_iter().collect::<BTreeMap<_, _>>();
    let planned = planned.iter().map(|(key, observation)| (key, observation)).collect::<BTreeMap<_, _>>();
    let mut graph = DiGraph::new();
    let nodes = environment.machine_assets.assets().map(|asset| (asset.key(), graph.add_node(asset))).collect::<BTreeMap<_, _>>();
    for (key, &node) in &nodes {
        if let Some(source) = graph[node].dependency() {
            let source = nodes.get(&source).ok_or_else(|| refused(environment.id.name(), format!("{key} requires missing {source}")))?;
            graph.add_edge(*source, node, ());
        }
    }
    let order = toposort(&graph, None).map_err(|cycle| refused(environment.id.name(), format!("{} is part of a provider asset dependency cycle", graph[cycle.node_id()].key())))?;
    let mut ready = BTreeSet::new();
    let mut failures = Vec::new();
    for asset in order.into_iter().map(|node| graph[node]) {
        if asset.dependency().is_some_and(|source| !ready.contains(&source)) {
            continue;
        }
        let key = asset.key();
        let outcome = async {
            let snapshot = observed.remove(&key).transpose()?;
            (snapshot.as_ref() == planned.get(&key).copied()).ok_or_else(|| refused(environment.id.name(), format!("{key} changed after planning")))?;
            AssetWork::open(asset, environment, accounts, Some(deadline))?.ensure(revision, claim, accounts).await
        }
        .await;
        match outcome {
            Ok(()) => {
                ready.insert(key);
            }
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((key, error)),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Assets(failures)))
}

pub(crate) async fn reconcile_machine(
    environment: &Environment,
    machine: &Machine,
    instance: &Instance,
    accounts: &Accounts,
    claim: &mut Claim<'_>,
    (revision, deadline): (Revision, Instant),
) -> Result<bool, DeploymentError> {
    let mut assigned = false;
    for asset in environment.machine_assets.assets().filter(|asset| asset.attachment() == Some(&machine.id)) {
        let work = AssetWork::open(asset, environment, accounts, Some(deadline))?;
        work.api.accepts(&machine.capacity, asset, None).then_some(()).ok_or_else(|| work.refuse("the asset and its attachment target have incompatible provider locations"))?;
        let found = work.read(claim.state()).await?.ok_or_else(|| work.refuse("the requested attachment has no observed asset"))?;
        let recorded = managed(machine, claim.state())
            .filter(|target| work.api.same_id(target.immutable_id, &instance.id))
            .ok_or_else(|| work.refuse("the attachment target has no verified provider allocation"))?;
        let reference = (recorded.id.to_owned(), recorded.immutable_id.to_owned(), recorded.allocation);
        let target = OwnedInstance { id: &reference.0, immutable_id: &reference.1, allocation: reference.2 };
        let owner = work.birth(claim.state()).map(|(_, operation)| operation.request());
        let identity = found.identity.clone();
        let (action, change) = match asset {
            Asset::Disk(disk) => {
                let slot = disk.attachment.as_ref().and_then(|attachment| attachment.slot.as_ref());
                (OperationAction::Attach, Change::AttachDisk { disk: &identity, machine: target, slot, owner })
            }
            Asset::Address(address) => {
                let interface = address.attachment.as_ref().and_then(|attachment| attachment.interface.as_deref());
                (OperationAction::Assign, Change::AssignAddress { address: &identity, machine: target, interface, configuration: None })
            }
            Asset::Image(_) | Asset::Snapshot(_) => return Err(work.refuse("this asset cannot attach to a machine")),
        };
        let interface = interface(asset);
        let reached = |resource: &Resource| attached(&work.api, resource, target.id, interface.as_deref());
        let operation = work.operation(claim.state(), revision, action);
        let attached = claim
            .state()
            .journal()
            .iter()
            .any(|(id, held)| id.target == operation.target && id.action == action && held.machine() == Some(&machine.id) && held.outcome() == Some(&OperationOutcome::Applied));
        if !reached(&found) || !attached || claim.state().journal().get(&operation).is_some_and(|operation| operation.outcome().is_none()) {
            let needed = !reached(&found);
            work.transition(&operation, Some(change), Some(found), |resource, _| reached(resource), claim).await?;
            assigned |= needed && action == OperationAction::Assign;
        }
    }
    Ok(assigned)
}

pub(crate) async fn repair(environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_>, id: &OperationId) -> Result<bool, DeploymentError> {
    let Some(asset) = environment.machine_assets.assets().find(|asset| target(asset.key()) == id.target) else { return Ok(false) };
    let Some(held) = claim.state().journal().get(id).filter(|operation| operation.outcome().is_none()) else { return Ok(false) };
    let work = AssetWork::open(asset, environment, accounts, None)?;
    let evidence = work.evidence(id, Some(held))?;
    let sent = evidence.as_ref().and_then(|evidence| evidence.submitted.as_ref());
    match sent {
        Some(receipt) if work.api.ready(receipt).await? == Completion::Pending => return Ok(false),
        _ => (),
    }
    let Some(found) = work.read(claim.state()).await?.filter(|found| found.ready) else { return Ok(false) };
    let attempt = held.request();
    let confirmed = match (asset, id.action, &found.details) {
        (Asset::Disk(_), OperationAction::Create | OperationAction::Adopt, _) => found.owner == Some(attempt),
        (_, OperationAction::Create | OperationAction::Adopt | OperationAction::Capture, _) => true,
        (Asset::Disk(disk), OperationAction::Grow, Details::Disk { bytes: Some(bytes), .. }) => disk.source.size().is_some_and(|size| size.0.get() <= *bytes),
        (_, OperationAction::Detach, details) => details.attachments().is_some_and(<[_]>::is_empty),
        (_, OperationAction::Attach | OperationAction::Assign, _) => {
            let destination = asset.attachment().and_then(|wanted| environment.machines.iter().find(|machine| machine.id == *wanted)).and_then(|machine| managed(machine, claim.state()));
            let interface = interface(asset);
            destination.is_some_and(|destination| attached(&work.api, &found, destination.id, interface.as_deref()))
        }
        _ => false,
    };
    if confirmed {
        let receipt = work.receipt(id.action, attempt, sent.cloned(), Some(found.identity))?;
        claim.complete(id, receipt, Timestamp::now()).await?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn interface(asset: &Asset) -> Option<Cow<'_, str>> {
    match asset {
        Asset::Disk(disk) => disk.attachment.as_ref()?.slot.as_ref().map(|slot| match slot {
            DiskSlot::Device(name) => Cow::Borrowed(name.as_str()),
            DiskSlot::Lun(index) => Cow::Owned(index.to_string()),
        }),
        Asset::Address(address) => address.attachment.as_ref()?.interface.as_deref().map(Cow::Borrowed),
        _ => None,
    }
}

fn attached(api: &Assets<'_>, resource: &Resource, machine: &str, interface: Option<&str>) -> bool {
    resource.ready
        && resource
            .details
            .attachments()
            .into_iter()
            .flatten()
            .any(|attached| api.same_id(&attached.machine, machine) && interface.is_none_or(|desired| attached.interface.as_deref().is_some_and(|observed| api.same_id(observed, desired))))
}

fn birth<'state>(state: &'state Snapshot, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().latest_where(target, |id, held| {
        matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Capture) && !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. }))
    })
}

fn scope_asset<'definition>(environment: &'definition Environment, asset: &'definition Asset) -> Result<&'definition Asset, DeploymentError> {
    match asset {
        Asset::Snapshot(zirbana::machine::assets::DiskSnapshot { source: SnapshotSource::CopyDisk { disk }, .. }) =>
            environment.machine_assets.assets().find(|candidate| matches!(candidate, Asset::Disk(source) if source.name == *disk)).ok_or_else(|| refused(disk, "the source disk is missing")),
        _ => Ok(asset),
    }
}

fn managed<'state>(machine: &Machine, state: &'state Snapshot) -> Option<OwnedInstance<'state>> {
    let held = state.servers.get(machine.id.name())?;
    let operation = held.operation.as_ref().and_then(|id| state.journal().get(id))?;
    Some(OwnedInstance { id: held.id.as_deref()?, immutable_id: held.immutable_id.as_deref()?, allocation: Some(operation.request()) })
}

fn target(key: AssetKey) -> OperationTarget {
    match key {
        AssetKey::Disk(name) => OperationTarget::Disk(name),
        AssetKey::Snapshot(name) => OperationTarget::Snapshot(name),
        AssetKey::Address(name) => OperationTarget::Address(name),
        AssetKey::Image(name) => OperationTarget::Image(name),
    }
}

fn refused(name: &Name, reason: impl core::fmt::Display) -> DeploymentError { DeploymentError::Unsupported { target: name.clone(), reason: reason.to_string() } }
