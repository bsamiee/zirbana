use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac_sha256::{HMAC, Hash};
use jiff::Timestamp;
use oci_spec::image::{Digest, Sha256Digest};
use rand::TryRng;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use semver::Version;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_with::base64::Base64;
use serde_with::{SerializeAs, serde_as};
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};

use crate::bucket::{Lock, Store};
use crate::encryption::StateKey;
use crate::errors::{StateFailure, StateLocation, released};
use crate::file::{FileLock, archived, decode, encode, files, observed_holder, read_state};
use crate::journal::{Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

// --- [VALUES] --------------------------------------------------------------------------

const UNMATCHED: &str = "requires a matching pending deployment";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("since {started} by {user} on {host}, running `{command}` on engine {engine}")]
pub struct Holder {
    pub user: String,
    pub host: String,
    pub engine: Version,
    pub command: String,
    pub started: Timestamp,
}

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(transparent)]
#[display("{}", hex::encode(_0))]
pub struct StateBasis(#[serde_as(as = "Base64")] [u8; 32]);

fn canonical(value: &impl Serialize) -> Result<SecretSlice<u8>, StateFailure> {
    let mut contents = serde_json::to_value(value).map_err(io::Error::from)?;
    contents.sort_all_objects();
    Ok(serde_json::to_vec(&contents).map_err(io::Error::from)?.into())
}

pub fn digest(value: &impl Serialize) -> Result<Digest, StateFailure> {
    let bytes = Hash::hash(canonical(value)?.expose_secret());
    Ok(hex::encode(bytes).parse::<Sha256Digest>().map_err(io::Error::other)?.into())
}

#[derive(Debug)]
pub struct Exposed;

impl SerializeAs<SecretString> for Exposed {
    fn serialize_as<S>(source: &SecretString, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_str(source.expose_secret())
    }
}

#[serde_as]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Snapshot<Contents> {
    pub contents: Contents,
    pending: Option<DeploymentIdentity>,
    applied: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Journal::is_empty")]
    journal: Journal,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution: Option<Digest>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    history: Vec<Revision>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    release_key: Option<SecretString>,
}

impl<Contents: Serialize> Snapshot<Contents> {
    #[must_use]
    pub const fn journal(&self) -> &Journal { &self.journal }

    pub const fn journal_mut(&mut self) -> &mut Journal { &mut self.journal }

    pub fn basis(&self) -> Result<StateBasis, StateFailure> { Ok(StateBasis(Hash::hash(canonical(self)?.expose_secret()))) }

    #[must_use]
    pub const fn execution(&self) -> Option<&Digest> { self.execution.as_ref() }

    pub fn release_fingerprint(&mut self, public: &impl Serialize, secret_context: &impl Serialize) -> Result<String, StateFailure> { self.signed(&canonical(&(public, secret_context))?) }

    pub fn release_guard(&mut self, inputs: &SecretSlice<u8>) -> Result<Digest, StateFailure> { Ok(self.signed(inputs)?.parse::<Sha256Digest>().map_err(io::Error::other)?.into()) }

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

    pub fn abandon_release(&mut self, at: Timestamp) {
        self.pending = None;
        self.journal.replace_releases(None, at);
    }

    pub fn begin_release(&mut self, identity: DeploymentIdentity, action: OperationAction, receipt: Option<NativeReceipt>, at: Timestamp) -> Result<OperationId, StateFailure> {
        let revision = identity.revision;
        let id = OperationId { revision, target: OperationTarget::Release, action };
        let previous = self.journal.for_revision(revision).find(|(prior, _)| prior.target == OperationTarget::Release);
        let reused = self.releases().any(|held| held.revision.id == revision.id && held != &identity);
        let replay = previous.is_none_or(|(prior, held)| {
            prior == &id
                && match held.outcome() {
                    None => self.pending.as_ref() == Some(&identity),
                    Some(OperationOutcome::Applied) => self.applied.as_ref() == Some(&identity),
                    Some(OperationOutcome::Rejected { .. }) => false,
                }
        });
        (id.is_release() && !reused && replay).ok_or(StateFailure::Release { revision, reason: UNMATCHED })?;
        (self.applied.as_ref() == Some(&identity) || self.history.iter().all(|prior| prior.id != revision.id)).ok_or_else(|| StateFailure::recorded(revision))?;
        if let Some(repair @ NativeReceipt::ReleaseRepair { source }) = &receipt
            && !previous.is_some_and(|(_, held)| held.receipts().contains(repair))
        {
            self.releases()
                .any(|prior| prior.revision == *source && prior.fingerprint == identity.fingerprint && prior.revision.id != revision.id)
                .ok_or(StateFailure::Release { revision, reason: "requires the matching release being repaired" })?;
        }
        self.journal.begin(&id, at, None, receipt)?;
        self.journal.replace_releases(Some(revision), at);
        self.pending = Some(identity);
        Ok(id)
    }

