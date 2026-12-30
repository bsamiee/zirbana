use core::fmt::Display;
use core::{future::ready, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, stream};
use object_store::path::Path;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider;
use zirbana::reference::{Address, Kind, LOCAL, Renames, Rewriter, Segment};
use zirbana_docker::Docker;
use zirbana_kubernetes::Cluster;
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Draft, Fingerprint, Revision};
use zirbana_state::{Files, Holder, Partition, Readers, Scope, StateFailure, StateKey, Store};

use super::invocations::Ledger;
use super::partitions::Partitioned;
use super::renames::conflict;
use super::work::Infrastructure;
use super::{Snapshot, controllers, environment_address, is_stored_alike};
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::{AccountError, Secrets};
use crate::host::ownership::checkout;
use crate::host::paths::{EngineHome, Location};
use crate::host::{Host, Run, boxed};
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RENAMES]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkloadRenames {
    renames: Renames,
    created: bool,
}

zirbana::Rewrite! { Infrastructure: WorkloadRenames }

impl PartialEq for WorkloadRenames {
    fn eq(&self, other: &Self) -> bool { is_stored_alike(self, other) }
}

struct Relocation {
    next: zirbana_state::Snapshot<Address, Snapshot>,
    moving: BTreeMap<Address, Address>,
    journal: Option<Renames>,
}

pub(crate) struct Review<'claim> {
    store: &'claim ClaimStore,
    environment: &'claim Name,
    holder: &'claim Holder,
    pub(crate) claim: &'claim Claim,
    relocation: Option<Relocation>,
}

impl<'claim> Review<'claim> {
    pub(crate) fn state(&self) -> Arc<Snapshot> {
        let recorded = self.claim.held.found();
        match self.relocation.as_ref() {
            None if workload_renames(recorded).is_none() => self.claim.state(),
            change => Arc::new(projected(recorded, change)),
        }
    }

    pub(crate) async fn accept(self) -> Result<&'claim Claim, StateFailure> {
        let Self { store, environment, holder, claim, relocation } = self;
        claim.require_current().await?;
        store.rename(environment, holder, claim, relocation).await?;
        Ok(claim)
    }
}

// --- [STORES]

#[derive(Debug)]
pub struct Observation {
    pub snapshot: Option<Snapshot>,
    pub holders: Vec<Holder>,
    pub readers: Option<Readers>,
}

#[derive(Debug, Clone)]
pub struct ClaimStore {
    environments: Partition,
    renames: Arc<BTreeMap<Name, Renames>>,
}

impl ClaimStore {
    pub fn new(store: impl Store + 'static, backend: &Name, key: Option<StateKey>) -> Self { Self::over(Arc::new(store), backend, key) }

    pub(crate) fn previews(&self) -> Self { Self { environments: self.environments.child(".previews"), renames: Arc::default() } }

    pub(crate) fn preview_index(&self) -> Partition { self.environments.child(".preview-index") }

    fn over(store: Arc<dyn Store>, backend: &Name, key: Option<StateKey>) -> Self {
        Self { environments: Partition { store, root: Path::from(backend.as_ref()), key: key.map(Arc::new), .. }, renames: Arc::default() }
    }

    pub(crate) fn checkout(home: EngineHome<'_>, project: &str) -> Self {
        let root = Path::from(project.split_once('.').map_or(project, |(backend, _)| backend));
        let store = Arc::new(Files::new(home.path(Location::Checkout { project })));
        Self { environments: Partition { store, root, .. }, renames: Arc::default() }
    }

    pub(crate) fn local(document: &Document, host: &Host) -> Self { Self::checkout(EngineHome::User(&host.home), &checkout(&document.backend, &host.root).name).renaming(document) }

    pub(crate) async fn declared(document: &Document, host: &Host, environment: Option<&zirbana::environment::Environment>) -> Result<Self, DeploymentError> {
        let held = OptionFuture::from(document.state.as_ref().map(|_| Secrets::state(document, environment, host))).await.transpose()?.unwrap_or_default();
        Self::declared_with(document, host, &held).await
    }

    pub(crate) async fn declared_with(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        let key = document
            .state
            .as_ref()
            .map(|store| {
                let credential = Secret::from(store);
                let login = credential
                    .is_supplied(|name| held.names.contains_key(name), held.is_ambient())
                    .then_some(())
                    .ok_or_else(|| AccountError::MissingCredential { target: store.to_string(), credential }.into());
                crate::errors::both(state_key(held, store), login).map(|(key, ())| key)
            })
            .transpose()?;
        Ok(Self::over(stored(document.state.as_ref(), host, held).await?, &document.backend, key).renaming(document))
    }

    pub(crate) async fn unread(document: &Document, host: &Host, environment: Option<&zirbana::environment::Environment>) -> Result<Self, DeploymentError> {
        let held = OptionFuture::from(document.state.as_ref().map(|_| Secrets::state(document, environment, host))).await.transpose()?.unwrap_or_default();
        Ok(Self::over(stored(document.state.as_ref(), host, &held).await?, &document.backend, None))
    }

    #[must_use]
    pub fn renaming(self, document: &Document) -> Self {
        let named = document.environments.iter().map(|environment| (environment.id.name().clone(), document.renames(Some(environment))));
        let renames = named.chain([(literal!(Name, LOCAL), document.renames(None))]).filter(|(_, renames)| !renames.is_empty());
        Self { renames: Arc::new(renames.collect()), ..self }
    }

    pub(crate) async fn environments(&self) -> Result<BTreeSet<Name>, StateFailure> { Ok(self.environments.stored().await?.iter().filter_map(|root| Name::try_new(root.filename()?).ok()).collect()) }

    pub(crate) fn environment(&self, name: &Name) -> Partition { Partition { root: self.environments.root.clone().join(name.as_ref()), ..self.environments.clone() } }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(self.inspect(environment).await?.snapshot.unwrap_or_default()) }

