use core::error::Error;
use core::fmt::Display;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use gix_hash::ObjectId;
use jiff::Timestamp;
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_with::{DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_accounts::Recorded;
use zirbana_docker::Project;
use zirbana_provisioning::execution::{Ledger, Outputs};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Environment, Files, Holder, Readers, Scope, StateFailure, StateKey, Store};

use crate::DeploymentError;
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ReleaseSource>,
}

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSource {
    pub repository: NonZero<u64>,
    #[serde_as(as = "DisplayFromStr")]
    pub commit: ObjectId,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Committed {
    pub release: DeploymentIdentity,
    pub at: Timestamp,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub apps: BTreeMap<Name, Uuid>,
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
    releases: Vec<Committed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<Fingerprint>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    release_key: Option<SecretString>,
    #[serde(skip)]
    released: BTreeMap<Address, Vec<Request<Address>>>,
}

impl Snapshot {
    pub fn released(&self) -> impl Iterator<Item = (&Address, &Request<Address>)> { self.released.iter().flat_map(|(app, released)| released.iter().map(move |request| (app, request))) }

    pub(crate) fn replaced(&self) -> impl Iterator<Item = &Request<Address>> {
        self.released.iter().filter_map(|(app, released)| {
            let standing = self.record(&app.child(Segment::Release)).and_then(|record| record.standing.as_ref()).map(|request| &request.work);
            released.iter().find(|request| Some(&request.work) != standing)
        })
    }

    #[must_use]
    pub fn record(&self, address: &Address) -> Option<&Record<Address>> { self.records.get(address) }

    pub(crate) fn standing(&self) -> impl Iterator<Item = &Address> { self.records.iter().filter(|(_, record)| record.standing.is_some()).map(|(address, _)| address) }

    pub(crate) fn output<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, DeploymentError> {
        Ok(self.record(address).and_then(|record| record.outputs()?.values.get(name)).map(serde_path_to_error::deserialize).transpose()?)
    }

    pub fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> { self.output(address, OBJECT) }

    pub fn basis(&self) -> Result<Fingerprint, StateFailure> { Ok(Fingerprint::of(self)?) }

    pub fn fingerprint(&mut self, inputs: &impl Serialize) -> Result<Fingerprint, StateFailure> {
        let key = self.release_key.get_or_insert_with(|| format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into());
        Ok(Fingerprint::of(&(key.expose_secret(), inputs))?)
    }

    #[must_use]
    pub const fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.as_ref() }

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.releases.last().map(|committed| &committed.release) }

    pub fn releases(&self) -> impl Iterator<Item = &DeploymentIdentity> { self.pending.iter().chain(self.applied()) }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = &Committed> { self.releases.iter().rev() }

    pub const fn abandon_release(&mut self) { (self.pending, self.execution) = (None, None); }

    pub fn begin_release(&mut self, identity: DeploymentIdentity) -> Result<(), StateFailure> {
        let revision = identity.revision;
        let taken = self.releases().chain(self.releases.iter().map(|committed| &committed.release)).any(|held| held.revision == revision && *held != identity);
        (!taken).ok_or_else(|| StateFailure::Conflict { subject: format!("release {revision}"), reason: "belongs to another deployment".to_owned() })?;
        (self.pending, self.execution) = (Some(identity), None);
        Ok(())
    }

    pub fn commit_release(&mut self) -> Result<DeploymentIdentity, StateFailure> {
        let missing = || StateFailure::Conflict { subject: "the release".to_owned(), reason: "requires a pending deployment".to_owned() };
        let identity = self.pending.take().ok_or_else(missing)?;
        let retiring = self.contents.declared.iter().flat_map(|declared| &declared.retire_machines).map(|request| Address::from(&request.machine)).collect::<BTreeSet<_>>();
        self.records.retain(|address, record| !record.is_vacant() || retiring.contains(address));
        let apps = self.records.iter().filter_map(|(address, record)| if let [Segment::App(name), Segment::Release] = address.segments() { Some((name.clone(), record.basis()?)) } else { None });
        let committed = Committed { release: identity.clone(), at: Timestamp::now(), apps: apps.collect() };
        match self.releases.last_mut().filter(|last| last.release == identity) {
            Some(last) if last.apps == committed.apps => (),
            Some(last) => *last = committed,
            None => self.releases.push(committed),
        }
        Ok(identity)
    }

    fn split(self) -> BTreeMap<Address, Self> {
        let Self { contents, records, pending, releases, execution, release_key, released: _ } = self;
        let environment = Self { pending, releases, execution, release_key, ..Self::default() };
        let contents = contents.split().into_iter().map(|(address, contents)| (address, Self { contents, ..Self::default() }));
        let records = records.into_iter().map(|(address, record)| (address.clone(), Self { records: BTreeMap::from([(address, record)]), ..Self::default() }));
        contents.chain(records).chain([(Segment::Release.into(), environment)]).fold(BTreeMap::new(), |mut parts, (address, part)| {
            let held: Self = parts.remove(&address).unwrap_or_default();
            parts.insert(address, held.with(part));
            parts
        })
    }

    fn with(mut self, Self { contents, records, pending, releases, execution, release_key, released }: Self) -> Self {
        self.contents.join(contents);
        self.records.extend(records);
        self.releases.extend(releases);
        self.released.extend(released);
        Self { pending: self.pending.or(pending), execution: self.execution.or(execution), release_key: self.release_key.or(release_key), ..self }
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

    pub(crate) fn checkout(host: &Host, project: &Project, backend: &Name) -> Self { Self::new(Files::new(host.records(project)), backend, None) }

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
        self.environment(environment).share::<Address, Snapshot>(readers, holder).await
    }

    pub(crate) async fn transfer(&self, environment: &Name, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        self.environment(environment).transfer::<Address, Snapshot>(&to.environment(environment), holder).await
    }

    fn environment(&self, name: &Name) -> Environment { Environment { root: self.0.root.clone().join(name.as_ref()), ..self.0.clone() } }
}