    pub fn commit_release(&mut self, id: &OperationId, digest: Digest, at: Timestamp) -> Result<DeploymentIdentity, StateFailure> {
        let identity =
            self.releases().next().filter(|current| id.is_release() && current.revision == id.revision).cloned().ok_or(StateFailure::Release { revision: id.revision, reason: UNMATCHED })?;
        self.journal.complete(id, NativeReceipt::ReleaseGuard { digest }, at)?;
        self.pending = None;
        self.applied = Some(identity.clone());
        Ok(identity)
    }

    fn unarchived(&self) -> Option<Revision> { self.applied.as_ref().map(|applied| applied.revision).filter(|revision| !self.history.contains(revision)) }

    fn revisions(&self) -> impl Iterator<Item = Revision> { self.unarchived().into_iter().chain(self.history.iter().rev().copied()) }

    fn at_revision(self, at: impl FnOnce() -> StateLocation, revision: Revision) -> Result<Self, StateFailure> {
        let named = self.applied.as_ref().is_some_and(|applied| applied.revision == revision);
        named.then_some(self).ok_or_else(|| unread(at(), format!("another snapshot is stored as revision {revision}")))
    }
}

// --- [STORES]

#[derive(Debug, Clone)]
pub enum ClaimStore {
    File { store: PathBuf, backend: Name },
    Bucket { store: Store, root: Arc<StateKey> },
}

#[derive(Debug)]
pub struct Inspection<Contents> {
    pub state: Option<Snapshot<Contents>>,
    pub revisions: Vec<Revision>,
    pub holder: Option<Holder>,
}

impl ClaimStore {
    pub async fn read<Contents: DeserializeOwned + Default + Serialize>(&self, environment: &Name) -> Result<Snapshot<Contents>, StateFailure> {
        match self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                read_state(&file).await
            }
            Self::Bucket { store, root } => {
                let bytes = store.read(environment, root).await?;
                decode(|| store.location(environment), bytes)
            }
        }
        .map(Option::unwrap_or_default)
    }

    pub async fn inspect<Contents: DeserializeOwned + Default + Serialize>(&self, environment: &Name) -> Result<Inspection<Contents>, StateFailure> {
        match self {
            Self::File { store, backend } => {
                let [file, lock] = paths(store, backend, environment);
                let holder = observed_holder(lock).await?;
                let state: Option<Snapshot<Contents>> = read_state(&file).await?;
                let revisions = state.iter().flat_map(Snapshot::revisions).collect();
                Ok(Inspection { state, revisions, holder })
            }
            Self::Bucket { store, root } => {
                let (bytes, revisions, holder) = store.inspect(environment, root).await?;
                let state = decode(|| store.location(environment), bytes)?;
                Ok(Inspection { state, revisions, holder })
            }
        }
    }

    pub async fn revision<Contents: DeserializeOwned + Default + Serialize>(&self, environment: &Name, revision: Revision) -> Result<Option<Snapshot<Contents>>, StateFailure> {
        match self {
            Self::File { store, backend } => {
                let [file, _] = paths(store, backend, environment);
                match read_state::<Snapshot<Contents>>(&file).await? {
                    Some(state) if state.history.contains(&revision) => {
                        let file = archived(&file, revision);
                        let at = || StateLocation::File(file.clone());
                        read_state::<Snapshot<Contents>>(&file).await?.ok_or_else(|| unread(at(), format!("revision {revision} is missing")))?.at_revision(at, revision).map(Some)
                    }
                    state => Ok(state.filter(|state| state.unarchived() == Some(revision))),
                }
            }
            Self::Bucket { store, root } => {
                let bytes = store.revision(environment, revision, root).await?;
                let at = || store.history_location(environment, revision);
                decode::<Snapshot<Contents>>(at, bytes)?.map(|state| state.at_revision(at, revision)).transpose()
            }
        }
    }

    pub async fn open<Contents: DeserializeOwned + Default + Serialize>(&self, environment: &Name, holder: &Holder) -> Result<Claim<'_, Contents>, StateFailure> {
        let mut held = match self {
            Self::File { store, backend } => Held::File(FileLock::acquire(paths(store, backend, environment), Some(holder)).await?),
            Self::Bucket { store, root } => Held::Bucket { lock: Box::new(store.lock(environment.clone(), holder).await?), root },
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
            Ok(state) => Ok(Claim { held, state, writing: None, execution: None }),
            Err(source) => released(Err(source), held.release().await, StateFailure::beside),
        }
    }
}

