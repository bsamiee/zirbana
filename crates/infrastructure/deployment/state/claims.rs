use core::error::Error;
use core::fmt::Display;
use core::{future::ready, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use futures::TryFutureExt;
use futures::future::{BoxFuture, OptionFuture};
use object_store::path::Path;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{Document, Renames};
use zirbana::provider;
use zirbana::reference::{Address, Kind, LOCAL, Segment};
use zirbana_docker::Docker;
use zirbana_provisioning::execution::Ledger;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Draft, Fingerprint, Revision};
use zirbana_state::{Environment, Files, Holder, Readers, Scope, StateFailure, StateKey, Store};

use super::Snapshot;
use crate::DeploymentError;
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::{AccountError, Secrets};
use crate::application::task::{Purpose, TaskRun};
use crate::host::ownership::checkout;
use crate::host::paths::{EngineHome, Location};
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RENAMES]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkloadRenames {
    renames: Renames,
    created: bool,
}

struct Relocation {
    next: zirbana_state::Snapshot<Address, Snapshot>,
    moving: BTreeMap<Address, Address>,
    journal: Option<Renames>,
}

pub(crate) struct Review<'held> {
    store: &'held ClaimStore,
    environment: &'held Name,
    holder: &'held Holder,
    pub(crate) claim: &'held Claim,
    relocation: Option<Relocation>,
}

impl<'held> Review<'held> {
    pub(crate) fn state(&self) -> Arc<Snapshot> {
        let held = self.claim.held.found();
        match self.relocation.as_ref() {
            None if workload_renames(held).is_none() => self.claim.state(),
            change => Arc::new(projected(held, change)),
        }
    }

    pub(crate) async fn accept(self) -> Result<&'held Claim, StateFailure> {
        let Self { store, environment, holder, claim, relocation } = self;
        claim.require_current().await?;
        store.rename(environment, holder, &claim.held, relocation).await?;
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
    environments: Environment,
    renames: Arc<BTreeMap<Name, Renames>>,
}

