use core::error::Error;
use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, OptionFuture};
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{Document, Renames};
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Project;
use zirbana_provisioning::execution::Ledger;
use zirbana_provisioning::record::Record;
use zirbana_state::records::{Draft, Fingerprint, Revision};
use zirbana_state::{Environment, Files, Holder, Scope, StateFailure, StateKey, Store};

use super::Snapshot;
use crate::DeploymentError;
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};

// --- [VALUES] --------------------------------------------------------------------------

const ALIASES: &str = "aliases";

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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STORES]

impl ClaimStore {
    pub fn new(store: impl Store + 'static, backend: &Name, key: Option<StateKey>) -> Self { Self::over(Arc::new(store), backend, key) }

    fn over(store: Arc<dyn Store>, backend: &Name, key: Option<StateKey>) -> Self {
        Self { environments: Environment { store, root: Path::from(backend.as_ref()), key: key.map(Arc::new), .. }, renames: Arc::default() }
    }

    pub(crate) fn checkout(home: &std::path::Path, project: &str) -> Self {
        let root = Path::from(project.split_once('.').map_or(project, |(backend, _)| backend));
        let store = Arc::new(Files::new(EngineHome::User(home).path(Location::Checkout { project })));
        Self { environments: Environment { store, root, .. }, renames: Arc::default() }
    }

    pub(crate) async fn declared(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        let key = document.state.as_ref().map(|store| state_key(held, store)).transpose()?;
        Ok(Self::over(stored(document, host, held).await?, &document.backend, key).renaming(document))
    }

    pub(crate) async fn unread(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> { Ok(Self::over(stored(document, host, held).await?, &document.backend, None)) }

    #[must_use]
    pub fn renaming(self, document: &Document) -> Self {
        let named = document.environments.iter().map(|environment| (environment.id.name().clone(), document.renames(Some(environment))));
        let renames = named.chain([(literal!(Name, LOCAL), document.renames(None))]).filter(|(_, renames)| renames.iter().next().is_some());
        Self { renames: Arc::new(renames.collect()), ..self }
    }

    pub(crate) async fn environments(&self) -> Result<BTreeSet<Name>, StateFailure> { Ok(self.environments.stored().await?.iter().filter_map(|root| Name::try_new(root.filename()?).ok()).collect()) }

    pub(crate) fn environment(&self, name: &Name) -> Environment { Environment { root: self.environments.root.clone().join(name.as_ref()), ..self.environments.clone() } }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(self.inspect(environment).await?.0.unwrap_or_default()) }

    pub async fn inspect(&self, environment: &Name) -> Result<(Option<Snapshot>, Vec<Holder>), StateFailure> {
        let held = self.environment(environment).inspect().await?;
        let (state, moving) = self.renamed(environment, held.state)?;
        let snapshot = (!state.is_empty()).then(|| Snapshot { moving, ..joined(Snapshot::default(), &state, |_| true) });
        Ok((snapshot, held.claims.into_iter().map(|(holder, _)| holder).collect()))
    }

    pub async fn open(&self, environment: &Name, scope: Scope, holder: &Holder) -> Result<Claim, StateFailure> {
        self.settle_renames(environment, holder).await?;
        let named = self.environment(environment);
        let held = named.claim(scope.clone(), holder).await?;
        let beside = OptionFuture::from((scope != Scope::everything()).then(|| named.inspect::<Address, Snapshot>())).await.transpose();
        match beside {
            Ok(beside) => {
                let outside = beside.map_or_default(|beside| joined(Snapshot::default(), &beside.state, |address| !scope.covers(address)));
                Ok(Claim { environment: environment.clone(), scope, outside, held, joined: Mutex::default() })
            }
            Err(unread) => held.release().await.and(Err(unread)),
        }
    }

    // --- [RENAMES]

    fn renamed(&self, environment: &Name, held: zirbana_state::Snapshot<Address, Snapshot>) -> Result<(zirbana_state::Snapshot<Address, Snapshot>, BTreeMap<Address, Address>), StateFailure> {
        let Some(renames) = self.renames.get(environment) else { return Ok((held, BTreeMap::new())) };
        let known = held.iter().map(|(address, _)| address).chain(held.releases().flat_map(|release| &release.addresses)).collect::<BTreeSet<_>>();
        let moving = renames.iter().filter(|(former, _)| known.iter().any(|address| former.contains(address))).map(|(former, _)| (former.clone(), renames.current(former))).collect();
        let current = |address: &Address| renames.current(address);
        let state = held.renamed(current, |part| serde_path_to_error::deserialize(readdressed(serde_json::to_value(part)?, &current)).map_err(serde_path_to_error::Error::into_inner))?;
        Ok((state, moving))
    }

    async fn settle_renames(&self, environment: &Name, holder: &Holder) -> Result<(), StateFailure> {
        let named = self.environment(environment);
        if !self.renames.contains_key(environment) || self.renamed(environment, named.inspect().await?.state)?.1.is_empty() {
            return Ok(());
        }
        let claim = named.claim::<Address, Snapshot>(Scope::everything(), holder).await?;
        let moved = claim.update(|draft| {
            let (next, moving) = self.renamed(environment, zirbana_state::Snapshot::clone(draft))?;
            draft.replace(&next).map(|()| moving)
        });
        let moved = moved.await;
        claim.release().await?;
        moved?.iter().for_each(|(former, current)| tracing::info!(%environment, %former, %current, "renamed"));
        Ok(())
    }
}

// --- [CLAIMS]

impl Ledger<Address> for Claim {
    fn read(&self, address: &Address) -> Option<Record<Address>> { self.held.state().get(address)?.records.get(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>> {
        let writing = self.held.update(|state| {
            let mut part = state.get(address).cloned().unwrap_or_default();
            part.records.insert(address.clone(), record);
            state.set(address.clone(), Some(part))
        });
        Box::pin(async move { writing.await.map_err(|error: StateFailure| error.into()) })
    }
}

impl Claim {
    #[must_use]
    pub fn state(&self) -> Arc<Snapshot> { self.joined(&self.held.state()) }

    fn joined(&self, held: &zirbana_state::Snapshot<Address, Snapshot>) -> Arc<Snapshot> {
        let mut current = self.joined.lock().unwrap_or_else(PoisonError::into_inner);
        let known = current.as_ref().filter(|(version, _)| *version == held.version()).map(|(_, state)| Arc::clone(state));
        known.unwrap_or_else(|| Arc::clone(&current.insert((held.version(), Arc::new(joined(self.outside.clone(), held, |_| true)))).1))
    }

    pub(crate) fn writes(&self, address: &impl Display) -> bool { self.scope.writes(address) }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.held
            .update(|state| {
                let mut draft = Snapshot::clone(&self.joined(state));
                let output = change(&mut draft)?;
                self.keep(draft, state)?;
                Ok(output)
            })
            .await
    }

    fn keep(&self, draft: Snapshot, state: &mut Draft<'_, Address, Snapshot>) -> Result<(), StateFailure> {
        let (parts, held, mut others) = (draft.split(), zirbana_state::Snapshot::clone(state), self.outside.clone().split());
        held.iter().filter(|(address, _)| !parts.contains_key(address)).try_for_each(|(address, _)| state.set(address.clone(), None))?;
        parts.into_iter().try_for_each(|(address, part)| {
            if self.scope.covers(&address) {
                return state.set(address, Some(part));
            }
            let known = serde_json::to_vec(&others.remove(&address).unwrap_or_default())?;
            (serde_json::to_vec(&part)? == known).ok_or_else(|| StateFailure::conflict(&address, "is outside the claimed addresses"))
        })
    }

    pub(crate) async fn record<T>(&self, address: &Address, change: impl FnOnce(&mut Record<Address>) -> T) -> Result<T, StateFailure> {
        self.update(|state| Ok(change(state.records.entry(address.clone()).or_default()))).await
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }

    pub async fn require_basis(&self, expected: Fingerprint) -> Result<(), StateFailure> {
        self.require_current().await?;
        (self.state().basis()? == expected).ok_or_else(|| self.changed(&super::environment()))
    }

    pub(crate) async fn require_parts(&self, expected: &BTreeMap<Address, Fingerprint>) -> Result<(), StateFailure> {
        self.require_current().await?;
        let current = self.state().parts(&self.scope)?;
        let changed = current.keys().chain(expected.keys()).find(|part| current.get(*part) != expected.get(*part));
        changed.map_or(Ok(()), |part| Err(self.changed(part)))
    }

    fn changed(&self, address: &Address) -> StateFailure { StateFailure::Changed { environment: self.environment.to_string(), address: address.to_string() } }

    pub(crate) async fn retain(&self) -> Result<(), StateFailure> {
        self.held
            .update(|state| {
                let standing = state.iter().filter_map(|(address, part)| {
                    let request = part.records.get(address)?.standing.as_ref().filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]) && self.writes(address))?;
                    Some((Revision { at: request.at, id: request.id }, BTreeSet::from([address.parent()?])))
                });
                standing.collect::<Vec<_>>().into_iter().try_for_each(|(revision, app)| state.release(revision, app))
            })
            .await
    }

    pub async fn release(self) -> Result<(), StateFailure> { self.held.release().await }
}

