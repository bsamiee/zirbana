use core::borrow::Borrow;
use core::fmt::Display;
use core::{future::ready, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, stream};
use object_store::path::Path;
use secrecy::ExposeSecret;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider;
use zirbana::reference::{Address, Kind, Renames, Rewriter, Segment};
use zirbana::{View, literal};
use zirbana_docker::ProjectClient;
use zirbana_kubernetes::Cluster;
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Files, Holder, Partition, Readers, Scope, StateFailure, StateKey, Store};

use super::invocations::Ledger;
use super::partitions::Partitioned;
use super::renames::conflict;
use super::work::Infrastructure;
use super::{Snapshot, controllers, environment_address};
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::{MissingCredential, Secrets};
use crate::host::ownership::checkout;
use crate::host::paths::{EngineHome, Location};
use crate::host::{Host, Run, boxed};
use crate::{Cancel, DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RENAMES]

pub(crate) struct Review<'claim> {
    store: &'claim ClaimStore,
    environment: &'claim Name,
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
        self.claim.require_current().await?;
        self.rename().await
    }

    pub(crate) async fn rename(self) -> Result<&'claim Claim, StateFailure> {
        let Self { store, environment, claim, relocation } = self;
        let (root, recorded, holder) = (environment_address(), &claim.held, &claim.holder);
        let (main, ledger) = (recorded.partition(), Ledger::of(recorded.partition()));
        let pending = recorded.found().get(&root).and_then(|part| Some((part, part.workload_renames.as_ref()?)));
        let relocation = match pending {
            Some((part, pending)) => {
                ledger.rename(pending, holder, async || recorded.require_current().await).await?;
                controllers::rename(main, pending, holder).await?;
                let settled = Snapshot { workload_renames: None, ..part.clone() };
                recorded.set(root.clone(), settled.split(|_| true).remove(&root)).await?;
                store.relocation(environment, &recorded.state()).await?
            }
            None => relocation,
        };
        if let Some(Relocation { next, moving, journal }) = relocation {
            match journal {
                Some(renames) => {
                    let part = next.get(&root);
                    let marked = Snapshot { workload_renames: Some(renames.clone()), ..part.cloned().unwrap_or_default() };
                    let prepare = async || {
                        let preparing = recorded.update(|state| {
                            *state = next.clone();
                            state.set(root.clone(), Some(marked));
                        });
                        preparing.await
                    };
                    ledger.rename(&renames, holder, prepare).await?;
                    controllers::rename(main, &renames, holder).await?;
                    recorded.set(root, part.cloned()).await?;
                }
                None => recorded.update(|state| *state = next).await?,
            }
            moving.iter().for_each(|(former, current)| tracing::info!(%environment, %former, %current, "renamed"));
        }
        claim.narrow().await?;
        Ok(claim)
    }
}

struct Relocation {
    next: zirbana_state::Snapshot<Address, Snapshot>,
    moving: BTreeMap<Address, Address>,
    journal: Option<Renames>,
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

    pub(crate) fn checkout(home: EngineHome<'_>, project: &str) -> Self {
        let root = Path::from(project.split_once('.').map_or(project, |(backend, _)| backend));
        let store = Arc::new(Files::new(home.path(Location::Checkout { project })));
        Self { environments: Partition { store, root, .. }, renames: Arc::default() }
    }

    pub(crate) fn local(document: &Document, host: &Host) -> Self { Self::checkout(EngineHome::User(&host.home), &checkout(&document.backend, &host.root).name).renaming(document) }
    pub(crate) async fn declared(view: &View<'_>, run: &Run, host: &Host) -> Result<Self, DeploymentError> { Self::declared_with(view.document, host, &credentials(view, run, host).await?).await }

    pub(crate) async fn declared_with(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        let key = document
            .state
            .as_ref()
            .map(|store| {
                let credential = Secret::from(store);
                let login = credential.is_supplied(held).then_some(()).ok_or_else(|| DeploymentError::from(MissingCredential(credential)).during(format!("open {store}")));
                crate::errors::both(state_key(held, store), login).map(|(key, ())| key)
            })
            .transpose()?;
        Ok(Self::over(stored(document.state.as_ref(), host, held).await?, &document.backend, key).renaming(document))
    }

    pub(crate) async fn unread(view: &View<'_>, run: &Run, host: &Host) -> Result<Self, DeploymentError> {
        let held = credentials(view, run, host).await?;
        Ok(Self::over(stored(view.document.state.as_ref(), host, &held).await?, &view.document.backend, None))
    }

    fn over(store: Arc<dyn Store>, backend: &Name, key: Option<StateKey>) -> Self {
        Self { environments: Partition { store, root: Path::from(backend.as_ref()), key: key.map(Arc::new), .. }, renames: Arc::default() }
    }

    pub fn renaming(self, document: &Document) -> Self {
        let renames = document.views().map(|view| (view.environment.id.name().clone(), view.renames()));
        let renames = renames.filter(|(_, renames)| !renames.is_empty());
        Self { renames: Arc::new(renames.collect()), ..self }
    }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(self.inspect(environment).await?.snapshot.unwrap_or_default()) }

