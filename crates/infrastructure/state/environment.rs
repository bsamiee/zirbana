use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac_sha256::{HMAC, Hash};
use jiff::Timestamp;
use oci_spec::image::{Digest, Sha256Digest};
use rand::TryRng;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as, skip_serializing_none};
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};

use crate::bucket::{Lock, StateKey, Store};
use crate::errors::{StateFailure, StateLocation, released};
use crate::file::{FileLock, archived, decode, encode, files, observed_holder, read_record};
use crate::journal::{Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::record::{Exposed, Record};
use crate::unit::{Holder, Revision, Scope};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: String,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allocation {
    pub request: String,
    #[serialize_always]
    pub id: Option<String>,
    pub action: Option<NonZero<u64>>,
    pub immutable_id: Option<String>,
    pub scope: Option<serde_json::Value>,
    pub operation: Option<OperationId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(transparent)]
#[display("{}", hex::encode(_0))]
pub struct StateBasis([u8; 32]);

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Snapshot {
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub servers: BTreeMap<Name, Allocation>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, _>")]
    pub hosts: BTreeMap<Name, String>,
    #[serde_as(as = "MapPreventDuplicates<DisplayFromStr, DisplayFromStr>")]
    pub volumes: BTreeMap<Name, Name>,
    pub record: Record,
    pending: Option<DeploymentIdentity>,
    applied: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Journal::is_empty")]
    journal: Journal,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<Uuid>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    history: Vec<Revision>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    release_key: Option<SecretString>,
}

impl Snapshot {
    #[must_use]
    pub const fn journal(&self) -> &Journal { &self.journal }

    pub const fn journal_mut(&mut self) -> &mut Journal { &mut self.journal }

    pub fn basis(&self) -> Result<StateBasis, StateFailure> { Ok(StateBasis(Hash::hash(encode(self)?.expose_secret()))) }

    pub fn release_fingerprint(&mut self, public: &impl Serialize, secret_context: &impl Serialize) -> Result<String, StateFailure> {
        self.signed(&serde_json::to_vec(&(public, secret_context))?.into())
    }

    pub fn release_guard(&mut self, public: &impl Serialize) -> Result<Digest, StateFailure> {
        let inputs = serde_json::to_vec(&(public, (&self.record, &self.volumes, &self.hosts, &self.servers)))?;
        Ok(self.signed(&inputs.into())?.parse::<Sha256Digest>().map_err(io::Error::other)?.into())
    }

    fn signed(&mut self, inputs: &SecretSlice<u8>) -> Result<String, StateFailure> {
        let key = match &mut self.release_key {
            Some(key) => key,
            unset => {
                let mut bytes = [0; 32];
                SysRng.try_fill_bytes(&mut bytes).map_err(io::Error::other)?;
                unset.insert(hex::encode(bytes).into())
            }
        };
        Ok(hex::encode(HMAC::mac(inputs.expose_secret(), key.expose_secret())))
    }

    #[must_use]
    pub const fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.as_ref() }

    #[must_use]
    pub const fn applied(&self) -> Option<&DeploymentIdentity> { self.applied.as_ref() }

    pub fn releases(&self) -> impl Iterator<Item = &DeploymentIdentity> { self.pending.iter().chain(&self.applied) }

    pub fn abandon_release(&mut self) { self.pending = None; }

    pub fn begin_release(&mut self, identity: DeploymentIdentity, action: OperationAction, receipt: Option<NativeReceipt>, at: Timestamp) -> Result<OperationId, StateFailure> {
        let revision = identity.revision;
        let reused = self.releases().any(|held| held.revision.id == revision.id && held != &identity);
        (!reused && matches!(action, OperationAction::Apply | OperationAction::Rollback)).ok_or(StateFailure::PendingRelease { revision })?;
        let recorded = self.applied.as_ref() != Some(&identity) && self.history.iter().any(|prior| prior.id == revision.id);
        (!recorded).ok_or(StateFailure::Recorded { revision })?;
        let id = OperationId { revision, target: OperationTarget::Release, action };
        self.journal.begin(&id, at, None, receipt)?;
        self.pending = Some(identity);
        Ok(id)
    }

    pub fn commit_release(&mut self, id: &OperationId, digest: Digest, at: Timestamp) -> Result<DeploymentIdentity, StateFailure> {
        let identity = self.releases().next().filter(|current| current.revision == id.revision).cloned().ok_or(StateFailure::PendingRelease { revision: id.revision })?;
        self.journal.complete(id, NativeReceipt::ReleaseGuard { digest }, at)?;
        self.pending = None;
        self.applied = Some(identity.clone());
        Ok(identity)
    }

    fn unarchived(&self) -> Option<Revision> { self.applied.as_ref().map(|applied| applied.revision).filter(|revision| !self.history.contains(revision)) }

    fn revisions(&self) -> impl Iterator<Item = Revision> { self.unarchived().into_iter().chain(self.history.iter().rev().copied()) }

    fn at_revision(self, at: impl FnOnce() -> StateLocation, revision: Revision) -> Result<Self, StateFailure> {
        let named = self.applied.as_ref().is_some_and(|applied| applied.revision == revision);
        named.then_some(self).ok_or_else(|| StateFailure::HistoryIdentity { at: at(), revision })
    }
}

