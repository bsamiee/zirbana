use core::cell::RefCell;
use core::error::Error;
use core::fmt::Display;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use gix_hash::ObjectId;
use itertools::Itertools;
use jiff::Timestamp;
use object_store::path::Path;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use serde_with::{DisplayFromStr, MapPreventDuplicates, SerializeAs, serde_as};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{Document, Renames};
use zirbana::reference::{Address, Kind, LOCAL, Origin, Segment};
use zirbana_accounts::Recorded;
use zirbana_docker::Project;
use zirbana_placement::postgres::POOLER;
use zirbana_placement::services::{NativeNames, reverse_proxy};
use zirbana_provisioning::execution::{Ledger, Outputs};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::records::{Draft, Fingerprint, Revision};
use zirbana_state::{Environment, Files, Holder, Readers, Scope, StateFailure, StateKey, Store};

use crate::DeploymentError;
use crate::accounts::credentials::{ROOT_KEY, Secret};
use crate::accounts::{AccountError, Accounts, Secrets};
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::ownership::unit;
use crate::record::{Deployed, Identified};
use crate::storage::refused;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OBJECT: &str = "object";

pub(crate) const ORIGIN: &str = "origin";

const ALIASES: &str = "aliases";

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(deny_unknown_fields)]
#[display("{}, covering {}", release.revision, covers.iter().format_with(", ", |app, out| out(&format_args!("app:{app}"))))]
pub struct Committed {
    pub release: DeploymentIdentity,
    pub at: Timestamp,
    #[serde_as(as = "BTreeSet<Identified<{ Kind::App }>>")]
    pub covers: BTreeSet<Name>,
    #[serde_as(as = "MapPreventDuplicates<Identified<{ Kind::App }>, _>")]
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
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pending: BTreeMap<Address, DeploymentIdentity>,
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    releases: BTreeMap<Address, Vec<Committed>>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    release_key: Option<SecretString>,
    #[serde(skip)]
    released: BTreeMap<Address, Vec<Request<Address>>>,
    #[serde(skip)]
    pub(crate) moving: BTreeMap<Address, Address>,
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

    pub(crate) fn forget(&mut self, is_declared: impl Fn(&Address) -> bool) {
        let is_workload =
            |address: &Address| matches!(address.segments().first(), Some(Segment::App(_) | Segment::Bucket(_) | Segment::Container(_) | Segment::Daemon(_) | Segment::Queue(_) | Segment::Stream(_)));
        let is_kept = |record: &Record<Address>| record.open().is_some() || record.standing.as_ref().is_some_and(|request| request.protected);
        let stored = &self.contents.record;
        self.records.retain(|address, record| is_kept(record) || !is_workload(address) || is_declared(address) || stored.home(address).is_some());
    }

    pub(crate) fn protection(&self, address: &Address) -> Option<&Address> {
        let holds = |held: &Address| address.contains(held) || self.contents.record.home(held).is_some_and(|(instance, _)| self.contents.record.address(instance).contains(address));
        let protected = self.records.iter().filter(|(_, record)| record.standing.as_ref().is_some_and(|request| request.protected));
        protected.map(|(held, _)| held).find(|held| holds(held))
    }

    pub(crate) fn kept_units(&self, project: &Project, is_declared: impl Fn(&Address) -> bool) -> BTreeSet<String> {
        let is_kept = |address: &Address| !is_declared(address) && self.protection(address).is_some();
        let containers = self.records.keys().filter_map(|address| if let [Segment::Container(name)] = address.segments() { is_kept(address).then_some(name) } else { None });
        let instances = self.contents.record.instances.keys().filter(|name| is_kept(&self.contents.record.address(name)));
        let units = instances.flat_map(|name| [None, Some(POOLER)].into_iter().filter_map(|part| unit(project, name, part).ok()));
        let proxies = self.proxies(is_kept).into_iter().filter(|proxy| !is_declared(&Segment::Instance(proxy.clone()).into()));
        containers.map(|name| project.container_name(name)).chain(units).chain(proxies.map(|proxy| project.container_name(proxy))).collect()
    }

    pub(crate) fn proxies(&self, is_kept: impl Fn(&Address) -> bool) -> BTreeSet<Name> {
        let fronted = self.contents.record.proxied().filter(|name| is_kept(&self.contents.record.address(name)));
        fronted.filter_map(|name| Some(reverse_proxy(self.contents.volumes.get(name), |engine| engine).ok()?.name().clone())).collect()
    }

