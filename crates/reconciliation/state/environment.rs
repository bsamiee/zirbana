use core::num::NonZero;
use core::fmt;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::{HMAC, Hash};
use jiff::Timestamp;
use rand::TryRng;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretBox, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as};
use uuid::Uuid;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::Name;
use crate::address::StateUnit;

use crate::bucket::{Holder, Lock, ObjectKind, Revision, StateKey, Store};
use crate::error::{StateError, StateLocation, decoded};
use crate::file::{FileLock, files, read_record};
use crate::journal::{Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::record::{Exposed, Record};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allocation {
    pub request: String,
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<NonZero<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immutable_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<OperationId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(transparent)]
#[display("{}", hex::encode(_0))]
pub struct StateBasis([u8; 32]);

impl StateBasis {
    fn of(bytes: &[u8]) -> Self { Self(Hash::hash(bytes)) }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EnvironmentState {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub servers: BTreeMap<Name, Allocation>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub hosts: BTreeMap<Name, String>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, DisplayFromStr>")]
    pub volumes: BTreeMap<Name, Name>,
    pub record: Record,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Journal::is_empty")]
    journal: Journal,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<Uuid>,
    #[serde(skip)]
    claim: Option<Uuid>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    history: Vec<Revision>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    release_key: Option<SecretString>,
}

impl EnvironmentState {
    #[must_use]
    pub const fn journal(&self) -> &Journal { &self.journal }

    pub fn basis(&self) -> Result<StateBasis, StateError> { Ok(StateBasis::of(&self.encode()?)) }

    pub fn release_fingerprint(&mut self, public: &impl Serialize, secret_context: &impl Serialize) -> Result<String, StateError> {
        let inputs = SecretBox::new(serde_json::to_vec(&(public, secret_context)).map_err(io::Error::from)?.into_boxed_slice());
        let signed = |key: &SecretString| hex::encode(HMAC::mac(inputs.expose_secret(), key.expose_secret().as_bytes()));
        match &self.release_key {
            Some(key) => Ok(signed(key)),
            None => {
                let mut bytes = [0; 32];
                SysRng.try_fill_bytes(&mut bytes).map_err(io::Error::other)?;
                let key = SecretString::from(hex::encode(bytes));
                let fingerprint = signed(&key);
                self.release_key = Some(key);
                Ok(fingerprint)
            }
        }
    }

    fn at_revision(self, at: StateLocation, revision: Revision) -> Result<Self, StateError> {
        match self.applied.as_ref() {
            Some(identity) if identity.revision == revision => Ok(self),
            _ if self.generation.is_none() => Ok(self),
            _ => Err(StateError::HistoryIdentity { at, revision }),
        }
    }

    fn encode(&self) -> Result<Vec<u8>, StateError> { serde_json::to_vec_pretty(self).map_err(|source| io::Error::from(source).into()) }
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub enum EnvironmentStore<'store> {
    File { store: &'store Path, backend: &'store Name },
    Bucket { store: &'store Store, root: &'store StateKey },
}

#[derive(Debug)]
pub struct EnvironmentObservation {
    pub state: Option<EnvironmentState>,
    pub revisions: Vec<Revision>,
    pub holder: Option<Holder>,
}

#[must_use]
pub struct EnvironmentLock<'store> {
    held: Held<'store>,
    claim: Uuid,
    basis: StateBasis,
    generation: Option<Uuid>,
    writing: Option<StateBasis>,
}

enum Held<'store> {
    File(FileLock),
    Bucket { lock: Box<Lock<'store>>, root: &'store StateKey },
}

impl fmt::Debug for EnvironmentStore<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { store, backend } => f.debug_struct("File").field("store", store).field("backend", backend).finish(),
            Self::Bucket { store, root: _ } => f.debug_struct("Bucket").field("store", store).finish_non_exhaustive(),
        }
    }
}

impl fmt::Debug for EnvironmentLock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct(stringify!(EnvironmentLock)).finish_non_exhaustive() }
}

