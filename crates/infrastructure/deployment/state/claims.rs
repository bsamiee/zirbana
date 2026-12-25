use core::error::Error;
use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use futures::TryFutureExt;
use futures::future::BoxFuture;
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana::errors::{Subject, grouped};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{Document, Renames};
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Docker;
use zirbana_provisioning::execution::Ledger;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Draft, Fingerprint, Revision};
use zirbana_state::{Environment, Files, Holder, Scope, StateFailure, StateKey, Store};

use super::{Snapshot, differing};
use crate::DeploymentError;
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::requirements::unheld;
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::application::task::{Purpose, TaskRun};
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run, released};
use crate::ownership::checkout;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ClaimStore {
    environments: Environment,
    renames: Arc<BTreeMap<Name, Renames>>,
}

#[derive(Debug)]
#[must_use]
pub struct Claim {
    environment: Name,
    scope: Scope,
    outside: Snapshot,
    held: zirbana_state::Claim<Address, Snapshot>,
    joined: Mutex<Option<(u64, Arc<Snapshot>)>>,
    begun: OnceLock<Uuid>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORES]

impl ClaimStore {
    pub fn new(store: impl Store + 'static, backend: &Name, key: Option<StateKey>) -> Self { Self::over(Arc::new(store), backend, key) }

    fn over(store: Arc<dyn Store>, backend: &Name, key: Option<StateKey>) -> Self {
        Self { environments: Environment { store, root: Path::from(backend.as_ref()), key: key.map(Arc::new), .. }, renames: Arc::default() }
    }

    pub(crate) fn checkout(home: EngineHome<'_>, project: &str) -> Self {
        let root = Path::from(project.split_once('.').map_or(project, |(backend, _)| backend));
        let store = Arc::new(Files::new(home.path(Location::Checkout { project })));
        Self { environments: Environment { store, root, .. }, renames: Arc::default() }
    }

    pub(crate) fn local(document: &Document, host: &Host) -> Self { Self::checkout(EngineHome::User(&host.home), &checkout(&document.backend, &host.root).name).renaming(document) }

    pub(crate) async fn declared(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        let key = document.state.as_ref().map(|store| state_key(held, store)).transpose()?;
        Ok(Self::over(stored(document, host, held).await?, &document.backend, key).renaming(document))
    }

    pub(crate) async fn unread(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> { Ok(Self::over(stored(document, host, held).await?, &document.backend, None)) }

    #[must_use]
    pub fn renaming(self, document: &Document) -> Self {
        let named = document.environments.iter().map(|environment| (environment.id.name().clone(), document.renames(Some(environment))));
        let renames = named.chain([(literal!(Name, LOCAL), document.renames(None))]).filter(|(_, renames)| !renames.is_empty());
        Self { renames: Arc::new(renames.collect()), ..self }
    }

    pub(crate) async fn environments(&self) -> Result<BTreeSet<Name>, StateFailure> { Ok(self.environments.stored().await?.iter().filter_map(|root| Name::try_new(root.filename()?).ok()).collect()) }

    pub(crate) fn environment(&self, name: &Name) -> Environment { Environment { root: self.environments.root.clone().join(name.as_ref()), ..self.environments.clone() } }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(self.inspect(environment).await?.0.unwrap_or_default()) }

    pub async fn inspect(&self, environment: &Name) -> Result<(Option<Snapshot>, Vec<Holder>), StateFailure> {
        let held = self.environment(environment).inspect().await?;
        let moving = self.moving(environment, &held.state);
        let state = if moving.is_empty() { held.state } else { self.renamed(environment, &held.state)? };
        let snapshot = (!state.is_empty()).then(|| Snapshot { moving, ..joined(Snapshot::default(), &state, |_| true) });
        Ok((snapshot, held.claims.into_iter().map(|(holder, _)| holder).collect()))
    }

    pub async fn open(&self, environment: &Name, scope: Scope, holder: &Holder) -> Result<Claim, StateFailure> {
        let named = self.environment(environment);
        let held = loop {
            let held = named.claim::<Address, Snapshot>(scope.clone(), holder).await?;
            if self.moving(environment, held.found()).is_empty() {
                break held;
            }
            held.release().await?;
            self.rename(environment, holder).await?;
        };
        let outside = joined(Snapshot::default(), held.found(), |address| !scope.covers(address));
        Ok(Claim { environment: environment.clone(), scope, outside, held, joined: Mutex::default(), begun: OnceLock::new() })
    }

    pub(crate) async fn claimed<T>(&self, run: &Run, environment: &Name, scope: Scope, holder: &Holder, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let claim = run.bounded(async || self.open(environment, scope, holder).await.map_err(DeploymentError::from)).await?;
        let worked = Box::pin(work(&claim)).await;
        released(claim, worked).await
    }

    fn moving(&self, environment: &Name, held: &zirbana_state::Snapshot<Address, Snapshot>) -> BTreeMap<Address, Address> {
        let Some(renames) = self.renames.get(environment) else { return BTreeMap::new() };
        let known = held.iter().map(|(address, _)| address).chain(held.releases().flat_map(|release| &release.addresses)).collect::<BTreeSet<_>>();
        known.into_iter().flat_map(|address| renames.moves(address)).collect()
    }

    fn renamed(&self, environment: &Name, held: &zirbana_state::Snapshot<Address, Snapshot>) -> Result<zirbana_state::Snapshot<Address, Snapshot>, StateFailure> {
        let Some(renames) = self.renames.get(environment) else { return Ok(held.clone()) };
        held.renamed(|address| renames.current(address), |part| serde_path_to_error::deserialize(renames.rewritten(serde_json::to_value(part)?)).map_err(serde_path_to_error::Error::into_inner))
    }

    async fn rename(&self, environment: &Name, holder: &Holder) -> Result<(), StateFailure> {
        let claim = self.environment(environment).claim::<Address, Snapshot>(Scope::everything(), holder).await?;
        let moving = self.moving(environment, claim.found());
        let renaming = claim.update(|draft| {
            let next = self.renamed(environment, draft)?;
            draft.replace(&next)
        });
        let renamed = renaming.await;
        claim.release().await.and(renamed)?;
        moving.iter().for_each(|(former, current)| tracing::info!(%environment, %former, %current, "renamed"));
        Ok(())
    }
}

// --- [CLAIMS]

impl Ledger<Address> for Claim {
    fn read(&self, address: &Address) -> Option<Record<Address>> { self.held.state().get(address)?.records.get(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move {
            let written = if record.removed().is_some() {
                let vacating = self.update(|state| {
                    state.vacate(address, record);
                    Ok(())
                });
                vacating.await
            } else {
                self.record(address, |held| *held = record).await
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

    pub(crate) fn writes(&self, address: &impl Display) -> bool { self.scope.writes(address) }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.held
            .update(|state| {
                let base = self.joined(state);
                let mut draft = Snapshot::clone(&base);
                let output = change(&mut draft)?;
                let changed = draft.changed(&base);
                let mut parts = draft.split(|address| changed.contains(address));
                changed.into_iter().try_for_each(|address| {
                    self.writes(&address).ok_or_else(|| StateFailure::conflict(&address, "is outside the claimed addresses"))?;
                    let part = parts.remove(&address);
                    replace(state, address, part)
                })?;
                let kept = draft.released().map(|(_, request)| request.id).collect::<BTreeSet<_>>();
                base.released().filter(|(_, request)| !kept.contains(&request.id)).try_for_each(|(_, request)| state.forget(revision(request)))?;
                Ok(output)
            })
            .await
    }

    pub(crate) async fn record<T>(&self, address: &Address, change: impl FnOnce(&mut Record<Address>) -> T) -> Result<T, StateFailure> {
        self.held
            .update(|state| {
                let mut part = state.get(address).cloned().unwrap_or_default();
                let held = part.records.entry(address.clone()).or_default();
                let output = change(held);
                let run = TaskRun::latest(held);
                part.last_runs.extend(run.filter(|run| matches!(run.purpose, Purpose::Release { .. })).map(|run| (address.clone(), run)));
                replace(state, address.clone(), Some(part))?;
                Ok(output)
            })
            .await
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }

    pub(crate) const fn id(&self) -> Uuid { self.held.id() }

    pub(crate) fn begin(&self, release: Uuid) { _ = self.begun.set(release); }

    pub(crate) fn begun(&self) -> Option<Uuid> { self.begun.get().copied() }

    pub(crate) async fn admit(&self) -> Result<(), StateFailure> { self.held.fence()().await }

    pub(crate) fn fenced(&self, docker: Docker) -> Docker {
        let fence = self.held.fence();
        docker.fenced(move || Box::pin(fence().map_err(Into::into)))
    }

    pub(crate) async fn require_basis(&self, whole: Option<Fingerprint>, parts: &BTreeMap<Address, Fingerprint>) -> Result<(), StateFailure> {
        self.require_current().await?;
        let (state, environment) = (self.state(), super::environment());
        let (basis, current) = (whole.map(|_| state.basis()).transpose()?, state.parts(&self.scope)?);
        let changed = (basis != whole).then_some(&environment).or_else(|| differing(&current, parts, PartialEq::eq).next());
        changed.map_or(Ok(()), |part| Err(self.changed(part)))
    }

    fn changed(&self, address: &Address) -> StateFailure { StateFailure::Changed { environment: self.environment.to_string(), address: address.to_string() } }

    pub async fn release(self) -> Result<(), StateFailure> { self.held.release().await }
}

fn replace(state: &mut Draft<'_, Address, Snapshot>, address: Address, next: Option<Snapshot>) -> Result<(), StateFailure> {
    let standing = |part: &Snapshot| part.records.get(&address).filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]))?.standing.as_ref().map(revision);
    let replaced = state.get(&address).and_then(standing).filter(|held| next.as_ref().and_then(standing) != Some(*held));
    replaced.map_or(Ok(()), |revision| state.release(revision, BTreeSet::from([address.clone()])))?;
    state.set(address, next)
}

const fn revision(request: &Request<Address>) -> Revision { Revision { at: request.at, id: request.id } }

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

async fn stored(document: &Document, host: &Host, held: &Secrets) -> Result<Arc<dyn Store>, DeploymentError> {
    let Some(store) = &document.state else { return Ok(Arc::new(Files::new(EngineHome::User(&host.home).path(Location::Directory(Directory::Store))))) };
    let secret = Secret::from(store);
    let is_held = unheld([(secret.clone(), Subject::Backend)], |name| held.names.contains_key(name), false).is_ok();
    let value = |name: &str| if is_held { held.names.get(name).cloned() } else { named(held, name) };
    let credentials = secret.variables().filter_map(|name| Some((name.to_string(), value(&name)?))).collect();
    let opened = Accounts::new(&credentials, true).open(store).await?;
    opened.state.ok_or_else(|| StateFailure::Unconditional { store: store.to_string() }.into())
}

pub(crate) fn state_key(held: &Secrets, reads: impl Display) -> Result<StateKey, DeploymentError> {
    let missing = || AccountError::MissingCredential { target: reads.to_string(), credential: Secret::Named(literal!(VariableName, ROOT_KEY)) };
    let unusable = |source: StateFailure| AccountError::Unusable { target: format!("`{ROOT_KEY}`, which holds an identity `age-keygen -pq` printed,"), source: source.into() };
    Ok(named(held, ROOT_KEY).ok_or_else(missing)?.expose_secret().parse::<StateKey>().map_err(unusable)?)
}

fn named(held: &Secrets, name: &str) -> Option<SecretString> { held.names.get(name).cloned().or_else(|| env::var(name).ok().filter(|value| !value.trim().is_empty()).map(SecretString::from)) }