    pub(crate) fn output<T: DeserializeOwned>(&self, address: &Address, name: &str) -> Result<Option<T>, DeploymentError> {
        Ok(self.record(address).and_then(|record| record.outputs()?.values.get(name)).map(serde_path_to_error::deserialize).transpose()?)
    }

    pub fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> { self.output(address, OBJECT) }

    pub(crate) fn is_borrowed(&self, address: &Address) -> bool { self.held(address).is_ok_and(|held| held.is_some_and(|held| held.owner.is_none())) }

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin) -> Result<Option<Recorded>, DeploymentError> {
        let Some(held) = self.held(address)? else { return Ok(None) };
        let stated = self.output::<Origin>(address, ORIGIN)?.unwrap_or_default();
        match (origin, held.owner) {
            _ if *origin == stated => Ok(Some(held)),
            (Origin::Create, owner) => Ok(owner.map(|_| held)),
            (_, None) => Ok(None),
            (Origin::Existing(id) | Origin::Adopt(id), Some(_)) if [&held.identity.id, &held.identity.immutable].into_iter().any(|native| native.eq_ignore_ascii_case(id)) =>
                Ok(matches!(origin, Origin::Adopt(_)).then_some(held)),
            (Origin::Existing(id) | Origin::Adopt(id), Some(_)) =>
                Err(refused(address, format!("holds {}, which this environment manages, where the declaration states {id}. Remove the recorded object first", held.identity.id))),
        }
    }

    pub(crate) fn native(&self) -> NativeNames {
        let NativeNames { instances, resources } = self.contents.record.native();
        let named = self.records.iter().filter_map(|(address, record)| Some((address.clone(), record.standing.as_ref()?.work.get("name")?.as_str()?.to_owned())));
        NativeNames { instances, resources: resources.into_iter().chain(named).collect() }
    }

    pub fn basis(&self) -> Result<Fingerprint, StateFailure> { Ok(Fingerprint::of(self)?) }

    pub(crate) fn unsettled(&self, scope: &Scope) -> Option<&DeploymentIdentity> { self.pending.iter().find(|(address, _)| scope.covers(address)).map(|(_, release)| release) }

    pub(crate) fn parts(&self, scope: &Scope) -> Result<BTreeMap<Address, Fingerprint>, StateFailure> {
        let Self { contents, records, .. } = self.clone();
        let parts = Self { contents, records, ..Self::default() }.split().into_iter().filter(|(address, _)| *address != environment() && scope.covers(address));
        Ok(parts.map(|(address, part)| Ok((address, Fingerprint::of(&part)?))).collect::<Result<_, serde_json::Error>>()?)
    }

    pub(crate) fn key(&self) -> Option<SecretString> { self.release_key.clone() }

    pub(crate) fn fresh_key() -> SecretString { format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into() }

    pub(crate) fn keep_key(&mut self, key: &SecretString) { _ = self.release_key.get_or_insert_with(|| key.clone()); }

    pub fn fingerprint(&mut self, inputs: &impl Serialize) -> Result<Fingerprint, StateFailure> {
        let key = self.release_key.get_or_insert_with(Self::fresh_key);
        Ok(Fingerprint::of(&(key.expose_secret(), inputs))?)
    }

    #[must_use]
    pub fn pending(&self) -> Option<&DeploymentIdentity> { self.pending.values().max_by_key(|pending| pending.revision) }

    #[must_use]
    pub fn applied(&self) -> Option<&DeploymentIdentity> { self.releases.values().filter_map(|held| held.last()).max_by_key(|committed| committed.at).map(|committed| &committed.release) }

    pub(crate) fn resumed(&self, covered: &BTreeSet<Address>) -> Option<&DeploymentIdentity> {
        covered.iter().map(|holder| self.pending.get(holder)).all_equal_value().ok().flatten().or_else(|| self.applied())
    }

    pub fn history(&self) -> impl DoubleEndedIterator<Item = Committed> + use<> {
        let committed = self.releases.iter().flat_map(|(holder, held)| held.iter().map(move |committed| (*holder == environment(), committed)));
        let committed =
            committed.sorted_by_key(|(is_whole, committed)| (committed.at, !is_whole)).dedup_by(|(_, one), (_, other)| (one.release.revision, one.at) == (other.release.revision, other.at));
        let running = committed.scan(BTreeMap::new(), |running, (is_whole, committed)| {
            let earlier = core::mem::take(running);
            *running = if is_whole { committed.apps.clone() } else { earlier.into_iter().chain(committed.apps.clone()).collect() };
            Some(Committed { apps: running.clone(), ..committed.clone() })
        });
        running.collect::<Vec<_>>().into_iter().rev()
    }

    pub fn abandon_release(&mut self) { self.pending.clear(); }

    pub fn begin_release(&mut self, identity: &DeploymentIdentity, covered: &BTreeSet<Address>) -> Result<(), StateFailure> {
        let revision = identity.revision;
        let taken = self.pending.values().chain(self.releases.values().flatten().map(|committed| &committed.release)).any(|held| held.revision == revision && held != identity);
        (!taken).ok_or_else(|| StateFailure::Conflict { subject: format!("release {revision}"), reason: "belongs to another deployment".to_owned() })?;
        self.pending.retain(|holder, _| !covered.contains(&environment()) && !covered.contains(holder));
        self.pending.extend(covered.iter().map(|holder| (holder.clone(), identity.clone())));
        Ok(())
    }

    pub fn commit_release(&mut self, covered: &BTreeSet<Address>) -> Result<DeploymentIdentity, StateFailure> {
        let missing = || StateFailure::Conflict { subject: "the release".to_owned(), reason: "requires a pending deployment".to_owned() };
        let pending = covered.iter().map(|holder| self.pending.remove(holder)).collect::<Option<Vec<_>>>();
        let identity = pending.and_then(|pending| pending.into_iter().all_equal_value().ok()).ok_or_else(missing)?;
        let is_covered = |address: &Address| covered.contains(&environment()) || covered.iter().any(|holder| holder.contains(address));
        let retiring = self.contents.declared.iter().flat_map(|declared| &declared.retire_machines).map(|request| Address::from(&request.machine)).collect::<BTreeSet<_>>();
        self.records.retain(|address, record| !record.is_vacant() || retiring.contains(address) || !is_covered(address));
        let apps = self.records.iter().filter(|(address, _)| is_covered(address));
        let apps =
            apps.filter_map(|(address, record)| if let [Segment::App(name), Segment::Release] = address.segments() { Some((name.clone(), record.basis()?)) } else { None }).collect::<BTreeMap<_, _>>();
        let committed = Committed { release: identity.clone(), at: Timestamp::now(), covers: apps.keys().cloned().collect(), apps };
        let is_known = |last: &Committed| {
            last.release == identity
                && (committed.apps.iter().all(|(app, request)| last.apps.get(app) == Some(request)))
                && (!covered.contains(&environment()) || last.apps.len() == committed.apps.len())
        };
        if self.history().next().is_some_and(|last| is_known(&last)) {
            return Ok(identity);
        }
        for holder in covered {
            let held = self.releases.entry(holder.clone()).or_default();
            match held.last_mut().filter(|last| last.release == identity) {
                Some(last) if last.apps == committed.apps => (),
                Some(last) => *last = committed.clone(),
                None => held.push(committed.clone()),
            }
        }
        Ok(identity)
    }

    fn store(self, state: &mut Draft<'_, Address, Self>, (scope, outside): (&Scope, &Self)) -> Result<(), StateFailure> {
        let (parts, held, mut others) = (self.split(), zirbana_state::Snapshot::clone(state), outside.clone().split());
        held.iter().filter(|(address, _)| !parts.contains_key(address)).try_for_each(|(address, _)| state.set(address.clone(), None))?;
        for (address, part) in parts {
            if scope.covers(&address) {
                state.set(address, Some(part))?;
            } else {
                let known = serde_json::to_vec(&others.remove(&address).unwrap_or_default())?;
                (serde_json::to_vec(&part)? == known).ok_or_else(|| StateFailure::Conflict { subject: address.to_string(), reason: "is outside the claimed addresses".to_owned() })?;
            }
        }
        Ok(())
    }

    fn split(self) -> BTreeMap<Address, Self> {
        let Self { contents, records, pending, releases, release_key, released: _, moving: _ } = self;
        let keyed = (environment(), Self { release_key, ..Self::default() });
        let pending = pending.into_iter().map(|(holder, held)| (holder.clone(), Self { pending: BTreeMap::from([(holder, held)]), ..Self::default() }));
        let releases = releases.into_iter().map(|(holder, held)| (holder.clone(), Self { releases: BTreeMap::from([(holder, held)]), ..Self::default() }));
        let contents = contents.split().into_iter().map(|(address, contents)| (address, Self { contents, ..Self::default() }));
        let records = records.into_iter().map(|(address, record)| (address.clone(), Self { records: BTreeMap::from([(address, record)]), ..Self::default() }));
        contents.chain(records).chain(pending).chain(releases).chain([keyed]).fold(BTreeMap::new(), |mut parts, (address, part)| {
            let held: Self = parts.remove(&address).unwrap_or_default();
            parts.insert(address, held.with(part));
            parts
        })
    }

    fn with(mut self, Self { contents, records, pending, releases, release_key, released, moving }: Self) -> Self {
        self.contents.join(contents);
        self.records.extend(records);
        self.pending.extend(pending);
        self.releases.extend(releases);
        self.released.extend(released);
        self.moving.extend(moving);
        Self { release_key: self.release_key.or(release_key), ..self }
    }
}