    pub async fn inspect(&self, environment: &Name) -> Result<Observation, StateFailure> {
        let zirbana_state::Inspection { state, claims, readers } = self.environment(environment).inspect().await?;
        let change = self.relocation(environment, &state).await?;
        let snapshot = (!state.is_empty() || change.is_some()).then(|| projected(&state, change.as_ref()));
        Ok(Observation { snapshot, holders: claims.into_iter().map(|(holder, _)| holder).collect(), readers })
    }

    pub async fn open(&self, environment: &Name, scope: Scope, holder: &Holder) -> Result<Claim, StateFailure> { self.open_until(environment, scope, holder, ready(())).await }

    pub(crate) async fn open_until(&self, environment: &Name, scope: Scope, holder: &Holder, stop: impl Future) -> Result<Claim, StateFailure> {
        let (claim, relocation) = boxed(|| self.acquire(environment, scope, holder, stop)).await?;
        match boxed(|| self.rename(environment, holder, &claim, relocation)).await {
            Ok(()) => Ok(claim),
            Err(error) => {
                drop(claim.release().await);
                Err(error)
            }
        }
    }

    async fn acquire(&self, environment: &Name, scope: Scope, holder: &Holder, stop: impl Future) -> Result<(Claim, Option<Relocation>), StateFailure> {
        let (named, mut stop) = (self.environment(environment), pin!(stop));
        let mut required = scope.clone();
        loop {
            let (asked, stop) = (required.clone(), stop.as_mut());
            let claim = boxed(|| named.claim_until::<Address, Snapshot>(asked, holder, stop)).await?;
            match boxed(|| self.relocation(environment, claim.found())).await {
                Ok(relocation) if required.is_everything() || relocation.is_none() && workload_renames(claim.found()).is_none() => {
                    let outside = (required == scope).then(|| joined(Snapshot::default(), claim.found(), |address| !scope.covers(address)));
                    break Ok((Claim { scope, holder: holder.clone(), held: claim, view: Mutex::new(View { outside, joined: None }), begun: OnceLock::new() }, relocation));
                }
                Ok(_) => {
                    claim.release().await?;
                    required = Scope::everything();
                }
                Err(error) => {
                    drop(claim.release().await);
                    break Err(error);
                }
            }
        }
    }

