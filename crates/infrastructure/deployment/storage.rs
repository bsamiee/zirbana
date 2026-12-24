use core::num::NonZero;
use core::task::Poll;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use petgraph::algo::toposort;
use petgraph::graph::DiGraph;
use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{AddressFamily, AddressSource, Asset, AssetKey, Capacity, DiskPlacement, DiskSlot, DiskSnapshot, DiskSource, Machine, ProviderScope, Server, SnapshotSource};
use zirbana::names::VariableName;
use zirbana::reference::{Id, Kind};
use zirbana_accounts::{Identity, Lookup, Observation, Operation, Progress, ProviderError, Recorded, Submission, is_same};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Placement, Snapshot};
use zirbana_compute::images::Image;
use zirbana_compute::machines::{self, PowerState};
use zirbana_state::environment::{self, Claim};
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::compute::{ComputeAccount, placement};
use crate::accounts::{Accounts, AssetDetails};
use crate::provisioning::{Provisioning, Steps, allocation, refused, submission};
use crate::record::Deployed;
use crate::remote::server::located;

// --- [TYPES] ---------------------------------------------------------------------------

struct AssetWork<'definition> {
    asset: &'definition Asset,
    scope: &'definition Machine,
    accounts: Accounts,
    placement: Option<DiskPlacement>,
    provider: ComputeAccount,
    source: Option<Recorded>,
    holder: Option<Recorded>,
    environment: &'definition Environment,
}