    pub async fn inspect(&self, environment: &Name) -> Result<Observation, StateFailure> {
        let zirbana_state::Inspection { state, claims, readers } = self.environment(environment).inspect().await?;
        let change = self.relocation(environment, &state).await?;
        let snapshot = (!state.is_empty() || change.is_some()).then(|| projected(&state, change.as_ref()));
        Ok(Observation { snapshot, holders: claims.into_iter().map(|(holder, _)| holder).collect(), readers })
    }

    pub async fn open(&self, environment: &Name, scope: Scope, holder: &Holder) -> Result<Claim, StateFailure> {
        let (claim, relocation) = boxed(|| self.acquire(environment, scope, holder, ready(()))).await?;
        match boxed(|| Review { store: self, environment, claim: &claim, relocation }.rename()).await.map(drop) {
            Ok(()) => Ok(claim),
            Err(error) => {
                drop(claim.release().await);
                Err(error)
            }
        }
    }

    pub(crate) fn previews(&self) -> Self { Self { environments: self.environments.child(".previews"), ..self.clone() } }
    pub(crate) fn preview_index(&self) -> Partition { self.environments.child(".preview-index") }
    pub(crate) fn environment(&self, name: &Name) -> Partition { Partition { root: self.environments.root.clone().join(name.as_ref()), ..self.environments.clone() } }
    pub(crate) async fn environments(&self) -> Result<BTreeSet<Name>, StateFailure> { Ok(self.environments.children().await?.into_keys().filter_map(|name| name.parse().ok()).collect()) }

    pub(crate) async fn reviewed<T>(
        &self,
        run: &Run,
        environment: &Name,
        scope: Scope,
        holder: &Holder,
        work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (claim, relocation) = self.awaited(run, &scope, async |patience| self.acquire(environment, scope.clone(), holder, sleep(patience)).await).await?;
        let worked = boxed(|| work(Review { store: self, environment, claim: &claim, relocation })).await;
        claim.finish(worked).await
    }