#[derive(Debug)]
#[must_use]
pub struct Claim {
    environment: Name,
    held: zirbana_state::Claim<Address, Snapshot>,
    joined: Mutex<Option<(u64, Arc<Snapshot>)>>,
}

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
        known.unwrap_or_else(|| Arc::clone(&current.insert((held.version(), Arc::new(joined(held)))).1))
    }

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.held
            .update(|state| {
                let mut draft = Snapshot::clone(&self.joined(state));
                let output = change(&mut draft)?;
                let (parts, held) = (draft.split(), zirbana_state::Snapshot::clone(state));
                held.iter().filter(|(target, _)| !parts.contains_key(target)).try_for_each(|(target, _)| state.set(target.clone(), None))?;
                parts.into_iter().try_for_each(|(target, part)| state.set(target, Some(part)))?;
                Ok(output)
            })
            .await
    }

    pub(crate) async fn record<T>(&self, address: &Address, change: impl FnOnce(&mut Record<Address>) -> T) -> Result<T, StateFailure> {
        self.update(|state| Ok(change(state.records.entry(address.clone()).or_default()))).await
    }

    pub async fn require_basis(&self, expected: Fingerprint) -> Result<(), StateFailure> {
        self.held.require_current().await?;
        let unchanged = self.state().basis()? == expected;
        unchanged.ok_or_else(|| StateFailure::Changed { environment: self.environment.to_string(), address: Address::from(Segment::Release).to_string() })
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }

    pub(crate) async fn retain(&self) -> Result<(), StateFailure> {
        self.held
            .update(|state| {
                let standing = state.iter().filter_map(|(address, part)| {
                    let request = part.records.get(address)?.standing.as_ref().filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]))?;
                    Some((Revision { at: request.at, id: request.id }, BTreeSet::from([address.parent()?])))
                });
                standing.collect::<Vec<_>>().into_iter().try_for_each(|(revision, app)| state.release(revision, app))
            })
            .await
    }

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

pub(crate) async fn local(host: &Host, project: &Project, backend: &Name) -> Result<Snapshot, StateFailure> { ClaimStore::checkout(host, project, backend).read(&literal!(Name, LOCAL)).await }

fn joined(state: &zirbana_state::Snapshot<Address, Snapshot>) -> Snapshot {
    let requests = state
        .releases()
        .flat_map(|release| release.addresses.iter().filter_map(|app| Some((app.clone(), [release.values.get(&app.child(Segment::Release))?.records.values().next()?.standing.clone()?]))));
    state.iter().fold(Snapshot { released: grouped(requests), ..Snapshot::default() }, |held, (_, part)| held.with(part.clone()))
}
