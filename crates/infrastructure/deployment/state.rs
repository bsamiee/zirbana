use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{SerializeAs, serde_as};
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, LOCAL};
use zirbana_docker::Project;
use zirbana_state::records::{self, Fingerprint, Intent, Revision};
use zirbana_state::{Environments, Files, Holder, Model, Scope, StateFailure, StateKey, Store};

use crate::host::Host;
use crate::journal::{Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::record::{Deployed, Record};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentIdentity {
    pub revision: Revision,
    pub fingerprint: Fingerprint,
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
pub struct Snapshot {
    pub contents: Deployed,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    releases: Vec<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Journal::is_empty")]
    journal: Journal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<Fingerprint>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    release_key: Option<SecretString>,
}

impl Snapshot {
    #[must_use]
    pub const fn journal(&self) -> &Journal { &self.journal }

    pub const fn journal_mut(&mut self) -> &mut Journal { &mut self.journal }

    pub fn basis(&self) -> Result<Fingerprint, StateFailure> { Ok(Fingerprint::of(self)?) }

    pub fn fingerprint(&mut self, inputs: &impl Serialize) -> Result<Fingerprint, StateFailure> {
        let key = self.release_key.get_or_insert_with(|| format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into());
        Ok(Fingerprint::keyed(key.expose_secret().as_bytes(), inputs)?)
    }

    #[must_use]
    pub const fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.as_ref() }

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.releases.last() }

    pub fn releases(&self) -> impl Iterator<Item = &DeploymentIdentity> { self.pending.iter().chain(self.applied()) }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = &DeploymentIdentity> { self.releases.iter().rev() }

    pub fn abandon_release(&mut self, at: Timestamp) {
        (self.pending, self.execution) = (None, None);
        self.journal.replace_releases(None, at);
    }

    pub fn begin_release(&mut self, identity: DeploymentIdentity, action: OperationAction, receipt: Option<NativeReceipt>, at: Timestamp) -> Result<OperationId, StateFailure> {
        let revision = identity.revision;
        let id = OperationId { revision, target: OperationTarget::Release, action };
        let refused = |reason: &str| StateFailure::Conflict { subject: format!("release {revision}"), reason: reason.to_owned() };
        let previous = self.journal.for_revision(revision).find(|(prior, _)| prior.target == OperationTarget::Release);
        let taken = self.releases().any(|held| held.revision == revision && *held != identity);
        let replay = previous.is_none_or(|(prior, held)| {
            *prior == id
                && match held.outcome() {
                    None => self.pending.as_ref() == Some(&identity),
                    Some(OperationOutcome::Applied) => self.applied() == Some(&identity),
                    Some(OperationOutcome::Rejected { .. }) => false,
                }
        });
        (id.is_release() && !taken && replay).ok_or_else(|| refused("requires a matching pending deployment"))?;
        (self.applied() == Some(&identity) || self.releases.iter().all(|prior| prior.revision != revision)).ok_or_else(|| refused("was replaced by a later release"))?;
        if let Some(repair @ NativeReceipt::ReleaseRepair { source }) = &receipt
            && !previous.is_some_and(|(_, held)| held.receipts().contains(repair))
        {
            let repaired = self.releases().any(|prior| prior.revision == *source && prior.fingerprint == identity.fingerprint && prior.revision != revision);
            repaired.ok_or_else(|| refused("requires the matching release being repaired"))?;
        }
        self.journal.begin(&id, at, None, receipt)?;
        self.journal.replace_releases(Some(revision), at);
        (self.pending, self.execution) = (Some(identity), None);
        Ok(id)
    }

    pub fn commit_release(&mut self, id: &OperationId, digest: Fingerprint, at: Timestamp) -> Result<DeploymentIdentity, StateFailure> {
        let current = self.releases().next().filter(|current| id.is_release() && current.revision == id.revision).cloned();
        let identity = current.ok_or_else(|| StateFailure::Conflict { subject: id.to_string(), reason: "requires a matching pending deployment".to_owned() })?;
        self.journal.complete(id, NativeReceipt::ReleaseGuard { digest }, at)?;
        self.pending = None;
        self.releases.extend((self.applied() != Some(&identity)).then(|| identity.clone()));
        Ok(identity)
    }

    fn split(self) -> BTreeMap<OperationTarget, Self> {
        let Self { contents, pending, releases, journal, execution, release_key } = self;
        let environment = Self { pending, releases, execution, release_key, ..Self::default() };
        let contents = contents.split().into_iter().map(|(target, contents)| (target, Self { contents, ..Self::default() }));
        let journals = journal.split().into_iter().map(|(target, journal)| (target, Self { journal, ..Self::default() }));
        contents.chain(journals).chain([(OperationTarget::Release, environment)]).fold(BTreeMap::new(), |mut parts, (target, part)| {
            let held: Self = parts.remove(&target).unwrap_or_default();
            parts.insert(target, held.with(part));
            parts
        })
    }

    fn with(mut self, Self { contents, pending, releases, journal, execution, release_key }: Self) -> Self {
        self.contents.join(contents);
        self.journal.join(journal);
        self.releases.extend(releases);
        Self { pending: self.pending.or(pending), execution: self.execution.or(execution), release_key: self.release_key.or(release_key), ..self }
    }
}

// --- [CLAIMS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployments;

impl Model for Deployments {
    type Account = ();
    type Action = OperationAction;
    type Address = OperationTarget;
    type Basis = ();
    type Inputs = ();
    type Outputs = Snapshot;
    type Receipt = NativeReceipt;