    async fn acquire(&self, environment: &Name, scope: Scope, holder: &Holder, stop: impl Future) -> Result<(Claim, Option<Relocation>), StateFailure> {
        let (named, mut stop) = (self.environment(environment), pin!(stop));
        let mut required = scope.clone();
        loop {
            let (asked, stop) = (required.clone(), stop.as_mut());
            let claim = boxed(|| named.claim_until::<Address, Snapshot>(asked, holder, stop)).await?;
            match boxed(|| self.relocation(environment, claim.found())).await {
                Ok(relocation) if required.is_everything() || relocation.is_none() && workload_renames(claim.found()).is_none() => break Ok((Claim::new(scope, holder, claim), relocation)),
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
        let is_command = run.waits && scope.excess(&Scope::write([Segment::Operation])).is_some();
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

    async fn relocation(&self, environment: &Name, recorded: &zirbana_state::Snapshot<Address, Snapshot>) -> Result<Option<Relocation>, StateFailure> {
        let Some(renames) = self.renames.get(environment) else { return Ok(None) };
        let relocating =
            renames.affects(&[Kind::App, Kind::Container, Kind::Daemon, Kind::Machine]).then(async || Ledger::of(&self.environment(environment)).identities(workload_renames(recorded), renames).await);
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
}

// --- [CLAIMS]

#[derive(Debug)]
#[must_use]
pub struct Claim {
    scope: Scope,
    holder: Holder,
    held: zirbana_state::Claim<Address, Snapshot>,
    joined: Mutex<Option<(u64, Arc<Snapshot>)>>,
    begun: OnceLock<(Option<Uuid>, Option<Fingerprint>)>,
}

impl Claim {
    fn new(scope: Scope, holder: &Holder, held: zirbana_state::Claim<Address, Snapshot>) -> Self { Self { scope, holder: holder.clone(), held, joined: Mutex::default(), begun: OnceLock::new() } }

    pub fn state(&self) -> Arc<Snapshot> { self.joined(&self.held.state()) }
    pub(crate) const fn scope(&self) -> &Scope { &self.scope }
    pub(crate) fn id(&self) -> Uuid { self.held.id() }
    pub(crate) fn lease(&self) -> Duration { self.held.partition().lease }
    pub(crate) fn begun(&self) -> Option<Uuid> { self.begun.get()?.0 }
    pub(crate) fn writes(&self, address: &impl Display) -> bool { self.scope.writes(address) }

    pub fn begin(&self, release: Uuid, review: Option<Fingerprint>) { _ = self.begun.set((Some(release), review)); }
    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }
    pub async fn update<T>(&self, change: impl FnOnce(&mut Snapshot) -> T) -> Result<T, StateFailure> { self.try_update(|state| Ok(change(state))).await }

    pub async fn try_update<T, E: From<StateFailure>>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E> {
        boxed(|| self.held.try_update(|state| self.revise(state, None, change))).await
    }

    pub(crate) fn approve(&self, review: Fingerprint) { _ = self.begun.set((None, Some(review))); }
    pub(crate) async fn admit(&self) -> Result<(), StateFailure> { self.held.admit().await }
    pub(crate) async fn while_held<T>(&self, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> { self.held.while_held(work).await }
    pub(crate) fn fenced(&self, docker: ProjectClient) -> ProjectClient { docker.with(|docker| docker.fenced(self.held.fence())) }
    pub(crate) fn fenced_cluster(&self, cluster: Cluster) -> Cluster { cluster.fenced(self.held.fence()) }

    pub(crate) fn operations(&self) -> impl Stream<Item = Result<Arc<Snapshot>, StateFailure>> {
        const INTERVAL: Duration = Duration::from_secs(5);
        let changes = (!self.scope.covers(&Segment::Operation)).then(|| self.held.partition().changes(&operations(), INTERVAL));
        stream::iter(changes).flatten().then(async move |change| {
            change?;
            self.current().await
        })
    }

    pub(crate) async fn current(&self) -> Result<Arc<Snapshot>, StateFailure> { self.refreshed(operations()).await }
    pub(crate) async fn current_at(&self, addresses: &BTreeSet<Address>) -> Result<Arc<Snapshot>, StateFailure> { self.refreshed(operations().reading(addresses)).await }

    pub(crate) async fn beside<T>(&self, parts: impl IntoIterator<Item: Borrow<Address>>, work: impl AsyncFnOnce(&Self) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.claiming(parts, self.held.ended(), work).await
    }

    pub(crate) async fn briefly<T>(&self, parts: impl IntoIterator<Item: Borrow<Address>>, work: impl AsyncFnOnce(&Self) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.claiming(parts, ready(()), work).await
    }

    pub(crate) async fn forget(&self, address: &Address) -> Result<(), StateFailure> { self.update(|state| drop(state.records.remove(address))).await }

    pub(crate) async fn record<T>(&self, address: &Address, change: impl FnOnce(&mut Record<Infrastructure>) -> T) -> Result<T, StateFailure> {
        let settling = boxed(|| {
            self.held.try_update(|state| {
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
                        self.place(state, address.clone(), Some(part), approved);
                    }
                }
                Ok(output)
            })
        });
        settling.await
    }

    pub async fn release(self) -> Result<(), StateFailure> { self.held.release().await }
    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> { self.held.during(async |_| result).await }

    async fn refreshed(&self, scope: Scope) -> Result<Arc<Snapshot>, StateFailure> {
        self.held.refresh(&scope).await?;
        Ok(self.state())
    }

    async fn claiming<T>(&self, parts: impl IntoIterator<Item: Borrow<Address>>, stop: impl Future, work: impl AsyncFnOnce(&Self) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let unclaimed = parts.into_iter().map(|part| part.borrow().clone()).filter(|part| !self.writes(part)).collect::<BTreeSet<_>>();
        if unclaimed.is_empty() {
            return work(self).await;
        }
        let scope = Scope::write(&unclaimed);
        let claim = Self::new(scope.clone(), &self.holder, self.held.partition().claim_until(scope, &self.holder, stop).await?);
        let worked = boxed(|| work(&claim)).await;
        let worked = claim.finish(worked).await;
        DeploymentError::cleaned(worked, self.current_at(&unclaimed).await.map(drop).map_err(DeploymentError::from))
    }

    async fn narrow(&self) -> Result<(), StateFailure> {
        let narrowing = (self.held.scope() != self.scope).then(|| self.held.narrow(self.scope.clone()));
        OptionFuture::from(narrowing).await.unwrap_or(Ok(()))
    }

    fn joined(&self, state: &zirbana_state::Snapshot<Address, Snapshot>) -> Arc<Snapshot> {
        let mut joined = self.joined.lock();
        let known = joined.take_if(|(version, _)| *version == state.version());
        let (_, state) = joined.insert(known.unwrap_or_else(|| (state.version(), Arc::new(state.into()))));
        Arc::clone(state)
    }

    fn revise<T, E>(&self, state: &mut zirbana_state::Snapshot<Address, Snapshot>, approved: Option<Fingerprint>, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let base = self.joined(state);
        let mut draft = Snapshot::clone(&base);
        let output = change(&mut draft)?;
        draft.volumes.require_exclusive()?;
        let mut changed = draft.changed(&base).collect::<BTreeSet<_>>();
        let mut parts = draft.split(|address| changed.contains(address));
        changed.retain(|address| parts.contains_key(address) || self.writes(address));
        for address in changed {
            let part = parts.remove(&address);
            let begun = part.as_ref().and_then(|part| part.releases.begun(&address)).filter(|release| base.releases.begun(&address) != Some(*release));
            let approved = approved.or_else(|| begun?.approval(&address));
            self.place(state, address, part, approved);
        }
        Ok(output)
    }

    fn place(&self, state: &mut zirbana_state::Snapshot<Address, Snapshot>, address: Address, part: Option<Snapshot>, approved: Option<Fingerprint>) {
        let review = self.begun.get().map_or(approved, |(_, review)| *review);
        let next = part.map(|part| Snapshot { changed_by: review.into_iter().map(|review| (address.clone(), review)).collect(), ..part });
        let recorded = |part: Option<&Snapshot>| {
            let record = part.and_then(|part| part.records.get(&address)).filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]));
            let releases = record.into_iter().flat_map(Record::requests).filter(|request| request.action != Action::Remove);
            let releases = releases.filter(|request| request.outputs().is_some() || request.receipt.is_some());
            releases.map(|request| (address.child(Segment::Order(request.id)), Arc::new(request.clone()))).collect::<BTreeMap<_, _>>()
        };
        let (mut former, stays) = (recorded(state.get(&address)), recorded(next.as_ref()));
        former.retain(|request, _| !stays.contains_key(request));
        Snapshot { former, ..Snapshot::default() }.split(|_| true).into_iter().for_each(|(address, part)| state.set(address, Some(part)));
        state.set(address, next);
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SNAPSHOTS]

