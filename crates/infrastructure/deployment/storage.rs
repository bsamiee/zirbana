use core::num::NonZero;
use core::task::Poll;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::algo::toposort;
use petgraph::graph::DiGraph;
use serde::Serialize;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{AddressFamily, AddressSource, Asset, AssetKey, Capacity, DiskPlacement, DiskSlot, DiskSnapshot, DiskSource, Machine, ProviderScope, Server, SnapshotSource};
use zirbana::names::VariableName;
use zirbana::reference::{Id, Kind};
use zirbana_accounts::{Identity, Lookup, Observation, Operation, Progress, ProviderError, Submission, is_same};
use zirbana_compute::addresses::{self, Addresses};
use zirbana_compute::disks::{Disk, Disks};
use zirbana_compute::images::Images;
use zirbana_compute::machines::{self, MachineIdentity};
use zirbana_provisioning::change::Key;
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::{Intent, Provisioning};
use zirbana_provisioning::reconciler::{Attempt, Reconciler, Repetition};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::{Accounts, AssetDetails};
use crate::errors::refused;
use crate::record::{Deployed, history, identified, provisioning};
use crate::remote::server::located;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct Host {
    identity: Identity,
    owner: Option<Uuid>,
}

impl Host {
    const fn machine(&self) -> MachineIdentity<'_> { MachineIdentity { id: self.identity.id.as_str(), immutable: self.identity.immutable.as_str(), owner: self.owner } }

    fn recorded(machine: &Id<{ Kind::Machine }>, state: &Snapshot<Deployed>) -> Option<Self> {
        let held = state.contents.servers.get(machine.name())?;
        let owner = match &held.operation {
            Some(id) => {
                let entry = state.journal().get(id)?;
                (entry.outcome() == Some(&OperationOutcome::Applied)).then_some(Some(entry.request()))?
            }
            None => None,
        };
        Some(Self { identity: Identity { id: held.id.clone()?, immutable: held.immutable_id.clone()? }, owner })
    }
}

enum Provider {
    Disks(Disks),
    Snapshots(Disks, Option<(Identity, Uuid)>),
    Addresses(Addresses),
    Images(Images, Option<Host>),
}

struct AssetWork<'definition> {
    asset: &'definition Asset,
    scope: &'definition Machine,
    accounts: Accounts,
    placement: Option<DiskPlacement>,
    provider: Provider,
    source: Option<(Identity, Uuid)>,
    holder: Option<Host>,
    environment: &'definition Environment,
}

impl<'definition> AssetWork<'definition> {
    async fn open(asset: &'definition Asset, environment: &'definition Environment, accounts: &Accounts, state: &Snapshot<Deployed>) -> Result<Self, DeploymentError> {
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
        let placement = placement.or_else(|| match (&scope.capacity, &scope.server) {
            (_, Some(Server::VirtualMachine(spec))) => Some(DiskPlacement::ResourceGroup(spec.resource_group.clone())),
            (Capacity::Azure(_), Some(Server::Existing { id, .. })) =>
                id.split('/').tuple_windows().find_map(|(part, group)| part.eq_ignore_ascii_case("resourceGroups").then(|| DiskPlacement::ResourceGroup(group.to_owned()))),
            (_, Some(Server::Incus(spec))) => spec.pool.clone().map(DiskPlacement::StoragePool),
            _ => None,
        });
        let accounts = accounts.scope(location.credential_scope().or_else(|| scope.capacity.credential_scope()));
        let origin = asset.dependency().map(declared).transpose()?;
        let source = match origin {
            Some(origin) => {
                let (placed, machine) = host(origin)?;
                let selected = scope.capacity.provider_scope().map(|scope| ProviderScope { credential: accounts.prefix(), ..scope });
                accepts(selected, &machine.capacity, origin, placed.credential_scope()).ok_or_else(|| refuse("the source and destination have incompatible provider locations"))?;
                let held = history(state, &origin.key().into())?;
                held.identity().cloned().zip(held.origin().map(|created| created.request))
            }
            None => None,
        };
        let (capacity, group) = (&scope.capacity, placement.as_ref());
        let provider = match asset {
            Asset::Disk(_) => Provider::Disks(accounts.storage(capacity, group).await?),
            Asset::Snapshot(_) => Provider::Snapshots(accounts.storage(capacity, group).await?, source.clone()),
            Asset::Address(_) => Provider::Addresses(accounts.addresses(capacity, group).await?),
            Asset::Image(_) => Provider::Images(accounts.storage(capacity, group).await?, Host::recorded(&scope.id, state)),
        };
        let holder = asset.attachment().and_then(|machine| Host::recorded(machine, state));
        Ok(Self { asset, scope, accounts, placement, provider, source, holder, environment })
    }