impl<'store> EnvironmentStore<'store> {
    pub async fn read(&self, environment: &Name) -> Result<EnvironmentState, StateError> {
        match *self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                Ok(read_record(file).await?.unwrap_or_default())
            }
            Self::Bucket { store, root } => {
                let unit = StateUnit::Environment(environment.clone());
                Ok(decoded(|| store.location(&unit), store.open(&unit, ObjectKind::State, root).await?.as_deref())?.unwrap_or_default())
            }
        }
    }

    pub async fn inspect(&self, environment: &Name) -> Result<EnvironmentObservation, StateError> {
        match *self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                let state: Option<EnvironmentState> = read_record(file).await?;
                let revisions = state.iter().flat_map(file_revisions).collect();
                Ok(EnvironmentObservation { state, revisions, holder: None })
            }
            Self::Bucket { store, root } => {
                let unit = StateUnit::Environment(environment.clone());
                let (bytes, revisions, holder) = store.inspect_record(&unit, root).await?;
                let state = decoded(|| store.location(&unit), bytes.as_deref())?;
                Ok(EnvironmentObservation { state, revisions, holder })
            }
        }
    }

    pub async fn revision(&self, environment: &Name, revision: Revision) -> Result<Option<EnvironmentState>, StateError> {
        match *self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                let state: Option<EnvironmentState> = read_record(file.clone()).await?;
                match state {
                    Some(state) if state.history.contains(&revision) => {
                        let archived = FileLock::revision(&file, revision);
                        let archived_state: EnvironmentState =
                            read_record(archived.clone()).await?.ok_or_else(|| StateError::MissingRevision { at: StateLocation::File(archived.clone()), revision })?;
                        archived_state.at_revision(StateLocation::File(archived), revision).map(Some)
                    }
                    Some(state) if state.applied.as_ref().is_some_and(|applied| applied.revision == revision) => Ok(Some(state)),
                    Some(_) | None => Ok(None),
                }
            }
            Self::Bucket { store, root } => {
                let unit = StateUnit::Environment(environment.clone());
                let bytes = store.open(&unit, ObjectKind::History(revision), root).await?;
                let at = || store.location(&unit);
                decoded::<EnvironmentState>(at, bytes.as_deref())?.map(|state| state.at_revision(at(), revision)).transpose()
            }
        }
    }

    pub async fn open(&self, environment: &Name, holder: &Holder) -> Result<(EnvironmentState, EnvironmentLock<'store>), StateError> {
        match *self {
            Self::File { store, backend } => {
                let (lock, state): (_, Option<EnvironmentState>) = FileLock::load(paths(store, backend, environment)).await?;
                EnvironmentLock::open(Held::File(lock), state.unwrap_or_default())
            }
            Self::Bucket { store, root } => {
                let unit = StateUnit::Environment(environment.clone());
                let mut lock = store.lock(unit.clone(), holder).await?;
                let opened = async {
                    lock.resume().await?;
                    let saved = lock.state(root)?;
                    let state: EnvironmentState = decoded(|| store.location(&unit), saved.as_deref())?.unwrap_or_default();
                    let basis = state.basis()?;
                    Ok((state, basis))
                }
                .await;
                match opened {
                    Ok((state, basis)) => {
                        Ok(EnvironmentLock::bind(Held::Bucket { lock: Box::new(lock), root }, state, basis))
                    }
                    Err(source) => match lock.release().await {
                        Ok(()) => Err(source),
                        Err(release) => Err(StateError::Unreleased { source: Box::new(source), release: Box::new(release) }),
                    },
                }
            }
        }
    }
}

impl<'store> EnvironmentLock<'store> {
    fn open(held: Held<'store>, state: EnvironmentState) -> Result<(EnvironmentState, Self), StateError> {
        let basis = state.basis()?;
        Ok(Self::bind(held, state, basis))
    }

    fn bind(held: Held<'store>, mut state: EnvironmentState, basis: StateBasis) -> (EnvironmentState, Self) {
        let claim = Uuid::new_v4();
        let generation = state.generation;
        state.claim = Some(claim);
        (state, Self { held, claim, basis, generation, writing: None })
    }

    pub async fn require_basis(&mut self, expected: StateBasis) -> Result<(), StateError> {
        self.available()?;
        (self.basis == expected).ok_or(StateError::Stale { expected, actual: self.basis })?;
        self.current().await
    }

    pub async fn save(&mut self, state: &mut EnvironmentState) -> Result<(), StateError> {
        *state = self.persist(state.clone(), None).await?;
        Ok(())
    }

    pub async fn begin_release(
        &mut self,
        state: &mut EnvironmentState,
        identity: DeploymentIdentity,
        action: OperationAction,
        receipt: Option<NativeReceipt>,
        at: Timestamp,
    ) -> Result<OperationId, StateError> {
        let id = OperationId { revision: identity.revision, target: OperationTarget::Release, action };
        self.transition(state, None, |staged| {
            staged.journal.intend(&id, at, None)?;
            if let Some(receipt) = receipt {
                staged.journal.receive(&id, receipt)?;
            }
            staged.pending = Some(identity);
            Ok(id)
        })
        .await
    }