// --- [STORE] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum ClaimStore {
    File { store: PathBuf, backend: Name },
    Bucket { store: Store, root: Arc<StateKey> },
}

#[derive(Debug)]
pub struct Inspection {
    pub state: Option<Snapshot>,
    pub revisions: Vec<Revision>,
    pub holder: Option<Holder>,
}

impl ClaimStore {
    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> {
        match self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                read_record(&file).await
            }
            Self::Bucket { store, root } => {
                let unit = Scope::Environment(environment.clone());
                let bytes = store.read(&unit, root).await?;
                decode(|| store.location(&unit), bytes)
            }
        }
        .map(Option::unwrap_or_default)
    }

    pub async fn inspect(&self, environment: &Name) -> Result<Inspection, StateFailure> {
        match self {
            Self::File { store, backend } => {
                let [file, lock] = paths(store, backend, environment);
                let holder = observed_holder(lock).await?;
                let state: Option<Snapshot> = read_record(&file).await?;
                let revisions = state.iter().flat_map(Snapshot::revisions).collect();
                Ok(Inspection { state, revisions, holder })
            }
            Self::Bucket { store, root } => {
                let unit = Scope::Environment(environment.clone());
                let (bytes, revisions, holder) = store.inspect(&unit, root).await?;
                let state = decode(|| store.location(&unit), bytes)?;
                Ok(Inspection { state, revisions, holder })
            }
        }
    }

    pub async fn revision(&self, environment: &Name, revision: Revision) -> Result<Option<Snapshot>, StateFailure> {
        match self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                match read_record::<Snapshot>(&file).await? {
                    Some(state) if state.history.contains(&revision) => {
                        let file = archived(&file, revision);
                        let at = || StateLocation::File(file.clone());
                        read_record::<Snapshot>(&file).await?.ok_or_else(|| StateFailure::MissingRevision { at: at(), revision })?.at_revision(at, revision).map(Some)
                    }
                    state => Ok(state.filter(|state| state.unarchived() == Some(revision))),
                }
            }
            Self::Bucket { store, root } => {
                let unit = Scope::Environment(environment.clone());
                let bytes = store.revision(&unit, revision, root).await?;
                let at = || store.history_location(&unit, revision);
                decode::<Snapshot>(at, bytes)?.map(|state| state.at_revision(at, revision)).transpose()
            }
        }
    }

    pub async fn open(&self, environment: &Name, holder: &Holder) -> Result<Claim<'_>, StateFailure> {
        let mut held = match self {
            Self::File { store, backend } => Held::File(FileLock::acquire(paths(store, backend, environment), Some(holder)).await?),
            Self::Bucket { store, root } => Held::Bucket { lock: Box::new(store.lock(Scope::Environment(environment.clone()), holder).await?), root },
        };
        let opened = async {
            match &mut held {
                Held::File(_) => (),
                Held::Bucket { lock, .. } => lock.resume().await?,
            }
            held.read().await
        }
        .await;
        match opened {
            Ok(state) => Ok(Claim { held, state, writing: None }),
            Err(source) => released(Err(source), held.release().await, StateFailure::unreleased),
        }
    }
}

fn paths(store: &Path, backend: &Name, environment: &Name) -> [PathBuf; 2] { files(&store.join(format!("{backend}/{}", Kind::Environment)), environment) }

// --- [CLAIM] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Claim<'store> {
    held: Held<'store>,
    state: Snapshot,
    writing: Option<StateBasis>,
}

#[derive(Debug)]
enum Held<'store> {
    File(FileLock),
    Bucket { lock: Box<Lock<'store>>, root: &'store StateKey },
}

impl Held<'_> {
    async fn read(&mut self) -> Result<Snapshot, StateFailure> {
        match self {
            Self::File(lock) => lock.read().await,
            Self::Bucket { lock, root } => {
                lock.refresh().await?;
                decode(|| lock.location(), lock.state(root)?)
            }
        }
        .map(Option::unwrap_or_default)
    }

    async fn current(&mut self) -> Result<(), StateFailure> {
        match self {
            Self::File(_) => Ok(()),
            Self::Bucket { lock, .. } => lock.current().await,
        }
    }

    async fn release(&mut self) -> Result<(), StateFailure> {
        match self {
            Self::File(lock) => lock.release().await,
            Self::Bucket { lock, .. } => lock.release().await,
        }
    }
}