    async fn awaited<T>(&self, run: &Run, scope: &Scope, entering: impl AsyncFn(Duration) -> Result<T, StateFailure>) -> Result<T, DeploymentError> {
        let lease = self.environments.lease;
        let is_command = run.waits() && scope.excess(&operating()).is_some();
        let entered = run.bounded(async || Ok::<_, DeploymentError>(entering(Duration::ZERO).await)).await?;
        let held = match entered {
            Err(held @ StateFailure::Held { .. }) if is_command => held,
            settled => return settled.map_err(DeploymentError::from),
        };
        tracing::warn!(error = %held, "waits for the other command to end, for {lease:?} at most");
        tokio::select! {
            biased;
            cancel = run.interrupted() => Err(match cancel {
                Cancel::Timeout(_) => held.into(),
                Cancel::Signal(_) | Cancel::Requested => run.ended(cancel).during(format!("wait for another command, as {held}")),
            }),
            entered = boxed(|| entering(lease)) => entered.map_err(DeploymentError::from),
        }
    }

    pub(crate) async fn claimed<T>(&self, run: &Run, environment: &Name, scope: Scope, holder: &Holder, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let claim = self.awaited(run, &scope, async |patience| self.open_until(environment, scope.clone(), holder, sleep(patience)).await).await?;
        let result = boxed(|| work(&claim)).await;
        claim.finish(result).await
    }

    pub(crate) async fn reviewed<T>(
        &self,
        run: &Run,
        environment: &Name,
        scope: Scope,
        holder: &Holder,
        work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (claim, relocation) = self.awaited(run, &scope, async |patience| self.acquire(environment, scope.clone(), holder, sleep(patience)).await).await?;
        let worked = boxed(|| work(Review { store: self, environment, holder, claim: &claim, relocation })).await;
        claim.finish(worked).await
    }

    async fn relocation(&self, environment: &Name, recorded: &zirbana_state::Snapshot<Address, Snapshot>) -> Result<Option<Relocation>, StateFailure> {
        let Some(renames) = self.renames.get(environment) else { return Ok(None) };
        if let Some(conflict) = renames.conflict() {
            return Err(StateFailure::conflict(conflict, "has conflicting aliases. Each former address must lead to one current declaration"));
        }
        let relocating = renames
            .affects(&[Kind::App, Kind::Container, Kind::Daemon, Kind::Machine])
            .then(async || Ledger::of(&self.environment(environment)).identities(workload_renames(recorded).map(|pending| &pending.renames), renames).await);
        let (workloads, mut moving) = OptionFuture::from(relocating).await.transpose()?.unwrap_or_default();
        let enrolled = renames.affects(&[Kind::Machine]).then(async || controllers::moves(&self.environment(environment), renames).await);
        moving.extend(OptionFuture::from(enrolled).await.transpose()?.unwrap_or_default());
        let journal = (!moving.is_empty()).then(|| renames.clone());
        let owners = recorded.iter().flat_map(|(_, part)| part.services.owners());
        let known = recorded.addresses().chain(owners).chain(&workloads).flat_map(Address::ancestors).collect::<BTreeSet<_>>();
        let relocated = renames.apply(|renaming| {
            let mut renamed = BTreeSet::new();
            known.into_iter().for_each(|address| renamed.replace(renaming.address(address)).iter().for_each(|former| renaming.collided(former)));
            recorded.renamed(|address| renames.current(address), |part| part.clone().relocated(renaming, recorded))
        });
        let (next, moves) = relocated.map_err(conflict)?;
        moving.extend(moves);
        (!moving.is_empty()).then(|| Ok(Relocation { next: next?, moving, journal })).transpose()
    }

    async fn rename(&self, environment: &Name, holder: &Holder, claim: &Claim, relocation: Option<Relocation>) -> Result<(), StateFailure> {
        let (root, recorded) = (environment_address(), &claim.held);
        let main = self.environment(environment);
        let ledger = Ledger::of(&main);
        let pending = recorded.found().get(&root).and_then(|part| Some((part, part.workload_renames.as_ref()?)));
        let relocation = match pending {
            Some((part, pending)) => {
                ledger.rename(&pending.renames, holder, async || recorded.require_current().await).await?;
                controllers::rename(&main, &pending.renames, holder).await?;
                recorded.set(root.clone(), (!pending.created).then(|| Snapshot { workload_renames: None, ..part.clone() })).await?;
                self.relocation(environment, &recorded.state()).await?
            }
            None => relocation,
        };
        if let Some(Relocation { next, moving, journal }) = relocation {
            match journal {
                Some(renames) => {
                    let part = next.get(&root);
                    let workload_renames = Some(WorkloadRenames { renames: renames.clone(), created: part.is_none() });
                    let marked = Snapshot { workload_renames, ..part.cloned().unwrap_or_default() };
                    let prepare = async || recorded.update(|draft| draft.replace(&next).and_then(|()| draft.set(root.clone(), Some(marked)))).await;
                    ledger.rename(&renames, holder, prepare).await?;
                    controllers::rename(&main, &renames, holder).await?;
                    recorded.set(root, part.cloned()).await?;
                }
                None => recorded.update(|draft| draft.replace(&next)).await?,
            }
            moving.iter().for_each(|(former, current)| tracing::info!(%environment, %former, %current, "renamed"));
        }
        claim.narrow().await
    }
}