impl<'definition> AssetWork<'definition> {
    async fn open(asset: &'definition Asset, environment: &'definition Environment, accounts: &Accounts, state: &environment::Snapshot<Deployed>) -> Result<Self, DeploymentError> {
        let refuse = |reason: &str| refused(&asset.key().into(), reason);
        let declared = |key: AssetKey| environment.machine_assets.0.iter().find(|held| held.key() == key).ok_or_else(|| refuse("its declared source asset is missing"));
        let host = |stated: &'definition Asset| {
            let placed = match stated {
                Asset::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { disk }, .. }) => declared(AssetKey::Disk(disk.clone()))?,
                _ => stated,
            };
            let scope = placed.scope().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id)).ok_or_else(|| refuse("the asset has no configured provider location"))?;
            Ok::<_, DeploymentError>((placed, scope))
        };
        let (location, scope) = host(asset)?;
        let placement = match location {
            Asset::Disk(disk) => disk.placement.clone(),
            Asset::Address(address) => address.resource_group.clone().map(DiskPlacement::ResourceGroup),
            Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        let placement = placement.or_else(|| self::placement(&scope.capacity, scope.server.as_ref()));
        let accounts = accounts.scope(location.credential_scope().or_else(|| scope.capacity.credential_scope()));
        let origin = asset.dependency().map(declared).transpose()?;
        let source = match origin {
            Some(origin) => {
                let (placed, machine) = host(origin)?;
                let selected = scope.capacity.provider_scope().map(|scope| ProviderScope { credential: accounts.prefix(), ..scope });
                accepts(selected, &machine.capacity, origin, placed.credential_scope()).ok_or_else(|| refuse("the source and destination have incompatible provider locations"))?;
                allocation(state, &origin.key().into())?.and_then(|held| Some(Recorded { identity: held.identity?, owner: Some(held.owner) }))
            }
            None => None,
        };
        let provider = accounts.placed(&scope.capacity, placement.clone()).await?;
        let holder = match asset {
            Asset::Image(_) => Some(&scope.id),
            _ => asset.attachment(),
        };
        let holder = holder.and_then(|machine| recorded_machine(machine, state));
        Ok(Self { asset, scope, accounts, placement, provider, source, holder, environment })
    }

    fn target(&self) -> OperationTarget { self.asset.key().into() }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.target(), reason) }

    fn is_same(&self, left: &str, right: &str) -> bool { is_same(self.provider.machines().provider(), left, right) }

    fn location(&self) -> Option<ProviderScope<'_>> { self.scope.capacity.provider_scope().map(|scope| ProviderScope { credential: self.accounts.prefix(), ..scope }) }

    fn native_id(&self) -> Option<&str> {
        match self.asset {
            Asset::Disk(disk) if let DiskSource::Adopt { id, .. } = &disk.source => Some(id),
            Asset::Snapshot(snapshot) if let SnapshotSource::AdoptSnapshot { id, .. } = &snapshot.source => Some(id),
            Asset::Address(address) if let AddressSource::Adopt { id } = &address.source => Some(id),
            _ => None,
        }
    }

    fn acquisition(&self) -> OperationAction {
        match self.asset {
            Asset::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { .. }, .. }) | Asset::Image(_) => OperationAction::Capture,
            _ if self.native_id().is_some() => OperationAction::Adopt,
            _ => OperationAction::Create,
        }
    }

    fn intent(&self, action: OperationAction) -> Result<Value, DeploymentError> {
        let identity = (self.location(), &self.placement, self.asset.scope(), self.asset.dependency(), self.native_id());
        Ok(match (action, self.asset) {
            (OperationAction::Create, Asset::Disk(disk)) => serde_json::to_value((identity, disk.source.size(), &self.source)),
            (OperationAction::Capture, Asset::Snapshot(_)) => serde_json::to_value((identity, &self.source)),
            (OperationAction::Capture, Asset::Image(_)) => serde_json::to_value((identity, &self.holder)),
            (OperationAction::Create, Asset::Address(address)) if let AddressSource::Allocate { family } = &address.source => serde_json::to_value((identity, family, &self.holder)),
            (OperationAction::Attach | OperationAction::Detach, Asset::Disk(disk)) => serde_json::to_value((identity, &disk.attachment, &self.holder)),
            (OperationAction::Assign | OperationAction::Detach, Asset::Address(address)) => serde_json::to_value((identity, &address.attachment, &self.holder)),
            (OperationAction::Grow, Asset::Disk(disk)) => serde_json::to_value((identity, disk.source.size())),
            _ => serde_json::to_value(identity),
        }?)
    }

    // --- [PROVIDER]

    async fn read(&self, lookup: Option<Lookup<'_>>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let Some(lookup) = lookup.filter(|lookup| matches!(lookup, Lookup::Id(_))).or(self.native_id().map(Lookup::Id)).or(lookup) else { return Ok(None) };
        let found = match self.asset {
            Asset::Disk(_) => self.provider.storage::<Disk>()?.read(lookup).await?.map(|found| found.map(AssetDetails::Disk)),
            Asset::Snapshot(_) => self.provider.storage::<Snapshot>()?.read(lookup).await?.map(|found| found.map(AssetDetails::Snapshot)),
            Asset::Address(_) => self.provider.addresses()?.read(lookup).await?.map(|found| found.map(AssetDetails::Address)),
            Asset::Image(_) => self.provider.storage::<Image>()?.read(lookup).await?.map(|found| found.map(AssetDetails::Image)),
        };
        let declared = self.native_id().zip(found.as_ref()).is_none_or(|(declared, found)| self.is_same(declared, &found.identity.id));
        declared.then_some(found).ok_or_else(|| self.refuse("the declared ID differs from the recorded resource"))
    }

    async fn create(&self, found: Option<&Observation<AssetDetails>>, owner: Uuid) -> Result<Submission, DeploymentError> {
        let source = || self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready"));
        let created = match self.asset {
            Asset::Disk(disk) if let DiskSource::New { size } | DiskSource::Restore { size, .. } = &disk.source => {
                let snapshot = matches!(disk.source, DiskSource::Restore { .. }).then(source).transpose()?;
                self.provider.storage::<Disk>()?.create(disks::Request { bytes: size.0, kind: None, snapshot: snapshot.map(|held| &held.identity) }, owner).await
            }
            Asset::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { .. }, .. }) => {
                let disk = self.provider.storage::<Disk>()?.require(source()?).await?;
                self.provider.storage::<Snapshot>()?.create(&disk, owner).await
            }
            Asset::Address(address) if let AddressSource::Allocate { family } = &address.source => {
                let family = match family {
                    AddressFamily::Ipv4 => addresses::AddressFamily::Ipv4,
                    AddressFamily::Ipv6 => addresses::AddressFamily::Ipv6,
                };
                let machine = OptionFuture::from(self.holder.as_ref().map(|holder| self.machine(self.target_machine(), holder))).await.transpose()?;
                self.provider.addresses()?.create(addresses::Request { family, machine: machine.as_ref() }, owner).await
            }
            Asset::Image(_) => {
                let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                let machine = self.stopped(self.scope, holder, "capture requires the recorded source machine to be stopped").await?;
                self.provider.storage::<Image>()?.create(&machine, owner).await
            }
            Asset::Disk(_) | Asset::Snapshot(_) | Asset::Address(_) => {
                let found = found.ok_or_else(|| self.refuse("the declared resource was not found"))?;
                let held = Recorded { identity: found.identity.clone(), owner: Some(owner) };
                match self.asset {
                    Asset::Disk(_) => self.provider.storage::<Disk>()?.adopt(&held).await,
                    Asset::Snapshot(_) => self.provider.storage::<Snapshot>()?.adopt(&held).await,
                    Asset::Image(_) => self.provider.storage::<Image>()?.adopt(&held).await,
                    Asset::Address(_) => self.provider.addresses()?.adopt(&held).await,
                }
            }
        };
        Ok(created?)
    }

    async fn delete(&self, found: &Observation<AssetDetails>, owner: Uuid, request: Uuid) -> Result<Submission, DeploymentError> {
        (self.acquisition() != OperationAction::Adopt || self.marks()?).ok_or_else(|| self.refuse("the provider records no owner on it, so it stays with the account it was borrowed from"))?;
        let held = Recorded { identity: found.identity.clone(), owner: Some(owner) };
        Ok(match self.asset {
            Asset::Disk(_) => self.provider.storage::<Disk>()?.remove(&held, request).await,
            Asset::Snapshot(_) => self.provider.storage::<Snapshot>()?.remove(&held, request).await,
            Asset::Address(_) => self.provider.addresses()?.remove(&held, request).await,
            Asset::Image(_) => self.provider.storage::<Image>()?.remove(&held, request).await,
        }?)
    }

    fn marks(&self) -> Result<bool, DeploymentError> {
        Ok(match self.asset {
            Asset::Disk(_) => self.provider.storage::<Disk>()?.marks(),
            Asset::Snapshot(_) => self.provider.storage::<Snapshot>()?.marks(),
            Asset::Address(_) => self.provider.addresses()?.marks(),
            Asset::Image(_) => self.provider.storage::<Image>()?.marks(),
        })
    }

    fn steps<Reached, Send>(
        &self,
        action: OperationAction,
        reached: Reached,
        send: Send,
    ) -> Result<
        Steps<impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<Observation<AssetDetails>>, DeploymentError>, Reached, Send, impl AsyncFn(&Operation) -> Result<Progress, ProviderError>>,
        DeploymentError,
    >
    where
        Reached: Fn(Option<&Observation<AssetDetails>>, Uuid) -> bool,
        Send: AsyncFn(Option<&Observation<AssetDetails>>, Uuid) -> Result<Submission, DeploymentError>,
    {
        let read = async |lookup: Option<Lookup<'_>>| self.read(lookup).await;
        let status = async |operation: &Operation| self.provider.machines().status(operation).await;
        Ok(Steps { machine: Some(self.scope.id.clone()), intent: self.intent(action)?, read, reached, send, status, repeats: false, insists: None })
    }

    // --- [CHANGES]

    async fn ensure(&self, run: &mut Provisioning<'_, '_>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let marks = self.marks()?;
        let ready = |found: Option<&Observation<AssetDetails>>, owner: Uuid| found.is_some_and(|found| found.ready && (found.is_owned_by(owner) || !marks && found.owner.is_none()));
        let steps = self.steps(self.acquisition(), ready, async |found: Option<&Observation<AssetDetails>>, owner: Uuid| self.create(found, owner).await)?;
        run.ensure((&self.target(), self.acquisition(), false), steps).await
    }

    async fn grow(&self, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
        let target = self.target();
        let owner = allocation(run.state(), &target)?.map(|held| held.owner);
        let send = async |found: Option<&Observation<AssetDetails>>, request: Uuid| match (self.size(), found) {
            (Some(bytes), Some(found)) => Ok(self.provider.storage::<Disk>()?.change(&Recorded { identity: found.identity.clone(), owner }, &disks::Change::Grow(bytes), request).await?),
            _ => Err(self.refuse("the disk to grow was not found")),
        };
        let steps = self.steps(OperationAction::Grow, |found: Option<&Observation<AssetDetails>>, _| found.is_some_and(|found| self.is_grown(found)), send)?;
        Ok(run.converge(&run.operation(&target, OperationAction::Grow), steps).await?.is_ready())
    }

    fn size(&self) -> Option<NonZero<u64>> { if let Asset::Disk(disk) = self.asset { disk.source.size().map(|size| size.0) } else { None } }

    fn is_grown(&self, found: &Observation<AssetDetails>) -> bool {
        let held = if let AssetDetails::Disk(Disk { bytes, .. }) = found.observed { bytes } else { None };
        found.ready && self.size().is_none_or(|size| held.is_some_and(|held| held >= size.get()))
    }

    async fn attach(&self, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
        let target = self.target();
        let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the attachment target has no verified provider allocation"))?;
        let owner = allocation(run.state(), &target)?.map(|held| held.owner);
        let slot = interface(self.asset);
        let action = self.attaches()?;
        let from = self.writer(run.state());
        let send = async |found: Option<&Observation<AssetDetails>>, request: Uuid| {
            let found = found.ok_or_else(|| self.refuse("the requested attachment has no observed asset"))?;
            let held = Recorded { identity: found.identity.clone(), owner };
            let machine = self.machine(self.target_machine(), holder).await?;
            let place = Placement { machine: &machine, interface: slot.as_deref() };
            Ok(match (self.asset, found.observed.attachments(), &from) {
                (Asset::Address(_), [_], Some((_, writer))) => self.provider.addresses()?.change(&held, &addresses::Change::Move { from: &writer.identity.id, to: place }, request).await,
                (Asset::Address(_), _, _) => self.provider.addresses()?.change(&held, &addresses::Change::Assign(place), request).await,
                _ => self.provider.storage::<Disk>()?.change(&held, &disks::Change::Attach(place), request).await,
            }?)
        };
        let steps = self.steps(action, |found: Option<&Observation<AssetDetails>>, _| found.is_some_and(|found| self.is_attached(found, &holder.identity.id)), send)?;
        let steps = Steps { machine: self.asset.attachment().cloned(), ..steps };
        Ok(run.converge(&run.operation(&target, action), steps).await?.is_ready())
    }

    fn attaches(&self) -> Result<OperationAction, DeploymentError> {
        match self.asset {
            Asset::Disk(_) => Ok(OperationAction::Attach),
            Asset::Address(_) => Ok(OperationAction::Assign),
            Asset::Image(_) | Asset::Snapshot(_) => Err(self.refuse("this asset cannot attach to a machine")),
        }
    }

    fn is_attached(&self, found: &Observation<AssetDetails>, machine: &str) -> bool {
        let wanted = interface(self.asset);
        let is_at = |held: &disks::Attachment| self.is_same(&held.machine, machine) && wanted.as_deref().is_none_or(|wanted| held.interface.as_deref().is_some_and(|held| self.is_same(wanted, held)));
        found.ready
            && match &found.observed {
                AssetDetails::Address(address) => address.is_at(self.provider.machines().provider(), machine, wanted.as_deref()),
                observed => observed.attachments().iter().any(is_at),
            }
    }

    async fn move_from(&self, found: Observation<AssetDetails>, run: &mut Provisioning<'_, '_>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let target = self.target();
        let journal = run.state().journal();
        let declared = match &self.target_machine().server {
            Some(Server::Existing { id, .. }) if self.asset.attachment().is_some() => Some(id.as_str()),
            _ => None,
        };
        let wanted = self.holder.as_ref().map(|holder| holder.identity.id.as_str()).or(declared);
        let writer = match found.observed.attachments() {
            [] if journal.unsettled_for(&target, OperationAction::Detach).is_some() => return self.detach(run, None).await,
            [] => return Ok(Some(found)),
            [_] if wanted.is_some_and(|wanted| self.is_attached(&found, wanted)) => return Ok(Some(found)),
            [writer] => writer.clone(),
            _ => return Err(self.refuse("the resource has multiple provider attachments")),
        };
        let Some((location, holder)) = self.writer(run.state()) else {
            let unowned = self.asset.attachment().is_some().then(|| self.refuse("the resource is attached to a different machine whose attachment was never recorded"));
            return unowned.map_or(Ok(Some(found)), Err);
        };
        self.is_same(&holder.identity.id, &writer.machine).ok_or_else(|| self.refuse("the current machine differs from the recorded attachment"))?;
        match self.asset {
            Asset::Address(_) if self.asset.attachment().is_some() && Address::moves_directly(self.provider.machines().provider()) => return Ok(Some(found)),
            Asset::Address(_) => {}
            _ => drop(self.stopped(location, &holder, "the recorded machine must be stopped before moving its attachment").await?),
        }
        self.detach(run, Some((location, holder, writer.interface))).await
    }

    fn writer(&self, state: &environment::Snapshot<Deployed>) -> Option<(&'definition Machine, Recorded)> {
        let applied =
            |id: &OperationId, entry: &zirbana_state::journal::Operation| matches!(id.action, OperationAction::Attach | OperationAction::Assign) && entry.outcome() == Some(&OperationOutcome::Applied);
        let previous = state.journal().latest_where(&self.target(), applied)?.1.machine()?;
        let location = self.environment.machines.iter().find(|machine| machine.id == *previous).unwrap_or(self.scope);
        Some((location, recorded_machine(previous, state)?))
    }

    async fn detach(&self, run: &mut Provisioning<'_, '_>, writer: Option<(&Machine, Recorded, Option<String>)>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let target = self.target();
        let owner = allocation(run.state(), &target)?.map(|held| held.owner);
        let send = async |found: Option<&Observation<AssetDetails>>, request: Uuid| {
            let (found, (location, holder, interface)) = found.zip(writer.as_ref()).ok_or_else(|| self.refuse("its attachment changed during the request"))?;
            let held = Recorded { identity: found.identity.clone(), owner };
            let machine = self.machine(location, holder).await?;
            let place = Placement { machine: &machine, interface: interface.as_deref() };
            Ok(match self.asset {
                Asset::Address(_) => self.provider.addresses()?.change(&held, &addresses::Change::Unassign(place), request).await,
                _ => self.provider.storage::<Disk>()?.change(&held, &disks::Change::Detach(place), request).await,
            }?)
        };
        let free = |found: Option<&Observation<AssetDetails>>, _| found.is_some_and(|found| found.ready && found.observed.attachments().is_empty());
        let steps = self.steps(OperationAction::Detach, free, send)?;
        Ok(match run.converge(&run.operation(&target, OperationAction::Detach), steps).await? {
            Poll::Ready(found) => found,
            Poll::Pending => None,
        })
    }

    fn target_machine(&self) -> &'definition Machine { self.asset.attachment().and_then(|wanted| self.environment.machines.iter().find(|machine| machine.id == *wanted)).unwrap_or(self.scope) }

    async fn machine(&self, machine: &Machine, holder: &Recorded) -> Result<Observation<machines::Machine>, DeploymentError> {
        let observed = located(&self.accounts, &machine.capacity, &holder.identity.id).await?;
        let marked = self.provider.machines();
        (self.is_same(&observed.identity.immutable, &holder.identity.immutable) && holder.owner.is_none_or(|owner| marked.owns(&observed, Some(owner))))
            .then_some(observed)
            .ok_or_else(|| self.refuse("the machine differs from its recorded allocation"))
    }

    async fn stopped(&self, machine: &Machine, holder: &Recorded, reason: &str) -> Result<Observation<machines::Machine>, DeploymentError> {
        let observed = self.machine(machine, holder).await?;
        (observed.observed.power == PowerState::Stopped).then_some(observed).ok_or_else(|| self.refuse(reason))
    }

    async fn look(&self, state: &environment::Snapshot<Deployed>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let held = allocation(state, &self.target())?;
        let found = self.read(held.as_ref().map(crate::provisioning::Allocation::lookup)).await?;
        held.map_or(Ok(()), |held| held.check(&self.target(), found.as_ref()))?;
        Ok(found)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recorded_machine(machine: &Id<{ Kind::Machine }>, state: &environment::Snapshot<Deployed>) -> Option<Recorded> {
    let held = state.contents.servers.get(machine.name())?;
    let owner = match &held.operation {
        Some(id) => {
            let entry = state.journal().get(id)?;
            (entry.outcome() == Some(&OperationOutcome::Applied)).then_some(Some(entry.request()))?
        }
        None => None,
    };
    Some(Recorded { identity: Identity { id: held.id.clone()?, immutable: held.immutable_id.clone()? }, owner })
}

pub(crate) async fn observe(
    environment: &Environment,
    accounts: &Accounts,
    state: &environment::Snapshot<Deployed>,
    bound: NonZero<usize>,
) -> Vec<(AssetKey, Result<Option<Observation<AssetDetails>>, DeploymentError>)> {
    let assets = stream::iter(&environment.machine_assets.0);
    assets.map(async |asset| (asset.key(), async { AssetWork::open(asset, environment, accounts, state).await?.look(state).await }.await)).buffered(bound.get()).collect().await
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
    let mut run = Provisioning { claim, revision, deadline: Some(deadline) };
    let (mut prepared, mut failures) = (BTreeSet::new(), Vec::new());
    for asset in ordered(environment)? {
        let key = asset.key();
        if asset.dependency().is_some_and(|source| !prepared.contains(&source)) {
            continue;
        }
        let preparing = async {
            let seen = observed.remove(&key).transpose()?;
            (seen.as_ref() == planned.get(&key).copied()).ok_or_else(|| refused(&key.clone().into(), "changed after planning"))?;
            let work = AssetWork::open(asset, environment, accounts, run.state()).await?;
            let Some(ready) = work.ensure(&mut run).await? else { return Ok(()) };
            let Some(found) = work.move_from(ready, &mut run).await? else { return Ok(()) };
            if work.size().is_some() && matches!(found.observed, AssetDetails::Disk(Disk { bytes: None, .. })) {
                return Err(work.refuse("the provider did not report the recorded disk's capacity"));
            }
            if !work.is_grown(&found) || run.state().journal().unsettled_for(&work.target(), OperationAction::Grow).is_some() {
                work.grow(&mut run).await?;
            }
            Ok(())
        };
        match preparing.await {
            Ok(()) => _ = prepared.insert(key),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((key.into(), error)),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Provisioning(failures)))
}

fn ordered(environment: &Environment) -> Result<Vec<&Asset>, DeploymentError> {
    let mut graph = DiGraph::new();
    let nodes = environment.machine_assets.0.iter().map(|asset| (asset.key(), graph.add_node(asset))).collect::<BTreeMap<_, _>>();
    for (key, &node) in &nodes {
        if let Some(source) = graph[node].dependency() {
            let source = nodes.get(&source).ok_or_else(|| refused(&key.clone().into(), format!("requires missing {source}")))?;
            graph.add_edge(*source, node, ());
        }
    }
    let order = toposort(&graph, None).map_err(|cycle| refused(&graph[cycle.node_id()].key().into(), "is part of a provider asset dependency cycle"))?;
    Ok(order.into_iter().map(|node| graph[node]).collect())
}

pub(crate) async fn reconcile_machine(
    environment: &Environment,
    machine: &Machine,
    instance: &Observation<machines::Machine>,
    accounts: &Accounts,
    claim: &mut Claim<'_, Deployed>,
    (revision, deadline): (Revision, Instant),
) -> Result<bool, DeploymentError> {
    let mut run = Provisioning { claim, revision, deadline: Some(deadline) };
    let mut assigned = false;
    for asset in environment.machine_assets.0.iter().filter(|asset| asset.attachment() == Some(&machine.id)) {
        let work = AssetWork::open(asset, environment, accounts, run.state()).await?;
        accepts(work.location(), &machine.capacity, asset, None).ok_or_else(|| work.refuse("the asset and its attachment target have incompatible provider locations"))?;
        let found = work.look(run.state()).await?.ok_or_else(|| work.refuse("the requested attachment has no observed asset"))?;
        let holder = work.holder.as_ref().filter(|holder| work.is_same(&holder.identity.immutable, &instance.identity.immutable));
        let holder = holder.ok_or_else(|| work.refuse("the attachment target has no verified provider allocation"))?;
        let (target, action, needed) = (work.target(), work.attaches()?, !work.is_attached(&found, &holder.identity.id));
        let journal = run.state().journal();
        let attached = journal.latest_where(&target, |id, entry| id.action == action && entry.outcome() == Some(&OperationOutcome::Applied) && entry.machine() == Some(&machine.id)).is_some();
        if needed || !attached || journal.unsettled_for(&target, action).is_some() {
            work.attach(&mut run).await?;
            assigned |= needed && action == OperationAction::Assign;
        }
    }
    Ok(assigned)
}

pub(crate) async fn find(
    environment: &Environment,
    accounts: &Accounts,
    state: &environment::Snapshot<Deployed>,
    target: &OperationTarget,
) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
    AssetWork::open(declared(environment, target)?, environment, accounts, state).await?.look(state).await
}

