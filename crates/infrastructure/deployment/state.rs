use core::error::Error;
use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use jiff::Timestamp;
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{MapPreventDuplicates, SerializeAs, serde_as};
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::Recorded;
use zirbana_provisioning::execution::{Ledger, Outputs};
use zirbana_provisioning::record::Record;
use zirbana_state::records::{Draft, Fingerprint, Revision};
use zirbana_state::{Environment, Files, Holder, Readers, Scope, StateFailure, StateKey, Store};

use crate::DeploymentError;
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::journal::{Journal, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::record::Deployed;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OBJECT: &str = "object";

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
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub records: BTreeMap<Address, Record<Address>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    releases: Vec<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Journal::is_empty")]
    journal: Journal,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    release_key: Option<SecretString>,
}

impl Snapshot {
    #[must_use]
    pub const fn journal(&self) -> &Journal { &self.journal }

    pub const fn journal_mut(&mut self) -> &mut Journal { &mut self.journal }

    #[must_use]
    pub fn record(&self, address: &Address) -> Option<&Record<Address>> { self.records.get(address) }

    pub(crate) fn standing(&self) -> impl Iterator<Item = &Address> { self.records.iter().filter(|(_, record)| record.standing.is_some()).map(|(address, _)| address) }

    pub(crate) fn forget(&mut self, is_declared: impl Fn(&Address) -> bool) {
        let is_workload = |address: &Address| matches!(address.segments().first(), Some(Segment::App(_) | Segment::Container(_) | Segment::Daemon(_) | Segment::Queue(_) | Segment::Stream(_)));
        self.records.retain(|address, record| record.open().is_some() || !is_workload(address) || is_declared(address));
    }

    pub(crate) fn output<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, DeploymentError> {
        Ok(self.record(address).and_then(|record| record.outputs()?.values.get(name)).map(serde_path_to_error::deserialize).transpose()?)
    }

    pub fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> { self.output(address, OBJECT) }

    pub fn basis(&self) -> Result<Fingerprint, StateFailure> { Ok(Fingerprint::of(self)?) }

    pub(crate) fn parts(&self, scope: &Scope) -> Result<BTreeMap<Address, Fingerprint>, StateFailure> {
        let Self { contents, records, .. } = self.clone();
        let parts = Self { contents, records, ..Self::default() }.split().into_iter().filter_map(|(target, part)| {
            let address = match target {
                OperationTarget::Resource(address) => address,
                OperationTarget::Machine(machine) => (&machine).into(),
                OperationTarget::Service(instance) => Segment::Instance(instance).into(),
                _ => return None,
            };
            scope.covers(&address).then_some((address, part))
        });
        let joined = parts.fold(BTreeMap::<_, Self>::new(), |mut held, (address, part)| {
            let joined = held.remove(&address).unwrap_or_default().with(part);
            held.insert(address, joined);
            held
        });
        Ok(joined.into_iter().map(|(address, part)| Ok((address, Fingerprint::of(&part)?))).collect::<Result<_, serde_json::Error>>()?)
    }

    pub(crate) fn key(&self) -> Option<SecretString> { self.release_key.clone() }

    pub(crate) fn fresh_key() -> SecretString { format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into() }

    pub(crate) fn keep_key(&mut self, key: &SecretString) { _ = self.release_key.get_or_insert_with(|| key.clone()); }

    pub fn fingerprint(&mut self, inputs: &impl Serialize) -> Result<Fingerprint, StateFailure> {
        let key = self.release_key.get_or_insert_with(Self::fresh_key);
        Ok(Fingerprint::of(&(key.expose_secret(), inputs))?)
    }