// --- [CLAIMS]

#[derive(Debug)]
#[must_use]
pub struct Claim {
    scope: Scope,
    holder: Holder,
    held: zirbana_state::Claim<Address, Snapshot>,
    view: Mutex<View>,
    begun: OnceLock<(Uuid, Option<Fingerprint>)>,
}

#[derive(Debug)]
struct View {
    outside: Option<Snapshot>,
    joined: Option<(u64, Arc<Snapshot>)>,
}

impl View {
    fn state(&mut self, claimed: &zirbana_state::Snapshot<Address, Snapshot>) -> Arc<Snapshot> {
        let known = self.joined.take_if(|(version, _)| *version == claimed.version());
        let (_, state) = self.joined.insert(known.unwrap_or_else(|| (claimed.version(), Arc::new(joined(self.outside.clone().unwrap_or_default(), claimed, |_| true)))));
        Arc::clone(state)
    }

    fn refresh(&mut self, (read, current): (&Scope, &zirbana_state::Snapshot<Address, Snapshot>), claimed: &Scope) {
        self.joined = None;
        self.outside = self.outside.take().map(|mut outside| {
            Partitioned::retain(&mut outside, |address| !read.covers(address));
            joined(outside, current, |address| !claimed.covers(address))
        });
    }
}

impl execution::Ledger<Infrastructure> for Claim {
    fn admit_change(&self) -> BoxFuture<'_, io::Result<()>> { Box::pin(self.admit().map_err(Into::into)) }

    fn ended(&self) -> BoxFuture<'_, io::Error> { Box::pin(self.held.ended().map(Into::into)) }

    fn read(&self, address: &Address) -> Option<Record<Infrastructure>> { self.held.state().get(address)?.record(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Infrastructure>) -> BoxFuture<'write, io::Result<()>> {
        let record = Box::new(record);
        Box::pin(async move { self.record(address, |recorded| *recorded = *record).await.map_err(Into::into) })
    }
}