    fn target(&self) -> OperationTarget { self.asset.key().into() }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.target(), reason) }

    fn is_same(&self, left: &str, right: &str) -> bool {
        let provider = match &self.provider {
            Provider::Disks(disks) | Provider::Snapshots(disks, _) => disks.provider(),
            Provider::Addresses(addresses) => addresses.provider(),
            Provider::Images(images, _) => images.provider(),
        };
        is_same(provider, left, right)
    }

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

    fn key(&self, action: OperationAction) -> Key<OperationTarget> { Key { address: self.target(), action: action.into() } }

    fn intent(&self, action: OperationAction, machine: Option<&Id<{ Kind::Machine }>>) -> Result<Intent<OperationTarget>, DeploymentError> {
        let identity = (self.location(), &self.placement, self.asset.scope(), self.asset.dependency(), self.native_id());
        let settings = match (action, self.asset) {
            (OperationAction::Create, Asset::Disk(disk)) => serde_json::to_value((identity, disk.source.size(), &self.source)),
            (OperationAction::Capture, Asset::Snapshot(_)) => serde_json::to_value((identity, &self.source)),
            (OperationAction::Capture, Asset::Image(_)) if let Provider::Images(_, source) = &self.provider => serde_json::to_value((identity, source)),
            (OperationAction::Create, Asset::Address(address)) if let AddressSource::Allocate { family } = &address.source => serde_json::to_value((identity, family, &self.holder)),
            (OperationAction::Attach | OperationAction::Detach, Asset::Disk(disk)) => serde_json::to_value((identity, &disk.attachment, &self.holder)),
            (OperationAction::Assign | OperationAction::Detach, Asset::Address(address)) => serde_json::to_value((identity, &address.attachment, &self.holder)),
            (OperationAction::Grow, Asset::Disk(disk)) => serde_json::to_value((identity, disk.source.size())),
            _ => serde_json::to_value(identity),
        }?;
        Ok(json!({ "machine": machine, "settings": settings }).into())
    }

    // --- [PROVIDER]

    async fn read(&self, lookup: Option<Lookup<'_>>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let Some(lookup) = lookup.filter(|lookup| matches!(lookup, Lookup::Id(_))).or(self.native_id().map(Lookup::Id)).or(lookup) else { return Ok(None) };
        let found = match &self.provider {
            Provider::Disks(disks) => disks.read(lookup).await.map(|found| found.map(|found| found.map(AssetDetails::Disk))),
            Provider::Snapshots(disks, source) => disks.read_snapshot(source.as_ref().map(|(disk, _)| disk), lookup).await.map(|found| found.map(|found| found.map(|()| AssetDetails::Snapshot))),
            Provider::Addresses(addresses) => addresses.read(lookup).await.map(|found| found.map(|found| found.map(AssetDetails::Address))),
            Provider::Images(images, _) => images.read(lookup).await.map(|found| found.map(|found| found.map(|()| AssetDetails::Image))),
        }?;
        let declared = self.native_id().zip(found.as_ref()).is_none_or(|(declared, found)| self.is_same(declared, &found.identity.id));
        declared.then_some(found).ok_or_else(|| self.refuse("the declared ID differs from the recorded resource"))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match &self.provider {
            Provider::Disks(disks) | Provider::Snapshots(disks, _) => disks.status(operation).await,
            Provider::Addresses(addresses) => addresses.status(operation).await,
            Provider::Images(images, _) => images.status(operation).await,
        }
    }

    async fn create(&self, found: Option<&Observation<AssetDetails>>, owner: Uuid) -> Result<Submission, DeploymentError> {
        let source = || self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready"));
        Ok(match (self.asset, &self.provider) {
            (Asset::Disk(disk), Provider::Disks(disks)) => match (&disk.source, found) {
                (DiskSource::New { size }, _) => disks.create(size.0, None, owner).await,
                (DiskSource::Restore { size, .. }, _) => disks.create(size.0, Some(&source()?.0), owner).await,
                (DiskSource::Adopt { .. }, Some(found)) => disks.adopt(&found.identity, owner).await,
                (DiskSource::Adopt { .. }, None) => return Err(self.refuse("the declared disk was not found")),
            },
            (Asset::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { .. }, .. }), Provider::Snapshots(disks, _)) => {
                let (disk, holder) = source()?;
                disks.create_snapshot(disk, Some(*holder), owner).await
            }
            (Asset::Address(address), Provider::Addresses(addresses)) if let AddressSource::Allocate { family } = &address.source => {
                let family = match family {
                    AddressFamily::Ipv4 => addresses::AddressFamily::Ipv4,
                    AddressFamily::Ipv6 => addresses::AddressFamily::Ipv6,
                };
                addresses.create(family, self.holder.as_ref().map(Host::machine), owner).await
            }
            (Asset::Address(_), Provider::Addresses(addresses)) => match found {
                Some(found) if addresses.supports_adoption() => addresses.adopt(&found.identity, owner).await,
                Some(_) => return Err(self.refuse("the address is already marked by another owner")),
                None => return Err(self.refuse("the declared address was not found")),
            },
            (Asset::Image(_), Provider::Images(images, machine)) => {
                let machine = machine.as_ref().ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                self.stopped(self.scope, machine, "capture requires the recorded source machine to be stopped").await?;
                images.create(machine.machine(), owner).await
            }
            _ => return Ok(Submission { id: None, operation: None }),
        }?)
    }

    async fn delete(&self, found: &Observation<AssetDetails>, owner: Uuid, request: Uuid) -> Result<Submission, DeploymentError> {
        let plain = Observation { owner: self.provider_owner(owner), observed: (), identity: found.identity.clone(), revision: found.revision.clone(), ready: found.ready };
        Ok(match (&self.provider, found.observed.clone()) {
            (Provider::Disks(disks), AssetDetails::Disk(disk)) => disks.delete(&plain.map(|()| disk), request).await,
            (Provider::Snapshots(disks, source), _) => disks.delete_snapshot(source.as_ref().map(|(disk, _)| disk), &plain, request).await,
            (Provider::Addresses(addresses), AssetDetails::Address(address)) if plain.owner.is_some() || self.acquisition() == OperationAction::Create =>
                addresses.delete(&plain.map(|()| address), request).await,
            (Provider::Addresses(_), AssetDetails::Address(_)) => return Err(self.refuse("the provider cannot release an address borrowed by ID")),
            (Provider::Images(images, _), _) => images.delete(&plain, request).await,
            _ => return Err(self.refuse("the provider returned another kind of resource")),
        }?)
    }

    fn provider_owner(&self, owner: Uuid) -> Option<Uuid> {
        match (&self.provider, self.acquisition()) {
            (Provider::Addresses(addresses), OperationAction::Adopt) => addresses.supports_adoption().then_some(owner),
            (Provider::Addresses(addresses), _) => addresses.marks_owners().then_some(owner),
            (Provider::Snapshots(..), OperationAction::Adopt) => None,
            _ => Some(owner),
        }
    }

    fn reconciler<Reached, Send>(
        &self,
        repetition: Repetition,
        reached: Reached,
        submit: Send,
    ) -> Reconciler<impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<Observation<AssetDetails>>, DeploymentError>, Reached, Send, impl AsyncFn(&Operation) -> Result<Progress, ProviderError>>
    where
        Reached: Fn(Option<&Observation<AssetDetails>>, Uuid) -> bool,
        Send: AsyncFn(Option<&Observation<AssetDetails>>, Attempt) -> Result<Submission, DeploymentError>,
    {
        Reconciler::new(repetition, async |lookup: Option<Lookup<'_>>| self.read(lookup).await, reached, submit, async |operation: &Operation| self.status(operation).await)
    }

    // --- [CHANGES]

    async fn ensure(&self, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let ready = |found: Option<&Observation<AssetDetails>>, owner: Uuid| found.is_some_and(|found| found.ready && found.owner == self.provider_owner(owner));
        let action = self.acquisition();
        let repetition = if action == OperationAction::Adopt { Repetition::Conditional } else { Repetition::Owner };
        let asset = self.reconciler(repetition, ready, async |found: Option<&Observation<AssetDetails>>, Attempt { owner, .. }| self.create(found, owner).await);
        asset.ensure(run, self.key(action), self.intent(action, Some(&self.scope.id))?).await
    }

    async fn grow(&self, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<bool, DeploymentError> {
        let submit = async |found: Option<&Observation<AssetDetails>>, Attempt { request, owner }| match (&self.provider, self.size(), found) {
            (Provider::Disks(disks), Some(bytes), Some(found)) => Ok(disks.grow(&found.identity, bytes, Some(owner), request).await?),
            _ => Err(self.refuse("the disk to grow was not found")),
        };
        let disk = self.reconciler(Repetition::Conditional, |found: Option<&Observation<AssetDetails>>, _| found.is_some_and(|found| self.is_grown(found)), submit);
        Ok(disk.converge(run, self.key(OperationAction::Grow), self.intent(OperationAction::Grow, Some(&self.scope.id))?).await?.1.is_ready())
    }

    fn size(&self) -> Option<NonZero<u64>> { if let Asset::Disk(disk) = self.asset { disk.source.size().map(|size| size.0) } else { None } }

    fn is_grown(&self, found: &Observation<AssetDetails>) -> bool {
        let held = if let AssetDetails::Disk(Disk { bytes, .. }) = found.observed { bytes } else { None };
        found.ready && self.size().is_none_or(|size| held.is_some_and(|held| held >= size.get()))
    }

    async fn attach(&self, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<bool, DeploymentError> {
        let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the attachment target has no verified provider allocation"))?;
        let slot = interface(self.asset);
        let action = self.attaches()?;
        let submit = async |found: Option<&Observation<AssetDetails>>, Attempt { request, owner }| match (&self.provider, found) {
            (Provider::Disks(disks), Some(found)) => Ok(disks.attach(&found.identity, holder.machine(), slot.as_deref(), Some(owner), request).await?),
            (Provider::Addresses(addresses), Some(found)) => Ok(addresses.assign(&found.identity, holder.machine(), slot.as_deref(), self.provider_owner(owner), request).await?),
            _ => Err(self.refuse("the requested attachment has no observed asset")),
        };
        let attached = |found: Option<&Observation<AssetDetails>>, _| found.is_some_and(|found| self.is_attached(found, &holder.identity.id));
        let attachment = self.reconciler(Repetition::Conditional, attached, submit);
        Ok(attachment.converge(run, self.key(action), self.intent(action, self.asset.attachment())?).await?.1.is_ready())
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
        let at = |held: Option<&str>| {
            wanted.as_deref().is_none_or(|wanted| {
                held.is_some_and(|held| match &self.provider {
                    Provider::Addresses(addresses) => addresses.matches_interface(wanted, held),
                    _ => self.is_same(wanted, held),
                })
            })
        };
        found.ready && found.observed.attachments().iter().any(|held| self.is_same(&held.machine, machine) && at(held.interface.as_deref()))
    }

    async fn move_from(&self, found: Observation<AssetDetails>, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let target = self.target();
        let state = run.journal.state();
        let journal = state.journal();
        let declared = self.asset.attachment().and_then(|wanted| self.environment.machines.iter().find(|machine| machine.id == *wanted)).and_then(|machine| match &machine.server {
            Some(Server::Existing { id, .. }) => Some(id.as_str()),
            _ => None,
        });
        let wanted = self.holder.as_ref().map(|holder| holder.identity.id.as_str()).or(declared);
        let writer = match found.observed.attachments() {
            [] if journal.unsettled_for(&target, OperationAction::Detach).is_some() => return self.detach(run, None).await,
            [] => return Ok(Some(found)),
            [_] if wanted.is_some_and(|wanted| self.is_attached(&found, wanted)) => return Ok(Some(found)),
            [writer] => writer.clone(),
            _ => return Err(self.refuse("the resource has multiple provider attachments")),
        };
        let attached = journal.latest_where(&target, |id, entry| matches!(id.action, OperationAction::Attach | OperationAction::Assign) && entry.outcome() == Some(&OperationOutcome::Applied));
        let previous = attached.and_then(|(_, entry)| entry.machine());
        let Some(previous) = previous else {
            let unowned = self.asset.attachment().is_some().then(|| self.refuse("the resource is attached to a different machine whose attachment was never recorded"));
            return unowned.map_or(Ok(Some(found)), Err);
        };
        let host = Host::recorded(previous, &state).filter(|host| self.is_same(&host.identity.id, &writer.machine));
        let host = host.ok_or_else(|| self.refuse("the current machine differs from the recorded attachment"))?;
        let location = self.environment.machines.iter().find(|machine| machine.id == *previous).unwrap_or(self.scope);
        self.stopped(location, &host, "the recorded machine must be stopped before moving its attachment").await?;
        self.detach(run, Some((host, writer.interface))).await
    }

    async fn detach(&self, run: &Provisioning<Shared<'_, '_, Deployed>>, writer: Option<(Host, Option<String>)>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let submit = async |found: Option<&Observation<AssetDetails>>, Attempt { request, owner }| match (&self.provider, found, &writer) {
            (Provider::Disks(disks), Some(found), Some((host, interface))) => Ok(disks.detach(&found.identity, host.machine(), interface.as_deref(), Some(owner), request).await?),
            (Provider::Addresses(addresses), Some(found), Some((host, interface))) =>
                Ok(addresses.unassign(&found.identity, host.machine(), interface.as_deref(), self.provider_owner(owner), request).await?),
            _ => Err(self.refuse("its attachment changed during the request")),
        };
        let free = |found: Option<&Observation<AssetDetails>>, _| found.is_some_and(|found| found.ready && found.observed.attachments().is_empty());
        let detachment = self.reconciler(Repetition::Conditional, free, submit);
        Ok(match detachment.converge(run, self.key(OperationAction::Detach), self.intent(OperationAction::Detach, Some(&self.scope.id))?).await?.1 {
            Poll::Ready(found) => found,
            Poll::Pending => None,
        })
    }

    async fn stopped(&self, machine: &Machine, host: &Host, reason: &str) -> Result<(), DeploymentError> {
        let observed = located(&self.accounts, &machine.capacity, &host.identity.id).await?;
        (self.is_same(&observed.id, &host.identity.immutable) && observed.is_stopped()).ok_or_else(|| self.refuse(reason))
    }

    async fn look(&self, state: &Snapshot<Deployed>) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let held = history(state, &self.target())?;
        let found = self.read(held.lookup()).await?;
        identified(&held, &self.target(), found.as_ref())?;
        Ok(found)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn observe(
    environment: &Environment,
    accounts: &Accounts,
    state: &Snapshot<Deployed>,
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
    let run = provisioning(claim, revision, Some(deadline));
    let (mut prepared, mut failures) = (BTreeSet::new(), Vec::new());
    for asset in ordered(environment)? {
        let key = asset.key();
        if asset.dependency().is_some_and(|source| !prepared.contains(&source)) {
            continue;
        }
        let preparing = async {
            let seen = observed.remove(&key).transpose()?;
            (seen.as_ref() == planned.get(&key).copied()).ok_or_else(|| refused(&key.clone().into(), "changed after planning"))?;
            let work = AssetWork::open(asset, environment, accounts, &run.journal.state()).await?;
            let Some(ready) = work.ensure(&run).await? else { return Ok(()) };
            let Some(found) = work.move_from(ready, &run).await? else { return Ok(()) };
            if work.size().is_some() && matches!(found.observed, AssetDetails::Disk(Disk { bytes: None, .. })) {
                return Err(work.refuse("the provider did not report the recorded disk's capacity"));
            }
            if !work.is_grown(&found) || run.journal.state().journal().unsettled_for(&work.target(), OperationAction::Grow).is_some() {
                work.grow(&run).await?;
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
    instance: &machines::Machine,
    accounts: &Accounts,
    claim: &mut Claim<'_, Deployed>,
    (revision, deadline): (Revision, Instant),
) -> Result<bool, DeploymentError> {
    let run = provisioning(claim, revision, Some(deadline));
    let mut assigned = false;
    for asset in environment.machine_assets.0.iter().filter(|asset| asset.attachment() == Some(&machine.id)) {
        let work = AssetWork::open(asset, environment, accounts, &run.journal.state()).await?;
        accepts(work.location(), &machine.capacity, asset, None).ok_or_else(|| work.refuse("the asset and its attachment target have incompatible provider locations"))?;
        let found = work.look(&run.journal.state()).await?.ok_or_else(|| work.refuse("the requested attachment has no observed asset"))?;
        let holder = work.holder.as_ref().filter(|holder| work.is_same(&holder.identity.immutable, &instance.id));
        let holder = holder.ok_or_else(|| work.refuse("the attachment target has no verified provider allocation"))?;
        let (target, action, needed) = (work.target(), work.attaches()?, !work.is_attached(&found, &holder.identity.id));
        let state = run.journal.state();
        let journal = state.journal();
        let attached = journal.latest_where(&target, |id, entry| id.action == action && entry.outcome() == Some(&OperationOutcome::Applied) && entry.machine() == Some(&machine.id)).is_some();
        if needed || !attached || journal.unsettled_for(&target, action).is_some() {
            work.attach(&run).await?;
            assigned |= needed && action == OperationAction::Assign;
        }
    }
    Ok(assigned)
}

pub(crate) async fn find(environment: &Environment, accounts: &Accounts, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
    AssetWork::open(declared(environment, target)?, environment, accounts, state).await?.look(state).await
}

pub(crate) async fn remove(environment: &Environment, accounts: &Accounts, target: &OperationTarget, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Uuid, DeploymentError> {
    let work = AssetWork::open(declared(environment, target)?, environment, accounts, &run.journal.state()).await?;
    let submit = async |found: Option<&Observation<AssetDetails>>, Attempt { request, owner }| match found {
        Some(found) => work.delete(found, owner, request).await,
        None => Ok(Submission { id: None, operation: None }),
    };
    let removal = work.reconciler(Repetition::Conditional, |found: Option<&Observation<AssetDetails>>, _| found.is_none(), submit);
    removal.retire(run, target.clone(), work.intent(OperationAction::Retire, None)?).await
}

pub(crate) async fn repair(environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    let Ok(asset) = declared(environment, &id.target) else { return Ok(false) };
    let work = AssetWork::open(asset, environment, accounts, claim.state()).await?;
    let run = provisioning(claim, id.revision, None);
    match id.action {
        OperationAction::Grow => work.grow(&run).await,
        OperationAction::Attach | OperationAction::Assign => work.attach(&run).await,
        OperationAction::Detach => Ok(work.detach(&run, None).await?.is_some()),
        action if action == work.acquisition() => Ok(work.ensure(&run).await?.is_some()),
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