    #[must_use]
    pub const fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.as_ref() }

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.releases.last() }

    pub fn releases(&self) -> impl Iterator<Item = &DeploymentIdentity> { self.pending.iter().chain(self.applied()) }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = &DeploymentIdentity> { self.releases.iter().rev() }

    pub fn abandon_release(&mut self, at: Timestamp) {
        self.pending = None;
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
        self.pending = Some(identity);
        Ok(id)
    }

    pub fn commit_release(&mut self, id: &OperationId, digest: Fingerprint, at: Timestamp) -> Result<DeploymentIdentity, StateFailure> {
        let current = self.releases().next().filter(|current| id.is_release() && current.revision == id.revision).cloned();
        let identity = current.ok_or_else(|| StateFailure::Conflict { subject: id.to_string(), reason: "requires a matching pending deployment".to_owned() })?;
        self.journal.complete(id, NativeReceipt::ReleaseGuard { digest }, at)?;
        self.pending = None;
        let retiring = self.contents.declared.iter().flat_map(|declared| &declared.retire_machines).map(|request| Address::from(&request.machine)).collect::<BTreeSet<_>>();
        self.records.retain(|address, record| !record.is_vacant() || retiring.contains(address));
        self.releases.extend((self.applied() != Some(&identity)).then(|| identity.clone()));
        Ok(identity)
    }

    fn store(self, state: &mut Draft<'_, OperationTarget, Self>) -> Result<(), StateFailure> {
        let (parts, held) = (self.split(), zirbana_state::Snapshot::clone(state));
        held.iter().filter(|(target, _)| !parts.contains_key(target)).try_for_each(|(target, _)| state.set(target.clone(), None))?;
        parts.into_iter().try_for_each(|(target, part)| state.set(target, Some(part)))
    }

    fn split(self) -> BTreeMap<OperationTarget, Self> {
        let Self { contents, records, pending, releases, journal, release_key } = self;
        let environment = Self { pending, releases, release_key, ..Self::default() };
        let contents = contents.split().into_iter().map(|(target, contents)| (target, Self { contents, ..Self::default() }));
        let journals = journal.split().into_iter().map(|(target, journal)| (target, Self { journal, ..Self::default() }));
        let records = records.into_iter().map(|(address, record)| (OperationTarget::Resource(address.clone()), Self { records: BTreeMap::from([(address, record)]), ..Self::default() }));
        contents.chain(journals).chain(records).chain([(OperationTarget::Release, environment)]).fold(BTreeMap::new(), |mut parts, (target, part)| {
            let held: Self = parts.remove(&target).unwrap_or_default();
            parts.insert(target, held.with(part));
            parts
        })
    }

    fn with(mut self, Self { contents, records, pending, releases, journal, release_key }: Self) -> Self {
        self.contents.join(contents);
        self.records.extend(records);
        self.journal.join(journal);
        self.releases.extend(releases);
        Self { pending: self.pending.or(pending), release_key: self.release_key.or(release_key), ..self }
    }
}

// --- [CLAIMS]

#[derive(Debug, Clone)]
pub struct ClaimStore(Environment);

impl ClaimStore {
    pub fn new(store: impl Store + 'static, backend: &Name, key: Option<StateKey>) -> Self { Self::over(Arc::new(store), backend, key) }

    fn over(store: Arc<dyn Store>, backend: &Name, key: Option<StateKey>) -> Self { Self(Environment { store, root: Path::from(backend.as_ref()), key: key.map(Arc::new), .. }) }

    pub(crate) async fn declared(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        let key = document.state.as_ref().map(|store| state_key(held, store)).transpose()?;
        Ok(Self::over(declared(document, host, held).await?, &document.backend, key))
    }

    pub(crate) async fn unread(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> { Ok(Self::over(declared(document, host, held).await?, &document.backend, None)) }

    pub(crate) fn checkout(home: &std::path::Path, project: &str) -> Self {
        let store = Files::new(EngineHome::User(home).path(Location::Checkout { project }));
        Self(Environment { store: Arc::new(store), root: Path::from(project.split_once('.').map_or(project, |(backend, _)| backend)), .. })
    }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(self.inspect(environment).await?.0.unwrap_or_default()) }

    pub async fn inspect(&self, environment: &Name) -> Result<(Option<Snapshot>, Option<Holder>), StateFailure> {
        let held = self.environment(environment).inspect().await?;
        Ok(((!held.state.is_empty()).then(|| joined(&held.state)), held.claims.into_iter().next().map(|(holder, _)| holder)))
    }

    pub async fn open(&self, environment: &Name, holder: &Holder) -> Result<Claim, StateFailure> {
        let held = self.environment(environment).claim(Scope::everything(), holder).await?;
        Ok(Claim { environment: environment.clone(), held, joined: Mutex::default() })
    }

    pub async fn unlock(&self, environment: &Name) -> Result<Option<Holder>, StateFailure> { Ok(self.environment(environment).take_over(&Scope::everything()).await?.into_iter().next()) }

    pub(crate) async fn stored(&self) -> Result<BTreeSet<Name>, StateFailure> { Ok(self.0.stored().await?.iter().filter_map(|root| Name::try_new(root.filename()?).ok()).collect()) }

    pub(crate) async fn readers(&self, environment: &Name) -> Result<Option<Readers>, StateFailure> { self.environment(environment).readers().await }

    pub(crate) async fn share(&self, environment: &Name, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
        self.environment(environment).share::<OperationTarget, Snapshot>(readers, holder).await
    }

    pub(crate) async fn transfer(&self, environment: &Name, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        self.environment(environment).transfer::<OperationTarget, Snapshot>(&to.environment(environment), holder).await
    }

    fn environment(&self, name: &Name) -> Environment { Environment { root: self.0.root.clone().join(name.as_ref()), ..self.0.clone() } }
}

#[derive(Debug)]
#[must_use]
pub struct Claim {
    environment: Name,
    held: zirbana_state::Claim<OperationTarget, Snapshot>,
    joined: Mutex<Option<(u64, Arc<Snapshot>)>>,
}

impl Ledger<Address> for Claim {
    fn read(&self, address: &Address) -> Option<Record<Address>> { self.held.state().get(&OperationTarget::Resource(address.clone()))?.records.get(address).cloned() }