fn joined(beside: Snapshot, state: &zirbana_state::Snapshot<Address, Snapshot>, is_included: impl Fn(&Address) -> bool) -> Snapshot {
    let requests = state.releases().flat_map(|release| {
        release.addresses.iter().filter(|app| is_included(app)).filter_map(|app| Some((app.clone(), [release.values.get(&app.child(Segment::Release))?.records.values().next()?.standing.clone()?])))
    });
    let released = beside.released.into_iter().chain(grouped(requests)).collect();
    state.iter().filter(|(address, _)| is_included(address)).fold(Snapshot { released, ..beside }, |mut held, (_, part)| {
        held.join(part.clone());
        held
    })
}

fn readdressed(value: Value, current: &impl Fn(&Address) -> Address) -> Value {
    let moved = |text: String| text.parse::<Address>().ok().map(|address| (current(&address), address)).filter(|(next, address)| next != address).map_or(text, |(next, _)| next.to_string());
    match value {
        Value::String(text) => Value::String(moved(text)),
        Value::Array(items) => items.into_iter().map(|item| readdressed(item, current)).collect(),
        Value::Object(fields) => fields.into_iter().map(|(field, held)| (moved(field.clone()), if field == ALIASES { held } else { readdressed(held, current) })).collect(),
        value => value,
    }
}