impl ClaimStore {
    pub fn new(store: impl Store + 'static, backend: &Name, key: Option<StateKey>) -> Self { Self::over(Arc::new(store), backend, key) }

    pub(crate) fn previews(&self) -> Self { Self { environments: self.environments.partition(".previews"), renames: Arc::default() } }

    pub(crate) fn preview_index(&self) -> Environment { self.environments.partition(".preview-index") }

    fn over(store: Arc<dyn Store>, backend: &Name, key: Option<StateKey>) -> Self {
        Self { environments: Environment { store, root: Path::from(backend.as_ref()), key: key.map(Arc::new), .. }, renames: Arc::default() }
    }

    pub(crate) fn checkout(home: EngineHome<'_>, project: &str) -> Self {
        let root = Path::from(project.split_once('.').map_or(project, |(backend, _)| backend));
        let store = Arc::new(Files::new(home.path(Location::Checkout { project })));
        Self { environments: Environment { store, root, .. }, renames: Arc::default() }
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

    pub(crate) fn environment(&self, name: &Name) -> Environment { Environment { root: self.environments.root.clone().join(name.as_ref()), ..self.environments.clone() } }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(self.inspect(environment).await?.snapshot.unwrap_or_default()) }

    pub async fn inspect(&self, environment: &Name) -> Result<Observation, StateFailure> {
        let zirbana_state::Inspection { state, claims, readers } = self.environment(environment).inspect().await?;
        let change = self.relocation(environment, &state).await?;
        let snapshot = (!state.is_empty() || change.is_some()).then(|| projected(&state, change.as_ref()));
        Ok(Observation { snapshot, holders: claims.into_iter().map(|(holder, _)| holder).collect(), readers })
    }

    pub async fn open(&self, environment: &Name, scope: Scope, holder: &Holder) -> Result<Claim, StateFailure> { self.open_until(environment, scope, holder, ready(())).await }

    pub(crate) async fn open_until(&self, environment: &Name, scope: Scope, holder: &Holder, stop: impl Future) -> Result<Claim, StateFailure> {
        let (claim, relocation) = self.acquire(environment, scope, holder, false, stop).await?;
        match self.rename(environment, holder, &claim.held, relocation).await {
            Ok(()) => Ok(claim),
            Err(error) => {
                drop(claim.release().await);
                Err(error)
            }
        }
    }

    async fn acquire(&self, environment: &Name, scope: Scope, holder: &Holder, reviewed: bool, stop: impl Future) -> Result<(Claim, Option<Relocation>), StateFailure> {
        let (named, mut stop) = (self.environment(environment), pin!(stop));
        let mut required = scope.clone();
        loop {
            let held = named.claim_until::<Address, Snapshot>(required.clone(), holder, stop.as_mut()).await?;
            match self.relocation(environment, held.found()).await {
                Ok(relocation) if !reviewed && required != scope => {
                    let moved = self.rename(environment, holder, &held, relocation).await;
                    moved.and(held.release().await)?;
                    required = scope.clone();
                }
                Ok(relocation) if required.writes(&"") || relocation.is_none() && workload_renames(held.found()).is_none() => {
                    let outside = joined(Snapshot::default(), held.found(), |address| !required.covers(address));
                    break Ok((Claim { scope, outside, held, joined: Mutex::default(), begun: OnceLock::new() }, relocation));
                }
                Ok(_) => {
                    held.release().await?;
                    required = Scope::everything();
                }
                Err(error) => {
                    drop(held.release().await);
                    break Err(error);
                }
            }
        }
    }

    pub(crate) async fn claimed<T>(&self, run: &Run, environment: &Name, scope: Scope, holder: &Holder, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let claim = run.bounded(async || self.open(environment, scope, holder).await.map_err(DeploymentError::from)).await?;
        let result = Box::pin(work(&claim)).await;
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
        let (claim, relocation) = run.bounded(async || self.acquire(environment, scope, holder, true, ready(())).await.map_err(DeploymentError::from)).await?;
        let worked = Box::pin(work(Review { store: self, environment, holder, claim: &claim, relocation })).await;
        claim.finish(worked).await
    }

    async fn relocation(&self, environment: &Name, held: &zirbana_state::Snapshot<Address, Snapshot>) -> Result<Option<Relocation>, StateFailure> {
        let Some(renames) = self.renames.get(environment) else { return Ok(None) };
        if let Some(conflict) = renames.conflict() {
            return Err(StateFailure::conflict(conflict, "has conflicting aliases. Each former address must lead to one current declaration"));
        }
        let relocating = renames
            .affects(&[Kind::App, Kind::Container, Kind::Daemon, Kind::Machine])
            .then(async || crate::application::workloads::identities(&self.environment(environment), workload_renames(held).map(|pending| &pending.renames), renames).await);
        let (workloads, mut moving) = OptionFuture::from(relocating).await.transpose()?.unwrap_or_default();
        let journal = (!moving.is_empty()).then(|| renames.clone());
        let (next, moves) = renames.apply(|renames| held.renamed(|address| renames.current(address), |part| part.clone().renamed(renames, held)))?;
        if journal.is_none() && moves.is_empty() {
            return Ok(None);
        }
        let next = if moves.is_empty() { held.clone() } else { next };
        moving.extend(moves);
        let owners = held.iter().flat_map(|(_, part)| part.services.owners());
        let known = held.addresses().chain(owners).chain(&workloads).flat_map(crate::changes::ancestors).collect::<BTreeSet<_>>();
        let mut occupied = BTreeSet::new();
        known.into_iter().try_for_each(|address| {
            let current = renames.current(&address);
            occupied.insert(current.clone()).ok_or_else(|| StateFailure::conflict(&current, "already holds state, so what was recorded at its former address cannot move there"))
        })?;
        Ok(Some(Relocation { next, moving, journal }))
    }

    async fn rename(&self, environment: &Name, holder: &Holder, claim: &zirbana_state::Claim<Address, Snapshot>, relocation: Option<Relocation>) -> Result<(), StateFailure> {
        let (root, held) = (super::environment_address(), claim.found());
        let store = &self.environment(environment);
        let pending = held.get(&root).and_then(|part| Some((part, part.workload_renames.as_ref()?)));
        let relocation = match pending {
            Some((part, pending)) => {
                crate::application::workloads::rename(store, &pending.renames, holder, async || claim.require_current().await).await?;
                claim.set(root.clone(), (!pending.created).then(|| Snapshot { workload_renames: None, ..part.clone() })).await?;
                self.relocation(environment, &claim.state()).await?
            }
            None => relocation,
        };
        let Some(Relocation { next, moving, journal }) = relocation else { return Ok(()) };
        if let Some(renames) = journal {
            let part = next.get(&root);
            let workload_renames = Some(WorkloadRenames { renames: renames.clone(), created: part.is_none() });
            let prepare = async || {
                claim
                    .update(|draft| {
                        draft.replace(&next)?;
                        draft.set(root.clone(), Some(Snapshot { workload_renames, ..part.cloned().unwrap_or_default() }))
                    })
                    .await
            };
            crate::application::workloads::rename(store, &renames, holder, prepare).await?;
            claim.set(root, part.cloned()).await?;
        } else {
            claim.update(|draft| draft.replace(&next)).await?;
        }
        moving.iter().for_each(|(former, current)| tracing::info!(%environment, %former, %current, "renamed"));
        Ok(())
    }
}

// --- [CLAIMS]

#[derive(Debug)]
#[must_use]
pub struct Claim {
    scope: Scope,
    outside: Snapshot,
    held: zirbana_state::Claim<Address, Snapshot>,
    joined: Mutex<Option<(u64, Arc<Snapshot>)>>,
    begun: OnceLock<(Uuid, Option<Fingerprint>)>,
}

impl Ledger<Address> for Claim {
    fn admit_change(&self) -> BoxFuture<'_, Result<(), Box<dyn Error + Send + Sync>>> { Box::pin(self.admit().map_err(Into::into)) }