    pub async fn intend(&mut self, state: &mut EnvironmentState, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>) -> Result<Uuid, StateError> {
        self.transition(state, None, |staged| staged.journal.intend(id, at, machine)).await
    }

    pub async fn receive(&mut self, state: &mut EnvironmentState, id: &OperationId, receipt: NativeReceipt) -> Result<(), StateError> {
        self.transition(state, None, |staged| staged.journal.receive(id, receipt)).await
    }

    pub async fn finish(&mut self, state: &mut EnvironmentState, id: &OperationId, outcome: OperationOutcome, at: Timestamp) -> Result<(), StateError> {
        self.transition(state, None, |staged| staged.journal.finish(id, outcome, at)).await
    }

    pub async fn complete(&mut self, state: &mut EnvironmentState, id: &OperationId, receipt: NativeReceipt, at: Timestamp) -> Result<(), StateError> {
        self.transition(state, None, |staged| {
            staged.journal.receive(id, receipt)?;
            staged.journal.finish(id, OperationOutcome::Applied, at)
        })
        .await
    }

    async fn transition<T>(
        &mut self,
        state: &mut EnvironmentState,
        history: Option<Revision>,
        update: impl FnOnce(&mut EnvironmentState) -> Result<T, StateError>,
    ) -> Result<T, StateError> {
        let mut staged = state.clone();
        let result = update(&mut staged)?;
        *state = self.persist(staged, history).await?;
        Ok(result)
    }

    pub async fn applied(&mut self, state: &mut EnvironmentState, identity: DeploymentIdentity) -> Result<(), StateError> {
        let revision = (state.applied.as_ref() != Some(&identity)).then_some(identity.revision);
        let repeated = |revision: Revision| state.history.iter().any(|prior| prior.id == revision.id)
            || state.applied.as_ref().is_some_and(|prior| prior.revision.id == revision.id);
        match revision.filter(|revision| repeated(*revision)) {
            Some(revision) => return Err(StateError::Recorded { revision }),
            None => (),
        }
        let archived = matches!(&self.held, Held::File(_)).then_some(revision).flatten();
        self.transition(state, revision, |staged| {
            staged.pending = None;
            staged.applied = Some(identity);
            staged.history.extend(archived);
            Ok(())
        })
        .await
    }

    pub async fn release(self) -> Result<(), StateError> {
        match self.held {
            Held::File(mut held) => held.settle().await,
            Held::Bucket { mut lock, root: _ } => lock.release().await,
        }
    }

    fn available(&self) -> Result<(), StateError> {
        match self.writing {
            Some(attempted) => Err(StateError::Unsettled { attempted }),
            None => Ok(()),
        }
    }

    async fn current(&mut self) -> Result<(), StateError> {
        match &mut self.held {
            Held::File(_) => Ok(()),
            Held::Bucket { lock, .. } => lock.current().await,
        }
    }

    async fn persist(&mut self, mut state: EnvironmentState, history: Option<Revision>) -> Result<EnvironmentState, StateError> {
        self.available()?;
        (state.claim == Some(self.claim)).ok_or(StateError::ClaimScope)?;
        (self.generation == state.generation).ok_or(StateError::StaleWrite { expected: self.generation, actual: state.generation })?;
        match history.is_none() && state.basis()? == self.basis {
            true => self.current().await?,
            false => {
                state.generation = Some(Uuid::new_v4());
                let bytes = state.encode()?;
                let basis = StateBasis::of(&bytes);
                self.writing = Some(basis);
                match &mut self.held {
                    Held::File(held) => held.replace(bytes, history).await?,
                    Held::Bucket { lock, root } => lock.save(root, &bytes, history).await?,
                }
                self.generation = state.generation;
                self.basis = basis;
                self.writing = None;
            }
        }
        Ok(state)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn paths(store: &Path, backend: &Name, environment: &Name) -> [PathBuf; 2] { files(&store.join(backend.to_string()).join(Kind::Environment.to_string()), environment) }

fn file_revisions(state: &EnvironmentState) -> impl Iterator<Item = Revision> {
    let applied = state.applied.as_ref().map(|applied| applied.revision).filter(|revision| !state.history.contains(revision));
    applied.into_iter().chain(state.history.iter().rev().copied())
}