    fn contains(parent: &OperationTarget, child: &OperationTarget) -> bool { *parent == OperationTarget::Release || parent == child }
}

#[derive(Debug, Clone)]
pub struct ClaimStore(Environments);

impl ClaimStore {
    pub fn new(store: impl Store + 'static, backend: &Name, key: Option<StateKey>) -> Self {
        Self(Environments { store: Arc::new(store), prefix: Path::from(backend.as_ref()), key: key.map(Arc::new), .. })
    }

    pub(crate) fn checkout(host: &Host, project: &Project, backend: &Name) -> Self { Self::new(Files::new(host.records(project)), backend, None) }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(joined(&self.0.read::<Deployments>(environment.as_ref()).await?)) }

    pub async fn inspect(&self, environment: &Name) -> Result<(Option<Snapshot>, Option<Holder>), StateFailure> {
        let Some(held) = self.0.inspect::<Deployments>(environment.as_ref()).await? else { return Ok((None, None)) };
        let recorded = held.state.records().next().is_some().then(|| joined(&held.state));
        Ok((recorded, held.claims.into_iter().next().map(|(holder, _)| holder)))
    }

    pub async fn open(&self, environment: &Name, holder: &Holder) -> Result<Claim, StateFailure> {
        let held = self.0.claim(environment.as_ref(), Scope::write([OperationTarget::Release]), holder).await?;
        let state = held.state();
        Ok(Claim { environment: environment.clone(), held, view: Mutex::new((Arc::new(joined(&state)), state)) })
    }

    pub async fn unlock(&self, environment: &Name) -> Result<Option<Holder>, StateFailure> {
        Ok(self.0.take_over::<Deployments>(environment.as_ref(), [OperationTarget::Release]).await?.into_iter().next())
    }
}

#[derive(Debug)]
#[must_use]
pub struct Claim {
    environment: Name,
    held: zirbana_state::Claim<Deployments>,
    view: Mutex<(Arc<Snapshot>, Arc<zirbana_state::Snapshot<Deployments>>)>,
}

impl Claim {
    #[must_use]
    pub fn state(&self) -> Arc<Snapshot> {
        let current = self.held.state();
        let mut view = self.view.lock().unwrap_or_else(PoisonError::into_inner);
        if !Arc::ptr_eq(&view.1, &current) {
            *view = (Arc::new(joined(&current)), current);
        }
        Arc::clone(&view.0)
    }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.held
            .update(|state| {
                let mut draft = joined(state);
                let output = change(&mut draft)?;
                let parts = draft.split();
                let held = state.clone();
                held.records().filter(|(target, _)| !parts.contains_key(target)).try_for_each(|(target, _)| state.set(target.clone(), None))?;
                parts.into_iter().try_for_each(|(target, outputs)| state.set(target, Some(records::Record { intent: Intent::new(()), request: None, receipt: None, outputs })))?;
                Ok(output)
            })
            .await
    }

    pub async fn require_basis(&self, expected: Fingerprint) -> Result<(), StateFailure> {
        self.held.require_current().await?;
        let unchanged = self.state().basis()? == expected;
        unchanged.ok_or_else(|| StateFailure::Changed { environment: self.environment.to_string(), address: OperationTarget::Release.to_string() })
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }

    pub async fn begin_release(&self, identity: DeploymentIdentity, action: OperationAction, receipt: Option<NativeReceipt>, at: Timestamp) -> Result<OperationId, StateFailure> {
        self.update(|draft| draft.begin_release(identity, action, receipt, at)).await
    }

    pub async fn intend(&self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>) -> Result<Uuid, StateFailure> {
        self.update(|draft| draft.journal.intend(id, at, machine)).await
    }

    pub async fn dispatch(&self, id: &OperationId, at: Timestamp, machine: Option<Id<{ Kind::Machine }>>, receipt: NativeReceipt) -> Result<Uuid, StateFailure> {
        self.update(|draft| draft.journal.begin(id, at, machine, Some(receipt))).await
    }

    pub async fn receive(&self, id: &OperationId, receipt: NativeReceipt) -> Result<(), StateFailure> { self.update(|draft| draft.journal.receive(id, receipt)).await }

    pub async fn finish(&self, id: &OperationId, outcome: OperationOutcome, at: Timestamp) -> Result<(), StateFailure> { self.update(|draft| draft.journal.finish(id, outcome, at)).await }

    pub async fn complete(&self, id: &OperationId, receipt: NativeReceipt, at: Timestamp) -> Result<(), StateFailure> { self.update(|draft| draft.journal.complete(id, receipt, at)).await }

    pub async fn release(self) -> Result<(), StateFailure> { self.held.release().await }

    pub async fn release_after<T, E>(self, outcome: Result<T, E>, combine: impl FnOnce(E, StateFailure) -> E) -> Result<T, E>
    where E: From<StateFailure> {
        self.held.release_after(outcome, combine).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn local_services(host: &Host, project: &Project, backend: &Name) -> Result<Record, StateFailure> {
    Ok(ClaimStore::checkout(host, project, backend).read(&literal!(Name, LOCAL)).await?.contents.record)
}

fn joined(state: &zirbana_state::Snapshot<Deployments>) -> Snapshot { state.records().fold(Snapshot::default(), |held, (_, record)| held.with(record.outputs.clone())) }