impl Claim<'_> {
    #[must_use]
    pub const fn state(&self) -> &Snapshot { &self.state }

    pub async fn reconcile(&mut self) -> Result<StateBasis, StateFailure> {
        let expected = self.state.basis()?;
        match (&self.held, self.writing) {
            (Held::Bucket { .. }, None) => Ok(expected),
            (_, attempted) => {
                let state = self.held.read().await?;
                let actual = state.basis()?;
                (actual == expected || Some(actual) == attempted).ok_or(StateFailure::Stale { expected, actual })?;
                (self.state, self.writing) = (state, None);
                Ok(actual)
            }
        }
    }

    pub async fn require_basis(&mut self, expected: StateBasis) -> Result<(), StateFailure> {
        let actual = self.reconcile().await?;
        (actual == expected).ok_or(StateFailure::Stale { expected, actual })?;
        self.held.current().await
    }

    pub async fn require_current(&mut self) -> Result<(), StateFailure> {
        self.reconcile().await?;
        self.held.current().await
    }

    pub async fn update<T, E>(&mut self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let confirmed = self.reconcile().await?;
        let mut draft = self.state.clone();
        let output = change(&mut draft)?;
        match draft.basis()? {
            basis if basis == confirmed => self.held.current().await?,
            _ => Box::pin(self.publish(draft)).await?,
        }
        Ok(output)
    }

    async fn publish(&mut self, mut draft: Snapshot) -> Result<(), StateFailure> {
        let applied = draft.applied.as_ref().filter(|&applied| self.state.applied.as_ref() != Some(applied)).map(|applied| applied.revision);
        applied.map(|revision| self.state.revisions().all(|prior| prior.id != revision.id).ok_or(StateFailure::Recorded { revision })).transpose()?;
        let archives = match self.held {
            Held::File(_) => [self.state.unarchived(), applied],
            Held::Bucket { .. } => [None, None],
        };
        draft.history = self.state.history.iter().copied().chain(archives.into_iter().flatten()).collect();
        draft.generation = Some(Uuid::new_v4());
        let bytes = encode(&draft)?;
        let state: Snapshot = read(bytes.expose_secret()).map_err(serde_path_to_error::Error::into_inner)?;
        self.writing = Some(state.basis()?);
        match &mut self.held {
            Held::File(lock) => lock.replace(bytes, archives).await?,
            Held::Bucket { lock, root } => lock.save(root, bytes.expose_secret(), applied).await?,
        }
        (self.state, self.writing) = (state, None);
        Ok(())
    }

    pub async fn begin_release(&mut self, identity: DeploymentIdentity, action: OperationAction, receipt: Option<NativeReceipt>, at: Timestamp) -> Result<OperationId, StateFailure> {
        self.update(|draft| draft.begin_release(identity, action, receipt, at)).await
    }

    pub async fn intend(&mut self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>) -> Result<Uuid, StateFailure> {
        self.update(|draft| draft.journal.intend(id, at, machine)).await
    }

    pub async fn dispatch(&mut self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>, receipt: NativeReceipt) -> Result<Uuid, StateFailure> {
        self.update(|draft| draft.journal.begin(id, at, machine, Some(receipt))).await
    }

    pub async fn receive(&mut self, id: &OperationId, receipt: NativeReceipt) -> Result<(), StateFailure> { self.update(|draft| draft.journal.receive(id, receipt)).await }

    pub async fn finish(&mut self, id: &OperationId, outcome: OperationOutcome, at: Timestamp) -> Result<(), StateFailure> { self.update(|draft| draft.journal.finish(id, outcome, at)).await }

    pub async fn complete(&mut self, id: &OperationId, receipt: NativeReceipt, at: Timestamp) -> Result<(), StateFailure> { self.update(|draft| draft.journal.complete(id, receipt, at)).await }

    pub async fn rekey(&mut self) -> Result<(), StateFailure> {
        match &mut self.held {
            Held::File(_) => Ok(()),
            Held::Bucket { lock, root } => lock.rekey(root).await,
        }
    }

    pub async fn release(mut self) -> Result<(), StateFailure> { self.held.release().await }

    pub async fn release_after<T, E>(self, outcome: Result<T, E>, combine: impl FnOnce(E, StateFailure) -> E) -> Result<T, E>
    where E: From<StateFailure> {
        released(outcome, self.release().await, combine)
    }
}