// --- [CLAIMS]

#[derive(Debug, Clone)]
pub struct ClaimStore {
    environments: Environment,
    renames: Arc<BTreeMap<Name, Renames>>,
}

impl ClaimStore {
    pub fn new(store: impl Store + 'static, backend: &Name, key: Option<StateKey>) -> Self { Self::over(Arc::new(store), backend, key) }

    fn over(store: Arc<dyn Store>, backend: &Name, key: Option<StateKey>) -> Self {
        Self { environments: Environment { store, root: Path::from(backend.as_ref()), key: key.map(Arc::new), .. }, renames: Arc::default() }
    }

    #[must_use]
    pub fn renaming(self, document: &Document) -> Self {
        let named = document.environments.iter().map(|environment| (environment.id.name().clone(), document.renames(Some(environment))));
        Self { renames: Arc::new(named.chain([(literal!(Name, LOCAL), document.renames(None))]).collect()), ..self }
    }

    pub(crate) async fn declared(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        let key = document.state.as_ref().map(|store| state_key(held, store)).transpose()?;
        Ok(Self::over(declared(document, host, held).await?, &document.backend, key).renaming(document))
    }

    pub(crate) async fn unread(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> { Ok(Self::over(declared(document, host, held).await?, &document.backend, None)) }

    pub(crate) fn checkout(home: &std::path::Path, project: &str) -> Self {
        let store = Files::new(EngineHome::User(home).path(Location::Checkout { project }));
        let root = Path::from(project.split_once('.').map_or(project, |(backend, _)| backend));
        Self { environments: Environment { store: Arc::new(store), root, .. }, renames: Arc::default() }
    }

    pub async fn read(&self, environment: &Name) -> Result<Snapshot, StateFailure> { Ok(self.inspect(environment).await?.0.unwrap_or_default()) }

    pub async fn inspect(&self, environment: &Name) -> Result<(Option<Snapshot>, Vec<Holder>), StateFailure> {
        let held = self.environment(environment).inspect().await?;
        let (state, moving) = self.renamed(environment, held.state)?;
        Ok(((!state.is_empty()).then(|| Snapshot { moving, ..joined(Snapshot::default(), &state, |_| true) }), held.claims.into_iter().map(|(holder, _)| holder).collect()))
    }

    pub async fn open(&self, environment: &Name, scope: Scope, holder: &Holder) -> Result<Claim, StateFailure> {
        let named = self.environment(environment);
        self.settle_renames(environment, holder).await?;
        let held = named.claim(scope.clone(), holder).await?;
        let beside = if scope == Scope::everything() { Ok(Snapshot::default()) } else { named.inspect().await.map(|seen| joined(Snapshot::default(), &seen.state, |address| !scope.covers(address))) };
        match beside {
            Ok(outside) => Ok(Claim { environment: environment.clone(), scope, outside, held, joined: Mutex::default() }),
            Err(unread) => held.release().await.and(Err(unread)),
        }
    }

    fn renamed(&self, environment: &Name, held: zirbana_state::Snapshot<Address, Snapshot>) -> Result<(zirbana_state::Snapshot<Address, Snapshot>, BTreeMap<Address, Address>), StateFailure> {
        let Some(renames) = self.renames.get(environment).filter(|renames| renames.iter().next().is_some()) else { return Ok((held, BTreeMap::new())) };
        let moving = RefCell::new(BTreeMap::new());
        let current = |address: &Address| {
            let former = renames.iter().map(|(former, _)| former).find(|former| former.contains(address));
            moving.borrow_mut().extend(former.map(|former| (former.clone(), renames.current(former))));
            renames.current(address)
        };
        let state = held.renamed(current, |part| serde_path_to_error::deserialize(readdressed(serde_json::to_value(part)?, &current)).map_err(serde_path_to_error::Error::into_inner))?;
        Ok((state, moving.into_inner()))
    }

    async fn settle_renames(&self, environment: &Name, holder: &Holder) -> Result<(), StateFailure> {
        let (named, renames) = (self.environment(environment), self.renames.get(environment));
        if renames.is_none_or(|renames| renames.iter().next().is_none()) || self.renamed(environment, named.inspect().await?.state)?.1.is_empty() {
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

    pub async fn unlock(&self, environment: &Name, scope: &Scope) -> Result<Vec<Holder>, StateFailure> { self.environment(environment).take_over(scope).await }

    pub(crate) async fn stored(&self) -> Result<BTreeSet<Name>, StateFailure> { Ok(self.environments.stored().await?.iter().filter_map(|root| Name::try_new(root.filename()?).ok()).collect()) }

    pub(crate) async fn readers(&self, environment: &Name) -> Result<Option<Readers>, StateFailure> { self.environment(environment).readers().await }

    pub(crate) async fn share(&self, environment: &Name, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
        self.environment(environment).share::<Address, Snapshot>(readers, holder).await
    }

    pub(crate) async fn transfer(&self, environment: &Name, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        self.environment(environment).transfer::<Address, Snapshot>(&to.environment(environment), holder).await
    }

    fn environment(&self, name: &Name) -> Environment { Environment { root: self.environments.root.clone().join(name.as_ref()), ..self.environments.clone() } }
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

    pub async fn update<T, E>(&self, change: impl FnOnce(&mut Snapshot) -> Result<T, E>) -> Result<T, E>
    where E: From<StateFailure> {
        self.held
            .update(|state| {
                let mut draft = Snapshot::clone(&self.joined(state));
                let output = change(&mut draft)?;
                draft.store(state, (&self.scope, &self.outside))?;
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

    pub(crate) fn writes(&self, address: &impl Display) -> bool { self.scope.writes(address) }

    pub(crate) async fn require_parts(&self, scope: &Scope, expected: &BTreeMap<Address, Fingerprint>) -> Result<(), StateFailure> {
        self.held.require_current().await?;
        let current = self.state().parts(scope)?;
        let changed = current.keys().chain(expected.keys()).find(|part| current.get(*part) != expected.get(*part));
        changed.map_or(Ok(()), |part| Err(StateFailure::Changed { environment: self.environment.to_string(), address: part.to_string() }))
    }

    pub async fn require_current(&self) -> Result<(), StateFailure> { self.held.require_current().await }

    pub(crate) async fn retain(&self) -> Result<(), StateFailure> {
        self.held
            .update(|state| {
                let standing = state.iter().filter_map(|(address, part)| {
                    let request = part.records.get(address)?.standing.as_ref().filter(|_| matches!(address.segments(), [Segment::App(_), Segment::Release]) && self.scope.writes(address))?;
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

pub(crate) fn object(held: &Recorded, origin: &Origin) -> Result<Outputs, serde_json::Error> { Outputs::default().with(OBJECT, held)?.with(ORIGIN, origin) }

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

pub(crate) async fn local(host: &Host, project: &Project, document: &Document) -> Result<Snapshot, StateFailure> {
    ClaimStore::checkout(&host.home, &project.name).renaming(document).read(&literal!(Name, LOCAL)).await
}

pub(crate) fn environment() -> Address { Segment::Release.into() }

fn readdressed(value: Value, current: &impl Fn(&Address) -> Address) -> Value {
    let moved = |text: String| match text.parse::<Address>() {
        Ok(address)
            if let next = current(&address)
                && next != address =>
            next.to_string(),
        _ => text,
    };
    match value {
        Value::String(text) => Value::String(moved(text)),
        Value::Array(items) => items.into_iter().map(|item| readdressed(item, current)).collect(),
        Value::Object(fields) => fields.into_iter().map(|(field, held)| (moved(field.clone()), if field == ALIASES { held } else { readdressed(held, current) })).collect(),
        value => value,
    }
}

pub(crate) fn claimed(address: &Address) -> Address {
    match address.segments() {
        [Segment::Machine(_) | Segment::Network(_) | Segment::Zone(_), ..] | [] => address.clone(),
        [root, ..] => root.clone().into(),
    }
}

fn joined(beside: Snapshot, state: &zirbana_state::Snapshot<Address, Snapshot>, is_included: impl Fn(&Address) -> bool) -> Snapshot {
    let requests = state.releases().flat_map(|release| {
        release.addresses.iter().filter(|app| is_included(app)).filter_map(|app| Some((app.clone(), [release.values.get(&app.child(Segment::Release))?.records.values().next()?.standing.clone()?])))
    });
    let released = beside.released.into_iter().chain(grouped(requests)).collect();
    state.iter().filter(|(address, _)| is_included(address)).fold(Snapshot { released, ..beside }, |held, (_, part)| held.with(part.clone()))
}