impl Claim {
    #[must_use]
    pub fn state(&self) -> Arc<Snapshot> { self.view.lock().state(&self.held.state()) }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match (result, self.release().await) {
            (Err(source), Err(unreleased)) => Err(source.cleanup(unreleased)),
            (result, released) => {
                released.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the claim. Its addresses are free once this program ends"));
                result
            }
        }
    }

    pub(crate) fn operations(&self) -> impl Stream<Item = Result<Arc<Snapshot>, StateFailure>> {
        const INTERVAL: Duration = Duration::from_secs(5);
        let changes = (!self.scope.covers(&Segment::Operation)).then(|| self.held.partition().changes(&operations(), INTERVAL));
        stream::iter(changes).flatten().then(async move |change| {
            change?;
            self.current().await
        })
    }

    pub(crate) async fn current(&self) -> Result<Arc<Snapshot>, StateFailure> { self.refreshed(operations()).await }

    pub(crate) async fn current_at(&self, address: &Address) -> Result<Arc<Snapshot>, StateFailure> { self.refreshed(operations().reading([address])).await }

    async fn refreshed(&self, scope: Scope) -> Result<Arc<Snapshot>, StateFailure> {
        let current = self.held.partition().read(&scope).await?;
        self.view.lock().refresh((&scope, &current), &self.scope);
        Ok(self.state())
    }

    pub(crate) const fn scope(&self) -> &Scope { &self.scope }

    pub(crate) async fn beside(&self, operations: BTreeSet<Address>) -> Result<Self, StateFailure> {
        let scope = Scope::write(operations);
        let claim = self.held.partition().claim_until(scope.clone(), &self.holder, self.held.ended()).await?;
        Ok(Self { scope, holder: self.holder.clone(), held: claim, view: Mutex::new(View { outside: Some(Snapshot::default()), joined: None }), begun: OnceLock::new() })
    }

    pub(crate) fn writes(&self, address: &impl Display) -> bool { self.scope.writes(address) }

    fn require_write(&self, address: &Address) -> Result<(), StateFailure> { self.writes(address).ok_or_else(|| StateFailure::conflict(address, "is outside the claimed addresses")) }

    async fn narrow(&self) -> Result<(), StateFailure> {
        let is_wider = self.view.lock().outside.is_none();
        let narrowing = is_wider.then(async || {
            let outside = joined(Snapshot::default(), &self.held.state(), |address| !self.scope.covers(address));
            self.held.narrow(self.scope.clone()).await?;
            *self.view.lock() = View { outside: Some(outside), joined: None };
            Ok(())
        });
        OptionFuture::from(narrowing).await.unwrap_or(Ok(()))
    }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        boxed(|| self.held.update(|state| self.revise(state, None, change))).await
    }

    fn revise<T, E>(&self, state: &mut Draft<'_, Address, Snapshot>, approved: Option<Fingerprint>, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let base = self.view.lock().state(state);
        let mut draft = Snapshot::clone(&base);
        let output = change(&mut draft)?;
        self.place_changes(state, &base, draft, approved)?;
        Ok(output)
    }

    fn place_changes(&self, state: &mut Draft<'_, Address, Snapshot>, base: &Snapshot, draft: Snapshot, approved: Option<Fingerprint>) -> Result<(), StateFailure> {
        draft.volumes.require_exclusive()?;
        let changed = Partitioned::changed(&draft, base).collect::<BTreeSet<_>>();
        let archived = draft.archived().map(|(_, request)| request.id).collect::<BTreeSet<_>>();
        let mut parts = draft.split(|address| changed.contains(address));
        changed.into_iter().try_for_each(|address| {
            let part = parts.remove(&address);
            let begun = part.as_ref().and_then(|part| part.releases.begun(&address)).filter(|release| base.releases.begun(&address) != Some(*release));
            let approved = approved.or_else(|| begun?.approval(&address));
            self.place(state, address, part, approved)
        })?;
        base.archived().filter(|(_, request)| !archived.contains(&request.id)).try_for_each(|(app, request)| {
            self.require_write(&app.child(Segment::Release))?;
            state.forget(revision(request))
        })
    }

    fn place(&self, state: &mut Draft<'_, Address, Snapshot>, address: Address, part: Option<Snapshot>, approved: Option<Fingerprint>) -> Result<(), StateFailure> {
        self.require_write(&address)?;
        let review = self.begun.get().map_or(approved, |(_, review)| *review);
        let part = part.map(|part| Snapshot { changed_by: review.into_iter().map(|review| (address.clone(), review)).collect(), ..part });
        replace(state, address, part)
    }

    pub(crate) async fn record<T>(&self, address: &Address, change: impl FnOnce(&mut Record<Infrastructure>) -> T) -> Result<T, StateFailure> {
        let settling = boxed(|| {
            self.held.update(|state| {
                let mut part = state.get(address).cloned().unwrap_or_default();
                let mut record = part.record(address).cloned().unwrap_or_default();
                let open = record.open().map(|request| request.id);
                let output = change(&mut record);
                let approved = part.changed_by(address).filter(|_| open.is_some() && open == record.last().map(|request| request.id));
                match part.effect(address, &record).map(drop) {
                    Some(()) => self.revise(state, approved, |draft| {
                        draft.settle(address, record);
                        Ok::<_, StateFailure>(())
                    })?,
                    None if part.record(address) == Some(&record) => (),
                    None => {
                        part.settle(address, record);
                        self.place(state, address.clone(), Some(part), approved)?;
                    }
                }
                Ok(output)
            })
        });
        settling.await
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }

    pub(crate) const fn id(&self) -> Uuid { self.held.id() }

    pub(crate) const fn lease(&self) -> Duration { self.held.partition().lease }

    pub fn begin(&self, release: Uuid, review: Option<Fingerprint>) { _ = self.begun.set((release, review)); }

    pub(crate) fn begun(&self) -> Option<Uuid> { self.begun.get().map(|&(release, _)| release) }

    pub(crate) async fn admit(&self) -> Result<(), StateFailure> { self.held.fence()().await }

    pub(crate) fn fenced(&self, docker: Docker) -> Docker {
        let fence = self.held.fence();
        docker.fenced(move || Box::pin(fence().map_err(Into::into)))
    }

    pub(crate) fn fenced_cluster(&self, cluster: Cluster) -> Cluster {
        let fence = self.held.fence();
        cluster.fenced(move || Box::pin(fence().map_err(Into::into)))
    }

    pub async fn release(self) -> Result<(), StateFailure> { self.held.release().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn operations() -> Scope { Scope::default().reading([Segment::Operation]) }

fn operating() -> Scope { Scope::write([Segment::Operation]) }

fn replace(state: &mut Draft<'_, Address, Snapshot>, address: Address, next: Option<Snapshot>) -> Result<(), StateFailure> {
    let recorded = |part: Option<&Snapshot>| {
        let record = part.and_then(|part| part.records.get(&address)).filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]));
        let releases = record.into_iter().flat_map(Record::requests).filter(|request| request.action != Action::Remove);
        releases.filter(|request| request.outputs().is_some() || request.receipt.is_some()).map(revision).collect::<BTreeSet<_>>()
    };
    let archived = &recorded(state.get(&address)) - &recorded(next.as_ref());
    archived.into_iter().try_for_each(|revision| state.release(revision, BTreeSet::from([address.clone()])))?;
    state.set(address, next)
}