    fn read(&self, address: &Address) -> Option<Record<Address>> { self.held.state().get(address)?.records.get(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move {
            let reviewed = match self.begun.get() {
                Some((_, reviewed)) => *reviewed,
                None => record.last().and_then(|request| {
                    let release = request.release?;
                    let state = self.state();
                    let review = state.pending.values().find(|held| held.revision.id == release)?.reviewed.as_ref()?;
                    review.scope.writes(address).then_some(review.fingerprint)
                }),
            };
            let written = if record.removed().is_some() {
                let vacating = self.update_for(reviewed, |state| {
                    state.vacate(address, record);
                    Ok(())
                });
                vacating.await
            } else {
                self.record_for(address, reviewed, |held| *held = record).await
            };
            written.map_err(|error: StateFailure| error.into())
        })
    }
}

impl Claim {
    #[must_use]
    pub fn state(&self) -> Arc<Snapshot> { self.joined(&self.held.state()) }

    fn joined(&self, held: &zirbana_state::Snapshot<Address, Snapshot>) -> Arc<Snapshot> {
        let mut current = self.joined.lock();
        let known = current.as_ref().filter(|(version, _)| *version == held.version()).map(|(_, state)| Arc::clone(state));
        known.unwrap_or_else(|| Arc::clone(&current.insert((held.version(), Arc::new(joined(self.outside.clone(), held, |_| true)))).1))
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match (result, self.release().await) {
            (Err(source), Err(unreleased)) => Err(source.cleanup(unreleased)),
            (result, released) => {
                released.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the claim. Its addresses are free once this program ends"));
                result
            }
        }
    }

    pub(crate) fn writes(&self, address: &impl Display) -> bool { self.scope.writes(address) }

    fn require_write(&self, address: &Address) -> Result<(), StateFailure> { self.writes(address).ok_or_else(|| StateFailure::conflict(address, "is outside the claimed addresses")) }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.update_for(None, change).await
    }

    async fn update_for<T, E>(&self, approved: Option<Fingerprint>, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.held
            .update(|state| {
                let base = self.joined(state);
                let mut draft = Snapshot::clone(&base);
                let output = change(&mut draft)?;
                let changed = draft.changed(&base);
                let mut parts = draft.split(|address| changed.contains(address));
                let reviewed = self.reviewed().or(approved);
                changed.into_iter().try_for_each(|address| {
                    self.require_write(&address)?;
                    let review = reviewed.or_else(|| {
                        let begun = draft.pending.get(&address).filter(|release| self.begun.get().is_none() && base.pending.get(&address) != Some(*release))?;
                        let review = begun.reviewed.as_ref()?;
                        review.scope.writes(&address).then_some(review.fingerprint)
                    });
                    let part = parts.remove(&address).map(|part| advanced(part, &address, review));
                    replace(state, address, part)
                })?;
                let kept = draft.released().map(|(_, request)| request.id).collect::<BTreeSet<_>>();
                base.released().filter(|(_, request)| !kept.contains(&request.id)).try_for_each(|(app, request)| {
                    self.require_write(&app.child(Segment::Release))?;
                    state.forget(revision(request))
                })?;
                Ok(output)
            })
            .await
    }

