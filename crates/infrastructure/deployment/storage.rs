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
use zirbana::machine::{AddressFamily, AddressSource, Asset, AssetKey, Capacity, DiskPlacement, DiskSlot, DiskSource, Machine, ProviderScope, Server, SnapshotSource};
use zirbana::names::{Name, VariableName};
use zirbana_accounts::Progress;
use zirbana_compute::disks::Disk;
use zirbana_compute::machines::{self, MachineIdentity};
use zirbana_compute::{Identity, Lookup, Observation, Submission, addresses};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{AssetChange, AssetDetails, AssetKind, Assets};
use crate::record::Deployed;
use crate::remote::server::located;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Evidence {
    scope: serde_json::Value,
    submitted: Option<Submission>,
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
        Ok(Self { asset, scope, api: accounts.assets(&scope.capacity, placement, location.credential_scope()), environment, deadline })
    }

    const fn kind(&self) -> AssetKind {
        match self.asset {
            Asset::Disk(_) => AssetKind::Disk,
            Asset::Snapshot(_) => AssetKind::Snapshot,
            Asset::Address(_) => AssetKind::Address,
            Asset::Image(_) => AssetKind::Image,
        }
    }

    fn location(&self) -> (Option<ProviderScope<'_>>, Option<&DiskPlacement>) {
        let selected = self.scope.capacity.provider_scope().map(|scope| ProviderScope { credential: self.api.accounts.prefix(), ..scope });
        (selected, self.api.placement.as_ref())
    }

    fn accepts(&self, capacity: &Capacity, asset: &Asset, credential: Option<&VariableName>) -> bool {
        self.location()
            .0
            .zip(capacity.provider_scope())
            .is_some_and(|(source, target)| source.credential == credential.or(target.credential) && asset.compatible_with(source.location, target.location))
    }

    fn target(&self) -> OperationTarget { self.asset.key().into() }

    fn fingerprint(&self, action: OperationAction) -> Result<serde_json::Value, DeploymentError> {
        let identity = (self.location(), self.asset.scope(), self.asset.dependency(), self.native_id());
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

    fn birth<'state>(&self, state: &'state Snapshot<Deployed>) -> Option<(&'state OperationId, &'state Operation)> { birth(state, &self.target()) }

    fn source_identity(&self, state: &Snapshot<Deployed>) -> Result<Option<Identity>, DeploymentError> {
        let Some(source) = self.asset.dependency() else { return Ok(None) };
        let declared = self.environment.machine_assets.0.iter().find(|asset| asset.key() == source).ok_or_else(|| self.refuse("its declared source asset is missing"))?;
        let located = scope_asset(self.environment, declared)?;
        let source_scope = located.scope();
        let source_machine =
            source_scope.and_then(|id| self.environment.machines.iter().find(|machine| machine.id == *id)).ok_or_else(|| self.refuse("the source has no configured provider location"))?;
        self.accepts(&source_machine.capacity, declared, located.credential_scope()).then_some(()).ok_or_else(|| self.refuse("the source and destination have incompatible provider locations"))?;
        let operation = birth(state, &source.into());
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

    async fn read(&self, state: &Snapshot<Deployed>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let held = self.birth(state);
        let evidence = held.map(|(id, operation)| self.evidence(id, Some(operation))).transpose()?.flatten();
        let submitted = evidence.as_ref().and_then(|evidence| evidence.submitted.as_ref());
        let observed = evidence.as_ref().and_then(|evidence| evidence.observed.as_ref());
        let known = observed.map(|identity| identity.id.as_str()).or_else(|| submitted.and_then(|receipt| receipt.id.as_deref()));
        let declared = self.native_id();
        let lookup = known.or(declared).map(Lookup::Id).or_else(|| held.map(|(_, operation)| Lookup::Owner(operation.request())));
        let Some(lookup) = lookup else { return Ok(None) };
        let disk = self.source_identity(state)?;
        let machine = managed(self.scope, state);
        let found = self.api.read(self.kind(), lookup, disk.as_ref(), machine).await?;
        match &found {
            Some(found) if observed.is_some_and(|identity| !self.api.is_same(&identity.id, &found.identity.id) || !self.api.is_same(&identity.immutable, &found.identity.immutable)) =>
                Err(self.refuse("the native resource identity changed")),
            Some(found) if declared.zip(known).is_some_and(|(declared, known)| !self.api.is_same(declared, known)) =>
                Err(self.refuse(format!("the declared ID differs from the recorded resource {}", found.identity.id))),
            _ => Ok(found),
        }
    }

    async fn ensure(&self, revision: Revision, claim: &mut Claim<'_, Deployed>, accounts: &Accounts) -> Result<(), DeploymentError> {
        let prior = self.birth(claim.state());
        let found = self.read(claim.state()).await?;
        let source = self.source_identity(claim.state())?;
        let source_owner = self.asset.dependency().and_then(|dependency| birth(claim.state(), &dependency.into())).map(|(_, operation)| operation.request());
        let holder = match self.asset {
            Asset::Image(_) => Some(self.scope),
            Asset::Address(_) => self.asset.attachment().and_then(|wanted| self.environment.machines.iter().find(|machine| machine.id == *wanted)),
            Asset::Disk(_) | Asset::Snapshot(_) => None,
        };
        let holder = holder.and_then(|machine| managed(machine, claim.state())).map(|machine| (machine.id.to_owned(), machine.immutable.to_owned(), machine.owner));
        let holder = holder.as_ref().map(|(id, immutable, owner)| MachineIdentity { id, immutable, owner: *owner });
        let (action, change) = match self.asset {
            Asset::Disk(disk) => match &disk.source {
                DiskSource::New { size } => (OperationAction::Create, Some(AssetChange::CreateDisk { bytes: size.0, snapshot: None })),
                DiskSource::Restore { size, .. } =>
                    (OperationAction::Create, Some(AssetChange::CreateDisk { bytes: size.0, snapshot: Some(source.as_ref().ok_or_else(|| self.refuse("the source snapshot is not ready"))?) })),
                DiskSource::Adopt { .. } => (OperationAction::Adopt, Some(AssetChange::AdoptDisk { disk: &found.as_ref().ok_or_else(|| self.refuse("the declared disk was not found"))?.identity })),
            },
            Asset::Snapshot(snapshot) => match snapshot.source {
                SnapshotSource::AdoptSnapshot { .. } => (OperationAction::Adopt, None),
                SnapshotSource::CopyDisk { .. } =>
                    (OperationAction::Capture, Some(AssetChange::CreateSnapshot { disk: source.as_ref().ok_or_else(|| self.refuse("the source disk is not ready"))?, owner: source_owner })),
            },
            Asset::Address(address) => match address.source {
                AddressSource::Adopt { .. } => (OperationAction::Adopt, None),
                AddressSource::Allocate { family } => (
                    OperationAction::Create,
                    Some(AssetChange::CreateAddress {
                        family: match family {
                            AddressFamily::Ipv4 => addresses::AddressFamily::Ipv4,
                            AddressFamily::Ipv6 => addresses::AddressFamily::Ipv6,
                        },
                        machine: holder,
                    }),
                ),
            },
            Asset::Image(_) => {
                let machine = holder.ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                if prior.is_none() {
                    let observed = located(accounts, &self.scope.capacity, machine.id).await?;
                    (self.api.is_same(&observed.id, machine.immutable) && observed.is_stopped())
                        .then_some(())
                        .ok_or_else(|| self.refuse("capture requires the recorded source machine to be stopped"))?;
                }
                (OperationAction::Capture, Some(AssetChange::CreateImage { machine }))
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
            let sufficient =
                |held: &Observation<AssetDetails>| matches!(held.observed, AssetDetails::Disk(Disk { bytes: Some(bytes), .. }) if held.ready && size.is_some_and(|size| bytes >= size.0.get()));
            let pending = claim.state().journal().get(&grow).is_some_and(|held| held.outcome().is_none());
            match size {
                Some(_) if matches!(detached.observed, AssetDetails::Disk(Disk { bytes: None, .. })) => return Err(self.refuse("the provider did not report the recorded disk's capacity")),
                Some(size) if !sufficient(&detached) || pending => {
                    let identity = detached.identity.clone();
                    let growth = AssetChange::GrowDisk { disk: &identity, bytes: size.0, owner };
                    self.transition(&grow, Some(growth), Some(detached), |resource, _| sufficient(resource), claim).await?;
                }
                None if pending => return Err(self.refuse("the pending growth's requested size was removed")),
                _ => (),
            }
        }
        Ok(())
    }

    fn operation(&self, state: &Snapshot<Deployed>, revision: Revision, action: OperationAction) -> OperationId {
        let target = self.target();
        state.journal().unsettled_for(&target, action).map(|(id, _)| id.clone()).unwrap_or(OperationId { revision, target, action })
    }

    async fn detach(
        &self,
        found: Observation<AssetDetails>,
        owner: Option<Uuid>,
        accounts: &Accounts,
        revision: Revision,
        claim: &mut Claim<'_, Deployed>,
    ) -> Result<Observation<AssetDetails>, DeploymentError> {
        let Some(writers) = found.observed.attachments() else { return Ok(found) };
        let operation = self.operation(claim.state(), revision, OperationAction::Detach);
        let detached = |resource: &Observation<AssetDetails>, _| resource.ready && resource.observed.attachments().is_some_and(<[_]>::is_empty);
        let same = self.asset.attachment().and_then(|wanted| self.environment.machines.iter().find(|machine| machine.id == *wanted)).and_then(|machine| {
            managed(machine, claim.state()).map(|held| held.id).or(match &machine.server {
                Some(Server::Existing { id, .. }) => Some(id.as_str()),
                _ => None,
            })
        });
        let interface = interface(self.asset);
        let pending = claim.state().journal().get(&operation).is_some_and(|held| held.outcome().is_none());
        let writer = match (writers, same) {
            ([], _) if pending => return self.transition(&operation, None, Some(found), detached, claim).await,
            ([], _) => return Ok(found),
            ([_], Some(same)) if attached(&self.api, &found, same, interface.as_deref()) => return Ok(found),
            ([writer], _) => writer,
            _ => return Err(self.refuse("the resource has multiple provider attachments")),
        };
        let original = match found.observed {
            AssetDetails::Disk(_) => OperationAction::Attach,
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
            managed(previous, claim.state()).filter(|machine| self.api.is_same(machine.id, &writer.machine)).ok_or_else(|| self.refuse("the current machine differs from the recorded attachment"))?;
        let observed = located(accounts, &previous.capacity, recorded.id).await?;
        (self.api.is_same(&observed.id, recorded.immutable) && observed.is_stopped()).then_some(()).ok_or_else(|| self.refuse("the recorded machine must be stopped before moving its attachment"))?;
        let (id, immutable, machine_owner) = (recorded.id.to_owned(), recorded.immutable.to_owned(), recorded.owner);
        let machine = MachineIdentity { id: &id, immutable: &immutable, owner: machine_owner };
        let (identity, device) = (found.identity.clone(), writer.interface.clone());
        let change = match original {
            OperationAction::Attach => AssetChange::DetachDisk { disk: &identity, machine, interface: device.as_deref(), owner },
            _ => AssetChange::UnassignAddress { address: &identity, machine, interface: device.as_deref() },
        };
        self.transition(&operation, Some(change), Some(found), detached, claim).await
    }

    async fn transition(
        &self,
        operation: &OperationId,
        change: Option<AssetChange<'_>>,
        found: Option<Observation<AssetDetails>>,
        reached: impl Fn(&Observation<AssetDetails>, Uuid) -> bool,
        claim: &mut Claim<'_, Deployed>,
    ) -> Result<Observation<AssetDetails>, DeploymentError> {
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
        let fresh = held.is_none();
        let machine = match operation.action {
            OperationAction::Attach | OperationAction::Assign => self.asset.attachment(),
            _ => Some(&self.scope.id),
        };
        let attempt = claim.intend(operation, Timestamp::now(), machine.cloned()).await?;
        if fresh {
            claim.receive(operation, self.receipt(operation.action, attempt, None, None)?).await?;
        }
        let sent = match (found.as_ref().is_some_and(|resource| reached(resource, attempt)), &dispatched, change.as_ref()) {
            (false, None, Some(change)) => match self.api.change(*change, attempt).await {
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
            Some(receipt) if self.progress(receipt).await? == Progress::Pending => Err(WaitError::Pending),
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

    async fn progress(&self, submitted: &Submission) -> Result<Progress, DeploymentError> {
        match &submitted.operation {
            Some(operation) => Ok(self.api.status(self.kind(), operation).await?),
            None => Ok(Progress::Finished),
        }
    }

    fn receipt(&self, action: OperationAction, attempt: Uuid, submitted: Option<Submission>, observed: Option<Identity>) -> Result<NativeReceipt, DeploymentError> {
        let evidence = Evidence { scope: self.fingerprint(action)?, submitted, observed };
        Ok(NativeReceipt::ProviderAllocation { identity: attempt.to_string(), receipt: serde_json::to_value(evidence)? })
    }

    fn refuse(&self, reason: impl core::fmt::Display) -> DeploymentError { refused(self.scope.id.name(), format!("{}: {reason}", self.asset.key())) }
}

pub(crate) async fn observe(
    environment: &Environment,
    accounts: &Accounts,
    state: &Snapshot<Deployed>,
    bound: NonZero<usize>,
) -> Vec<(AssetKey, Result<Option<Observation<AssetDetails>>, DeploymentError>)> {
    stream::iter(environment.machine_assets.0.iter())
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
    planned: &[(AssetKey, Option<Observation<AssetDetails>>)],
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
    (bound, deadline): (NonZero<usize>, Instant),
) -> Result<(), DeploymentError> {
    let mut observed = observe(environment, accounts, claim.state(), bound).await.into_iter().collect::<BTreeMap<_, _>>();
    let planned = planned.iter().map(|(key, observation)| (key, observation)).collect::<BTreeMap<_, _>>();
    let mut graph = DiGraph::new();
    let nodes = environment.machine_assets.0.iter().map(|asset| (asset.key(), graph.add_node(asset))).collect::<BTreeMap<_, _>>();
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
            Err(error) => failures.push((key.into(), error)),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Provisioning(failures)))
}

pub(crate) async fn reconcile_machine(
    environment: &Environment,
    machine: &Machine,
    instance: &machines::Machine,
    accounts: &Accounts,
    claim: &mut Claim<'_, Deployed>,
    (revision, deadline): (Revision, Instant),
) -> Result<bool, DeploymentError> {
    let mut assigned = false;
    for asset in environment.machine_assets.0.iter().filter(|asset| asset.attachment() == Some(&machine.id)) {
        let work = AssetWork::open(asset, environment, accounts, Some(deadline))?;
        work.accepts(&machine.capacity, asset, None).then_some(()).ok_or_else(|| work.refuse("the asset and its attachment target have incompatible provider locations"))?;
        let found = work.read(claim.state()).await?.ok_or_else(|| work.refuse("the requested attachment has no observed asset"))?;
        let recorded = managed(machine, claim.state())
            .filter(|target| work.api.is_same(target.immutable, &instance.id))
            .ok_or_else(|| work.refuse("the attachment target has no verified provider allocation"))?;
        let reference = (recorded.id.to_owned(), recorded.immutable.to_owned(), recorded.owner);
        let target = MachineIdentity { id: &reference.0, immutable: &reference.1, owner: reference.2 };
        let owner = work.birth(claim.state()).map(|(_, operation)| operation.request());
        let identity = found.identity.clone();
        let (action, change) = match asset {
            Asset::Disk(disk) => {
                let slot = disk.attachment.as_ref().and_then(|attachment| attachment.slot.as_ref());
                (OperationAction::Attach, AssetChange::AttachDisk { disk: &identity, machine: target, slot, owner })
            }
            Asset::Address(address) => {
                let interface = address.attachment.as_ref().and_then(|attachment| attachment.interface.as_deref());
                (OperationAction::Assign, AssetChange::AssignAddress { address: &identity, machine: target, interface })
            }
            Asset::Image(_) | Asset::Snapshot(_) => return Err(work.refuse("this asset cannot attach to a machine")),
        };
        let interface = interface(asset);
        let reached = |resource: &Observation<AssetDetails>| attached(&work.api, resource, target.id, interface.as_deref());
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

pub(crate) async fn find(environment: &Environment, accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
    recorded(environment, accounts, target, None)?.read(state).await
}

pub(crate) async fn remove(
    environment: &Environment,
    accounts: &Accounts,
    target: &OperationTarget,
    claim: &mut Claim<'_, Deployed>,
    (revision, deadline): (Revision, Instant),
) -> Result<OperationId, DeploymentError> {
    let work = recorded(environment, accounts, target, Some(deadline))?;
    let found = work.read(claim.state()).await?;
    let source = work.source_identity(claim.state())?;
    let owner = work.birth(claim.state()).map(|(_, operation)| operation.request());
    let id = crate::network::withdrawn(claim, target, revision).await?;
    let request = claim.intend(&id, Timestamp::now(), None).await?;
    if let Some(found) = found {
        let identity = found.identity.clone();
        let deleted = work.api.delete(Observation { owner: found.owner.or(owner), ..found }, source.as_ref(), request).await;
        let submitted = crate::network::answered(claim, &id, deleted).await?;
        let gone = async || match work.progress(&submitted).await? {
            Progress::Pending => Err(WaitError::Pending),
            Progress::Finished | Progress::Expired => {
                let left = work.api.read(work.kind(), Lookup::Id(&identity.id), source.as_ref(), managed(work.scope, claim.state())).await.map_err(DeploymentError::from)?;
                left.is_none().ok_or(WaitError::Pending)
            }
        };
        let waiting = gone.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, WaitError::Pending));
        timeout_at(deadline, waiting).await.map_err(|_| work.refuse("the provider has not confirmed its removal before the deadline"))?.map_err(|error| match error {
            WaitError::Provider(error) => error,
            WaitError::Pending => work.refuse(error),
        })?;
    }
    claim.complete(&id, NativeReceipt::Removed, Timestamp::now()).await?;
    Ok(id)
}

fn recorded<'definition>(environment: &'definition Environment, accounts: &Accounts, target: &OperationTarget, deadline: Option<Instant>) -> Result<AssetWork<'definition>, DeploymentError> {
    let asset = environment.machine_assets.0.iter().find(|asset| OperationTarget::from(asset.key()) == *target);
    AssetWork::open(asset.ok_or_else(|| refused(environment.id.name(), format!("no declaration of {target} was recorded")))?, environment, accounts, deadline)
}

pub(crate) async fn repair(environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let Some(asset) = environment.machine_assets.0.iter().find(|asset| OperationTarget::from(asset.key()) == id.target) else { return Ok(false) };
    let Some(held) = claim.state().journal().get(id).filter(|operation| operation.outcome().is_none()) else { return Ok(false) };
    let work = AssetWork::open(asset, environment, accounts, None)?;
    let evidence = work.evidence(id, Some(held))?;
    let sent = evidence.as_ref().and_then(|evidence| evidence.submitted.as_ref());
    match sent {
        Some(receipt) if work.progress(receipt).await? == Progress::Pending => return Ok(false),
        _ => (),
    }
    let Some(found) = work.read(claim.state()).await?.filter(|found| found.ready) else { return Ok(false) };
    let attempt = held.request();
    let confirmed = match (asset, id.action, &found.observed) {
        (Asset::Disk(_), OperationAction::Create | OperationAction::Adopt, _) => found.owner == Some(attempt),
        (_, OperationAction::Create | OperationAction::Adopt | OperationAction::Capture, _) => true,
        (Asset::Disk(disk), OperationAction::Grow, AssetDetails::Disk(Disk { bytes: Some(bytes), .. })) => disk.source.size().is_some_and(|size| size.0.get() <= *bytes),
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

fn attached(api: &Assets<'_>, resource: &Observation<AssetDetails>, machine: &str, interface: Option<&str>) -> bool {
    resource.ready
        && resource
            .observed
            .attachments()
            .into_iter()
            .flatten()
            .any(|attached| api.is_same(&attached.machine, machine) && interface.is_none_or(|desired| attached.interface.as_deref().is_some_and(|observed| api.is_same(observed, desired))))
}

fn birth<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().current(target)?;
    state.journal().latest_where(target, |id, held| {
        matches!(id.action, OperationAction::Create | OperationAction::Adopt | OperationAction::Capture) && !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. }))
    })
}

fn scope_asset<'definition>(environment: &'definition Environment, asset: &'definition Asset) -> Result<&'definition Asset, DeploymentError> {
    match asset {
        Asset::Snapshot(zirbana::machine::DiskSnapshot { source: SnapshotSource::CopyDisk { disk }, .. }) =>
            environment.machine_assets.0.iter().find(|candidate| matches!(candidate, Asset::Disk(source) if source.name == *disk)).ok_or_else(|| refused(disk, "the source disk is missing")),
        _ => Ok(asset),
    }
}

fn managed<'state>(machine: &Machine, state: &'state Snapshot<Deployed>) -> Option<MachineIdentity<'state>> {
    let held = state.contents.servers.get(machine.id.name())?;
    let operation = held.operation.as_ref().and_then(|id| state.journal().get(id))?;
    Some(MachineIdentity { id: held.id.as_deref()?, immutable: held.immutable_id.as_deref()?, owner: Some(operation.request()) })
}

fn refused(name: &Name, reason: impl core::fmt::Display) -> DeploymentError { DeploymentError::Unsupported { target: name.clone(), reason: reason.to_string() } }