const fn revision(request: &Request<Infrastructure>) -> Revision { Revision { at: request.at, id: request.id } }

// --- [SNAPSHOTS]

fn workload_renames(recorded: &zirbana_state::Snapshot<Address, Snapshot>) -> Option<&WorkloadRenames> { recorded.get(&environment_address())?.workload_renames.as_ref() }

fn projected(recorded: &zirbana_state::Snapshot<Address, Snapshot>, change: Option<&Relocation>) -> Snapshot {
    let mut state = Snapshot::from(change.map_or(recorded, |change| &change.next));
    let pending = state.workload_renames.take().map(|pending| pending.renames);
    let journal = pending.into_iter().chain(change.and_then(|change| change.journal.clone())).collect();
    Snapshot { moving: change.map_or_default(|change| change.moving.clone()), journal, ..state }
}

impl From<&zirbana_state::Snapshot<Address, Self>> for Snapshot {
    fn from(state: &zirbana_state::Snapshot<Address, Self>) -> Self { joined(Self::default(), state, |_| true) }
}

fn joined(beside: Snapshot, state: &zirbana_state::Snapshot<Address, Snapshot>, is_included: impl Fn(&Address) -> bool) -> Snapshot {
    let archived = state.releases().flat_map(|release| release.values.iter().map(|(address, part)| (release.revision.id, address, part)));
    let archived = archived.filter(|(_, address, _)| matches!(address.segments(), [Segment::App(_), Segment::Release]) && is_included(address));
    let archived = grouped::<_, _, Vec<_>>(archived.filter_map(|(request, address, part)| Some((address.parent()?, [(request, Arc::clone(part))]))));
    let mut joined = Snapshot { archived: beside.archived.into_iter().chain(archived).collect(), ..beside };
    joined.extend(state.iter().filter(|(address, _)| is_included(address)).map(|(_, part)| part.clone()));
    joined
}

// --- [ACCESS]

pub(crate) async fn stored(store: Option<&provider::Store>, host: &Host, held: &Secrets) -> Result<Arc<dyn Store>, DeploymentError> {
    let Some(store) = store else { return Ok(Arc::new(Files::new(EngineHome::User(&host.home).path(Location::Store)))) };
    let opened = held.accounts().state_store(store).await?;
    opened.ok_or_else(|| StateFailure::Unconditional { store: store.to_string() }.into())
}

pub(crate) fn state_key(held: &Secrets, reads: impl Display) -> Result<StateKey, DeploymentError> {
    let missing = || AccountError::MissingCredential { target: reads.to_string(), credential: Secret::Named(literal!(VariableName, ROOT_KEY)) };
    let unusable = |source: StateFailure| AccountError::Unusable { target: format!("`{ROOT_KEY}`, which holds an identity `age-keygen -pq` printed,"), source: source.into() };
    Ok(held.names.get(ROOT_KEY).ok_or_else(missing)?.expose_secret().parse::<StateKey>().map_err(unusable)?)
}