impl From<&zirbana_state::Snapshot<Address, Self>> for Snapshot {
    fn from(state: &zirbana_state::Snapshot<Address, Self>) -> Self {
        let mut joined = Self::default();
        joined.extend(state.iter().map(|(_, part)| part.clone()));
        joined
    }
}

fn operations() -> Scope { Scope::default().reading([Segment::Operation]) }
fn workload_renames(recorded: &zirbana_state::Snapshot<Address, Snapshot>) -> Option<&Renames> { recorded.get(&environment_address())?.workload_renames.as_ref() }

fn projected(recorded: &zirbana_state::Snapshot<Address, Snapshot>, change: Option<&Relocation>) -> Snapshot {
    let mut state = Snapshot::from(change.map_or(recorded, |change| &change.next));
    let journal = state.workload_renames.take().into_iter().chain(change.and_then(|change| change.journal.clone())).collect();
    Snapshot { moving: change.map_or_default(|change| change.moving.clone()), journal, ..state }
}

// --- [ACCESS]

pub(crate) async fn stored(store: Option<&provider::Store>, host: &Host, held: &Secrets) -> Result<Arc<dyn Store>, DeploymentError> {
    let Some(store) = store else { return Ok(Arc::new(Files::new(EngineHome::User(&host.home).path(Location::Store)))) };
    held.accounts().state_store(store).await
}

pub(crate) fn state_key(held: &Secrets, reads: impl Display) -> Result<StateKey, DeploymentError> {
    let key = held.require(&literal!(VariableName, ROOT_KEY)).map_err(during(format_args!("open {reads}")))?;
    key.expose_secret().parse().map_err(during(format_args!("read `{ROOT_KEY}` as an identity that `age-keygen -pq` prints")))
}

async fn credentials(view: &View<'_>, run: &Run, host: &Host) -> Result<Secrets, DeploymentError> {
    OptionFuture::from(view.document.state.as_ref().map(|_| Secrets::read(view.secret_sources().state, &run.reads, host))).await.transpose().map(Option::unwrap_or_default)
}