// --- [CLAIMS]

#[derive(Debug)]
#[must_use]
pub struct Claim<'store, Contents> {
    held: Held<'store>,
    state: Snapshot<Contents>,
    writing: Option<StateBasis>,
    execution: Option<Digest>,
}

#[derive(Debug)]
enum Held<'store> {
    File(FileLock),
    Bucket { lock: Box<Lock<'store>>, root: &'store StateKey },
}

impl Held<'_> {
    async fn read<Contents: DeserializeOwned + Default + Serialize>(&mut self) -> Result<Snapshot<Contents>, StateFailure> {
        match self {
            Self::File(lock) => lock.read().await,
            Self::Bucket { lock, root } => {
                lock.refresh().await?;
                decode(|| lock.location(), lock.state(root)?)
            }
        }
        .map(Option::unwrap_or_default)
    }

    fn location(&self) -> StateLocation {
        match self {
            Self::File(lock) => lock.location(),
            Self::Bucket { lock, .. } => lock.location(),
        }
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

impl<Contents: Clone + DeserializeOwned + Default + Serialize> Claim<'_, Contents> {
    #[must_use]
    pub const fn state(&self) -> &Snapshot<Contents> { &self.state }

    pub fn execute(&mut self, plan: Digest) { self.execution = Some(plan); }

    pub async fn reconcile(&mut self) -> Result<StateBasis, StateFailure> {
        let expected = self.state.basis()?;
        match (&self.held, self.writing) {
            (Held::Bucket { .. }, None) => Ok(expected),
            (_, attempted) => {
                let state = self.held.read().await?;
                let actual = state.basis()?;
                (actual == expected || Some(actual) == attempted).ok_or_else(|| StateFailure::Changed { at: self.held.location() })?;
                (self.state, self.writing) = (state, None);
                Ok(actual)
            }
        }
    }

    pub async fn require_basis(&mut self, expected: StateBasis) -> Result<(), StateFailure> {
        let actual = self.reconcile().await?;
        (actual == expected).ok_or_else(|| StateFailure::Changed { at: self.held.location() })?;
        self.held.current().await
    }

    pub async fn require_current(&mut self) -> Result<(), StateFailure> {
        self.reconcile().await?;
        self.held.current().await
    }

    pub async fn update<T, E>(&mut self, change: impl FnOnce(&mut Snapshot<Contents>) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        let confirmed = self.reconcile().await?;
        let mut draft = self.state.clone();
        let output = change(&mut draft)?;
        if draft.basis()? == confirmed {
            self.held.current().await?;
        } else {
            Box::pin(self.publish(draft)).await?;
        }
        Ok(output)
    }

    async fn publish(&mut self, mut draft: Snapshot<Contents>) -> Result<(), StateFailure> {
        let applied = draft.applied.as_ref().filter(|&applied| self.state.applied.as_ref() != Some(applied)).map(|applied| applied.revision);
        applied.map(|revision| self.state.revisions().all(|prior| prior.id != revision.id).ok_or_else(|| StateFailure::recorded(revision))).transpose()?;
        let archives = match self.held {
            Held::File(_) => [self.state.unarchived(), applied],
            Held::Bucket { .. } => [None, None],
        };
        draft.history = self.state.history.iter().copied().chain(archives.into_iter().flatten()).collect();
        draft.generation = Some(Uuid::new_v4());
        draft.execution.clone_from(&self.execution);
        let bytes = encode(&draft)?;
        let state: Snapshot<Contents> = read(bytes.expose_secret()).map_err(io::Error::other)?;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unread(at: StateLocation, reason: String) -> StateFailure { StateFailure::Unread { at, source: reason.into() } }

fn paths(store: &Path, backend: &Name, environment: &Name) -> [PathBuf; 2] { files(&store.join(format!("{backend}/{}", Kind::Environment)), environment) }