// --- [ACCESS]

async fn stored(document: &Document, host: &Host, held: &Secrets) -> Result<Arc<dyn Store>, DeploymentError> {
    let Some(store) = &document.state else { return Ok(Arc::new(Files::new(EngineHome::User(&host.home).path(Location::Directory(Directory::Store))))) };
    let secret = Secret::from(store);
    let credentials = secret.variables().chain(secret.ancillary_variables()).filter_map(|name| Some((name.to_string(), named(held, &name)?))).collect();
    let opened = Accounts::new(&credentials, true).open(store).await?;
    opened.state.ok_or_else(|| StateFailure::Unconditional { store: store.to_string() }.into())
}

pub(crate) fn state_key(held: &Secrets, reads: impl Display) -> Result<StateKey, DeploymentError> {
    let missing = || AccountError::MissingCredential { target: reads.to_string(), credential: Secret::Named(literal!(VariableName, ROOT_KEY)) };
    let unusable = |source: StateFailure| AccountError::Unusable { target: format!("`{ROOT_KEY}`, which holds an identity `age-keygen -pq` printed,"), source: source.into() };
    Ok(named(held, ROOT_KEY).ok_or_else(missing)?.expose_secret().parse::<StateKey>().map_err(unusable)?)
}

fn named(held: &Secrets, name: &str) -> Option<SecretString> {
    let stated = |value: &SecretString| !value.expose_secret().trim().is_empty();
    held.names.get(name).cloned().filter(stated).or_else(|| env::var(name).ok().map(SecretString::from).filter(stated))
}

pub(crate) async fn local(host: &Host, project: &Project, document: &Document) -> Result<Snapshot, StateFailure> {
    ClaimStore::checkout(&host.home, &project.name).renaming(document).read(&literal!(Name, LOCAL)).await
}