pub(crate) async fn remove(environment: &Environment, accounts: &Accounts, target: &OperationTarget, run: &mut Provisioning<'_, '_>) -> Result<OperationId, DeploymentError> {
    let work = AssetWork::open(declared(environment, target)?, environment, accounts, run.state()).await?;
    let owner = allocation(run.state(), target)?.map(|held| held.owner);
    let send = async |found: Option<&Observation<AssetDetails>>, request: Uuid| match found.zip(owner) {
        Some((found, owner)) => work.delete(found, owner, request).await,
        None => Ok(submission(None, None)),
    };
    let steps = work.steps(OperationAction::Retire, |found: Option<&Observation<AssetDetails>>, _| found.is_none(), send)?;
    run.retire(target, Steps { machine: None, ..steps }).await
}

pub(crate) async fn repair(environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let Ok(asset) = declared(environment, &id.target) else { return Ok(false) };
    let work = AssetWork::open(asset, environment, accounts, claim.state()).await?;
    let mut run = Provisioning { claim, revision: id.revision, deadline: None };
    match id.action {
        OperationAction::Grow => work.grow(&mut run).await,
        OperationAction::Attach | OperationAction::Assign => work.attach(&mut run).await,
        OperationAction::Detach => Ok(work.detach(&mut run, None).await?.is_some()),
        action if action == work.acquisition() => Ok(work.ensure(&mut run).await?.is_some()),
        _ => Ok(false),
    }
}

fn declared<'definition>(environment: &'definition Environment, target: &OperationTarget) -> Result<&'definition Asset, DeploymentError> {
    environment.machine_assets.0.iter().find(|asset| OperationTarget::from(asset.key()) == *target).ok_or_else(|| refused(target, "has no recorded declaration"))
}

fn accepts(source: Option<ProviderScope<'_>>, capacity: &Capacity, asset: &Asset, credential: Option<&VariableName>) -> bool {
    source.zip(capacity.provider_scope()).is_some_and(|(source, target)| source.credential == credential.or(target.credential) && asset.compatible_with(source.location, target.location))
}

fn interface(asset: &Asset) -> Option<Cow<'_, str>> {
    match asset {
        Asset::Disk(disk) => disk.attachment.as_ref()?.slot.as_ref().map(|slot| match slot {
            DiskSlot::Device(name) => Cow::Borrowed(name.as_str()),
            DiskSlot::Lun(index) => Cow::Owned(index.to_string()),
        }),
        Asset::Address(address) => address.attachment.as_ref()?.interface.as_deref().map(Cow::Borrowed),
        Asset::Snapshot(_) | Asset::Image(_) => None,
    }
}