    fn write<'write>(&'write self, address: &'write Address, record: Record<Address>) -> BoxFuture<'write, Result<(), Box<dyn Error + Send + Sync>>> {
        let part = Snapshot { records: BTreeMap::from([(address.clone(), record)]), ..Snapshot::default() };
        Box::pin(async move { self.held.set(OperationTarget::Resource(address.clone()), Some(part)).await.map_err(Into::into) })
    }
}

impl Claim {
    #[must_use]
    pub fn state(&self) -> Arc<Snapshot> { self.joined(&self.held.state()) }

    fn joined(&self, held: &zirbana_state::Snapshot<OperationTarget, Snapshot>) -> Arc<Snapshot> {
        let mut current = self.joined.lock().unwrap_or_else(PoisonError::into_inner);
        let known = current.as_ref().filter(|(version, _)| *version == held.version()).map(|(_, state)| Arc::clone(state));
        known.unwrap_or_else(|| Arc::clone(&current.insert((held.version(), Arc::new(joined(held)))).1))
    }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.held
            .update(|state| {
                let mut draft = Snapshot::clone(&self.joined(state));
                let output = change(&mut draft)?;
                draft.store(state)?;
                Ok(output)
            })
            .await
    }

    pub async fn require_basis(&self, expected: Fingerprint) -> Result<(), StateFailure> {
        self.held.require_current().await?;
        let unchanged = self.state().basis()? == expected;
        unchanged.ok_or_else(|| StateFailure::Changed { environment: self.environment.to_string(), address: OperationTarget::Release.to_string() })
    }

    pub(crate) async fn require_parts(&self, scope: &Scope, expected: &BTreeMap<Address, Fingerprint>) -> Result<(), StateFailure> {
        self.held.require_current().await?;
        let current = self.state().parts(scope)?;
        let changed = current.keys().chain(expected.keys()).find(|part| current.get(*part) != expected.get(*part));
        changed.map_or(Ok(()), |part| Err(StateFailure::Changed { environment: self.environment.to_string(), address: part.to_string() }))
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
        match (outcome, self.held.release().await) {
            (Err(source), Err(release)) => Err(combine(source, release)),
            (Ok(_), Err(release)) => Err(release.into()),
            (outcome, Ok(())) => outcome,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn object(held: &Recorded) -> Result<Outputs, serde_json::Error> { Outputs::default().with(OBJECT, held) }

async fn declared(document: &Document, host: &Host, held: &Secrets) -> Result<Arc<dyn Store>, DeploymentError> {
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

fn joined(state: &zirbana_state::Snapshot<OperationTarget, Snapshot>) -> Snapshot { state.iter().fold(Snapshot::default(), |held, (_, part)| held.with(part.clone())) }