    pub(crate) async fn record<T>(&self, address: &Address, change: impl FnOnce(&mut Record<Address>) -> T) -> Result<T, StateFailure> { self.record_for(address, self.reviewed(), change).await }

    async fn record_for<T>(&self, address: &Address, review: Option<Fingerprint>, change: impl FnOnce(&mut Record<Address>) -> T) -> Result<T, StateFailure> {
        self.require_write(address)?;
        self.held
            .update(|state| {
                let before = state.get(address);
                let mut part = before.cloned().unwrap_or_default();
                let held = part.records.entry(address.clone()).or_default();
                let output = change(held);
                let run = TaskRun::latest(held);
                part.last_runs.extend(run.filter(|run| matches!(run.purpose, Purpose::Release { .. })).map(|run| (address.clone(), run)));
                let part = match before {
                    Some(before) if before.records == part.records && before.last_runs == part.last_runs => part,
                    _ => advanced(part, address, review),
                };
                replace(state, address.clone(), Some(part))?;
                Ok(output)
            })
            .await
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }

    pub(crate) const fn id(&self) -> Uuid { self.held.id() }

    pub(crate) fn begin(&self, release: Uuid, review: Option<Fingerprint>) { _ = self.begun.set((release, review)); }

    pub(crate) fn begun(&self) -> Option<Uuid> { self.begun.get().map(|&(release, _)| release) }

    fn reviewed(&self) -> Option<Fingerprint> { self.begun.get().and_then(|&(_, review)| review) }

    pub(crate) async fn admit(&self) -> Result<(), StateFailure> { self.held.fence()().await }

    pub(crate) fn fenced(&self, docker: Docker) -> Docker {
        let fence = self.held.fence();
        docker.fenced(move || Box::pin(fence().map_err(Into::into)))
    }

    pub async fn release(self) -> Result<(), StateFailure> { self.held.release().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn advanced(part: Snapshot, address: &Address, review: Option<Fingerprint>) -> Snapshot { Snapshot { changed_by: review.into_iter().map(|review| (address.clone(), review)).collect(), ..part } }

fn replace(state: &mut Draft<'_, Address, Snapshot>, address: Address, next: Option<Snapshot>) -> Result<(), StateFailure> {
    let standing = |part: &Snapshot| part.records.get(&address).filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]))?.current.as_ref().map(revision);
    let replaced = state.get(&address).and_then(standing).filter(|held| next.as_ref().and_then(standing) != Some(*held));
    replaced.map_or(Ok(()), |revision| state.release(revision, BTreeSet::from([address.clone()])))?;
    state.set(address, next)
}

const fn revision(request: &Request<Address>) -> Revision { Revision { at: request.at, id: request.id } }

// --- [SNAPSHOTS]

fn workload_renames(held: &zirbana_state::Snapshot<Address, Snapshot>) -> Option<&WorkloadRenames> { held.get(&super::environment_address())?.workload_renames.as_ref() }

fn projected(held: &zirbana_state::Snapshot<Address, Snapshot>, change: Option<&Relocation>) -> Snapshot {
    let pending = workload_renames(held).map(|pending| &pending.renames);
    let journal = pending.into_iter().chain(change.and_then(|change| change.journal.as_ref())).cloned().collect();
    let moving = change.map_or_default(|change| change.moving.clone());
    Snapshot { moving, journal, ..Snapshot::from(change.map_or(held, |change| &change.next)) }
}

impl From<&zirbana_state::Snapshot<Address, Self>> for Snapshot {
    fn from(state: &zirbana_state::Snapshot<Address, Self>) -> Self { joined(Self::default(), state, |_| true) }
}

fn joined(beside: Snapshot, state: &zirbana_state::Snapshot<Address, Snapshot>, is_included: impl Fn(&Address) -> bool) -> Snapshot {
    let released = state.releases().flat_map(|release| &release.values).filter(|(address, _)| matches!(address.segments(), [Segment::App(_), Segment::Release]) && is_included(address));
    let released = grouped::<_, _, Vec<_>>(released.filter_map(|(address, part)| Some((address.parent()?, [Arc::clone(part)]))));
    let beside = Snapshot { released: beside.released.into_iter().chain(released).collect(), ..beside };
    state.iter().filter(|(address, _)| is_included(address)).fold(beside, |mut held, (_, part)| {
        held.join(part.clone());
        held
    })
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
