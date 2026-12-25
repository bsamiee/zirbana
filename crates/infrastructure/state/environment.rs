use core::fmt::{self, Display};
use core::future::ready;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use jiff::SignedDuration;
use object_store::UpdateVersion;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

use crate::claim::{Claim, Holder, Presence, Scope};
use crate::encryption::{Readers, Seal, StateKey, Vault};
use crate::errors::{KeyFault, StateFailure};
use crate::records::{Address, Change, Snapshot, Value};
use crate::store::{Store, decode, put};

// --- [VALUES] --------------------------------------------------------------------------

const CLOSED: Bytes = Bytes::from_static(b"closed");

const HEAD: &str = "head";

const HELD: &str = "held";

const REQUESTS: usize = 32;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Environment {
    pub store: Arc<dyn Store>,
    pub root: Path,
    pub key: Option<Arc<StateKey>> = None,
    pub lease: Duration = Duration::from_secs(60),
}

impl Display for Environment {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "`{}` of {}", self.root, self.store) }
}

#[derive(Debug)]
pub struct Inspection<A, V> {
    pub state: Snapshot<A, V>,
    pub claims: Vec<(Holder, Scope)>,
    pub readers: Option<Readers>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    generation: u64,
    standing: Standing,
    lineage: Vec<Uuid>,
    departures: Vec<Uuid>,
    claims: Vec<Claimed>,
    checkpoint: Uuid,
    vault: Option<Vault>,
}

impl Head {
    pub(crate) fn is_held(&self, claim: Uuid) -> bool { self.claims.iter().any(|held| held.id == claim && !held.ended) }

    fn is_plain(&self) -> bool { self.vault.is_none() && self.standing == Standing::Active }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum Standing {
    Active,
    Arriving { from: String, holder: Holder },
    Moved { to: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claimed {
    id: Uuid,
    ended: bool,
    holder: Holder,
    scope: Scope,
}

struct Loaded<A, V> {
    version: UpdateVersion,
    head: Head,
    seal: Seal,
    checkpoint: Vec<Change<A, V>>,
    state: Snapshot<A, V>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Environment {
    // --- [READS]

    pub async fn inspect<A: Address, V: Value>(&self) -> Result<Inspection<A, V>, StateFailure> {
        let loaded = self.load(None, &[], |_| true).await?;
        Ok(loaded.map_or_else(
            || Inspection { state: Snapshot::default(), claims: Vec::new(), readers: None },
            |Loaded { head, state, .. }| {
                let claims = head.claims.into_iter().filter(|held| !held.ended).map(|held| (held.holder, held.scope)).collect();
                Inspection { state, claims, readers: head.vault.map(|vault| vault.readers) }
            },
        ))
    }

    pub async fn stored(&self) -> Result<BTreeSet<Path>, StateFailure> {
        let listed = self.store.list(&self.root).await?;
        Ok(listed.iter().filter(|key| key.filename() == Some(HEAD)).filter_map(Path::parent).collect())
    }

    pub async fn readers(&self) -> Result<Option<Readers>, StateFailure> {
        match self.open().await? {
            Some((_, head)) if !head.is_plain() => head.vault.map(|vault| vault.proven(self.key.as_deref())).transpose(),
            _ => self.inherited().await,
        }
    }

    async fn inherited(&self) -> Result<Option<Readers>, StateFailure> {
        let Some(key) = &self.key else { return Ok(None) };
        let parent = Self { root: self.root.parent().unwrap_or_default(), ..self.clone() };
        let beside = stream::iter(parent.stored().await?).map(async |root| Self { root, ..self.clone() }.open().await).buffered(REQUESTS);
        let shared = |(_, head): (UpdateVersion, Head)| head.vault.filter(|vault| head.standing == Standing::Active && vault.readers.shares(key)).map(|vault| vault.proven(Some(key))).transpose();
        let mut opened = pin!(beside.try_filter_map(|opened| ready(opened.map_or(Ok(None), shared))));
        Ok(Some(opened.try_next().await?.unwrap_or_else(|| key.readers().clone())))
    }

    async fn load<A: Address, V: Value>(&self, known: Option<(UpdateVersion, Head)>, written: &[Change<A, V>], included: impl Fn(&Claimed) -> bool) -> Result<Option<Loaded<A, V>>, StateFailure> {
        let mut opened = if known.is_some() { known } else { self.open().await? };
        while let Some((version, head)) = opened {
            self.active(&head)?;
            let seal = Seal::of(head.vault.as_ref(), self.key.as_deref())?;
            let logs = head.claims.iter().filter(|held| included(held)).map(|held| held.id).collect::<Vec<_>>();
            let reading = async {
                let listed = if logs.is_empty() { Vec::new() } else { self.store.list(&self.claims()).await? };
                let entries = logs.iter().flat_map(|claim| (1..=self.steps(&listed, *claim)).map(move |step| self.entry(*claim, step))).collect::<Vec<_>>();
                let read = stream::iter(entries).map(|key| self.changes(key, &seal)).buffered(REQUESTS).try_collect::<Vec<_>>().await?;
                Ok::<_, StateFailure>(read.into_iter().collect::<Option<Vec<Vec<Change<A, V>>>>>())
            };
            let (folded, entries) = tokio::join!(self.changes(self.checkpoint(head.checkpoint), &seal), reading);
            let found = folded?.zip(entries?);
            let next = if found.is_some() && logs.is_empty() { None } else { self.open().await? };
            let is_standing = logs.iter().all(|claim| next.iter().any(|(_, current)| current.claims.iter().any(|held| held.id == *claim)));
            if let Some((checkpoint, logged)) = found.filter(|_| is_standing) {
                let state = Snapshot::replay(checkpoint.iter().chain(logged.iter().flatten()).chain(written));
                return Ok(Some(Loaded { version, head, seal, checkpoint, state }));
            }
            next.as_ref().is_none_or(|(current, _)| *current != version).ok_or_else(|| StateFailure::altered(format_args!("a record that `{}` of {} names", self.head(), self.store)))?;
            opened = next;
        }
        Ok(None)
    }

    fn steps(&self, listed: &[Path], claim: Uuid) -> u64 {
        let log = self.log(claim);
        listed.iter().filter(|key| key.prefix_matches(&log)).filter_map(|key| key.filename()?.parse().ok()).max().unwrap_or(0)
    }

    async fn changes<A: Address, V: Value>(&self, key: Path, seal: &Seal) -> Result<Option<Vec<Change<A, V>>>, StateFailure> {
        let Some(found) = self.store.read(&key).await? else { return Ok(None) };
        if found.bytes == CLOSED { Ok(Some(Vec::new())) } else { decode(&*self.store, &key, &seal.open(&key, &found.bytes)?).map(Some) }
    }

    pub(crate) async fn open(&self) -> Result<Option<(UpdateVersion, Head)>, StateFailure> {
        let (store, key) = (&*self.store, self.head());
        store.read(&key).await?.map(|found| Ok((found.version, decode(store, &key, &found.bytes)?))).transpose()
    }

    // --- [CLAIMS]

    pub(crate) async fn require_held(&self, claim: Uuid) -> Result<(), StateFailure> { self.open().await?.is_some_and(|(_, head)| head.is_held(claim)).ok_or_else(|| self.ended()) }

    pub async fn claim<A: Address, V: Value>(&self, scope: Scope, holder: &Holder) -> Result<Claim<A, V>, StateFailure> {
        let id = Uuid::new_v4();
        let (presence, opened) = tokio::join!(self.attend(id), self.open());
        let presence = presence?;
        match Box::pin(async { self.admit(id, &scope, holder, opened?).await }).await {
            Ok(Loaded { state, seal, .. }) => Ok(Claim::new(self.clone(), id, scope, (state, seal), presence)),
            Err(refused) => {
                drop(self.store.remove(&self.mark(id)).await);
                Err(refused)
            }
        }
    }

    pub async fn take_over(&self, scope: &Scope) -> Result<Vec<Holder>, StateFailure> {
        let mut ended = BTreeMap::new();
        while let Some((version, mut head)) = self.open().await? {
            let mut contested = head.claims.iter_mut().filter(|held| !held.ended && scope.contested(&held.scope).is_some()).collect::<Vec<_>>();
            if contested.is_empty() {
                break;
            }
            join_all(contested.iter_mut().map(|held| self.close(held))).await.into_iter().collect::<Result<(), _>>()?;
            ended.extend(contested.iter().map(|held| (held.id, held.holder.clone())));
            if self.replace(Some(&version), &mut head).await?.is_some() {
                break;
            }
        }
        Ok(ended.into_values().collect())
    }

    async fn admit<A: Address, V: Value>(&self, id: Uuid, scope: &Scope, holder: &Holder, mut opened: Option<(UpdateVersion, Head)>) -> Result<Loaded<A, V>, StateFailure> {
        loop {
            let Some((version, mut head)) = opened else {
                self.initialize(self.inherited().await?).await?;
                opened = self.open().await?;
                continue;
            };
            if self.key.is_some() && head.is_plain() {
                opened = self.encrypted::<A, V>(holder).await?;
                continue;
            }
            self.active(&head)?;
            for held in head.claims.iter_mut().filter(|held| held.id != id) {
                if let Some(refused) = self.refusal(scope, held) {
                    self.is_abandoned(held.id, id).await?.ok_or(refused)?;
                    self.close(held).await?;
                }
            }
            let loading = self.load(Some((version.clone(), head.clone())), &[], |held| held.id != id);
            let admitting = async {
                if head.claims.iter().any(|held| held.id == id) {
                    return Ok(true);
                }
                head.claims.push(Claimed { id, ended: false, holder: holder.clone(), scope: scope.clone() });
                Ok::<_, StateFailure>(self.replace(Some(&version), &mut head).await?.is_some())
            };
            let (admitted, loaded) = tokio::join!(admitting, loading);
            if admitted? {
                if loaded.is_err() {
                    drop(self.fold::<A, V>(id, &[], None).await);
                }
                return loaded?.ok_or_else(|| self.ended());
            }
            opened = self.open().await?;
        }
    }

    fn refusal(&self, scope: &Scope, held: &Claimed) -> Option<StateFailure> {
        let contested = scope.contested(&held.scope).filter(|_| !held.ended)?;
        let address = (!contested.is_empty()).then(|| contested.to_owned());
        Some(StateFailure::Held { environment: self.name(), address, holder: Box::new(held.holder.clone()) })
    }

    async fn close(&self, held: &mut Claimed) -> Result<(), StateFailure> {
        let mut step = self.steps(&self.store.list(&self.log(held.id)).await?, held.id).max(1);
        while put(&*self.store, &self.entry(held.id, step), None, &CLOSED).await?.is_none() {
            step += 1;
        }
        held.ended = true;
        Ok(())
    }

    pub(crate) async fn fold<A: Address, V: Value>(&self, claim: Uuid, written: &[Change<A, V>], readers: Option<&Readers>) -> Result<bool, StateFailure> {
        loop {
            let merging = async {
                let Some(opened) = self.open().await?.filter(|(_, head)| head.is_held(claim)) else { return Ok(None) };
                if written.is_empty() && readers.is_none() && opened.1.claims.iter().all(|held| !held.ended) {
                    return Ok(Some(opened));
                }
                let loaded = self.load(Some(opened), written, |held| held.ended).await?.filter(|loaded| loaded.head.is_held(claim));
                let Some(Loaded { version, head, seal, checkpoint: earlier, state }) = loaded else { return Ok(None) };
                let (vault, seal) = if readers.is_some() { Vault::create(readers.cloned())? } else { (head.vault.clone(), seal) };
                let contents = serde_json::to_vec(&state.changes())?;
                let is_folded = readers.is_none() && contents == serde_json::to_vec(&earlier)?;
                let checkpoint = if is_folded { head.checkpoint } else { self.save(contents, &seal).await? };
                Ok::<_, StateFailure>(Some((version, Head { checkpoint, vault, ..head })))
            };
            let (listed, merged) = tokio::join!(self.listed(), merging);
            let Some((version, mut next)) = merged? else { return Ok(false) };
            next.claims.retain(|held| !held.ended && held.id != claim);
            if self.replace(Some(&version), &mut next).await?.is_some() {
                self.sweep(listed.unwrap_or_default(), &next, claim).await;
                return Ok(true);
            }
        }
    }

    // --- [READERS]

    pub async fn share<A: Address, V: Value>(&self, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
        let is_reader = self.key.as_deref().is_some_and(|key| readers.shares(key));
        is_reader.ok_or_else(|| StateFailure::Key(KeyFault::Departing))?;
        self.reseal::<A, V>(readers, holder).await
    }

    async fn encrypted<A: Address, V: Value>(&self, holder: &Holder) -> Result<Option<(UpdateVersion, Head)>, StateFailure> {
        let (plain, readers) = (Self { key: None, ..self.clone() }, self.inherited().await?);
        let sealing = OptionFuture::from(readers.as_ref().map(|readers| Box::pin(plain.reseal::<A, V>(readers, holder)))).await;
        let opened = self.open().await?;
        match sealing {
            Some(Err(refused)) if opened.as_ref().is_some_and(|(_, head)| head.is_plain()) => Err(refused),
            _ => Ok(opened),
        }
    }

    async fn reseal<A: Address, V: Value>(&self, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
        let claim = self.claim::<A, V>(Scope::everything(), holder).await?;
        let shared = claim.fold(Some(readers)).await;
        if shared.is_err() {
            drop(claim.release().await);
        }
        let is_shared = shared? || self.open().await?.is_some_and(|(_, head)| head.vault.is_some_and(|vault| vault.readers == *readers));
        is_shared.ok_or_else(|| self.ended())
    }

    // --- [TRANSFERS]

    pub async fn transfer<A: Address, V: Value>(&self, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        let is_plain = self.open().await?.is_some_and(|(_, head)| head.is_plain());
        let origin = Self { key: self.key.clone().filter(|_| !is_plain), ..self.clone() };
        match origin.claim::<A, V>(Scope::everything(), holder).await {
            Ok(claim) =>
                if let Err(refused) = Box::pin(self.depart(&claim, to, holder)).await {
                    drop(claim.release().await);
                    return Err(refused);
                },
            Err(StateFailure::Moved { .. }) => (),
            Err(refused) => return Err(refused),
        }
        self.arrive(to).await
    }

    async fn depart<A: Address, V: Value>(&self, claim: &Claim<A, V>, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        let Head { lineage: earlier, departures, vault: sealed, .. } = loop {
            let (version, mut head) = self.open().await?.filter(|(_, head)| head.is_held(claim.id)).ok_or_else(|| self.ended())?;
            head.departures.push(claim.id);
            if self.replace(Some(&version), &mut head).await?.is_some() {
                break head;
            }
        };
        let lineage = [&*earlier, &[claim.id]].concat();
        let readers = match &to.key {
            Some(key) => {
                let known = [sealed.map(|vault| vault.proven(self.key.as_deref())).transpose()?, to.readers().await?];
                Some(known.into_iter().flatten().find(|readers| readers.shares(key)).unwrap_or_else(|| key.readers().clone()))
            }
            None => None,
        };
        let ((vault, seal), contents) = (Vault::create(readers.clone())?, serde_json::to_vec(&claim.state().changes())?);
        loop {
            let Some((version, head)) = to.open().await? else {
                to.initialize(readers.clone()).await?;
                continue;
            };
            let is_free = match &head.standing {
                Standing::Active => {
                    head.claims.iter().find_map(|held| to.refusal(&Scope::everything(), held)).map_or(Ok(()), Err)?;
                    to.load::<A, V>(Some((version.clone(), head.clone())), &[], |_| true).await?.is_some_and(|found| found.state.is_empty())
                }
                Standing::Arriving { .. } => head.lineage.split_last().is_some_and(|(attempt, left)| *left == *earlier && departures.contains(attempt)),
                Standing::Moved { .. } => earlier.starts_with(&head.lineage),
            };
            is_free.ok_or_else(|| to.active(&head).err().unwrap_or_else(|| StateFailure::conflict(to, "already holds state")))?;
            let checkpoint = to.save(contents.clone(), &seal).await?;
            let standing = Standing::Arriving { from: self.to_string(), holder: holder.clone() };
            if to.replace(Some(&version), &mut Head { standing, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint, vault: vault.clone(), ..head }).await?.is_some() {
                break;
            }
        }
        while let Some((version, head)) = self.open().await?.filter(|(_, head)| head.lineage != lineage) {
            head.is_held(claim.id).ok_or_else(|| self.ended())?;
            let standing = Standing::Moved { to: to.to_string() };
            if self.replace(Some(&version), &mut Head { standing, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint: Uuid::nil(), ..head }).await?.is_some() {
                break;
            }
        }
        Ok(())
    }

    async fn arrive(&self, to: &Self) -> Result<(), StateFailure> {
        while let Some((version, mut head)) = self.open().await?.filter(|(_, head)| matches!(head.standing, Standing::Moved { .. })) {
            match to.open().await?.filter(|(_, arrived)| arrived.lineage == head.lineage) {
                None => return self.active(&head),
                Some((at, arriving @ Head { standing: Standing::Arriving { .. }, .. })) => drop(to.replace(Some(&at), &mut Head { standing: Standing::Active, ..arriving }).await?),
                Some(_) => {
                    let listed = self.listed().await?;
                    if self.replace(Some(&version), &mut head).await?.is_some() {
                        self.discard(listed).await;
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    // --- [WRITES]

    async fn initialize(&self, readers: Option<Readers>) -> Result<(), StateFailure> {
        let (vault, seal) = Vault::create(readers)?;
        let checkpoint = Uuid::new_v4();
        let key = self.checkpoint(checkpoint);
        let empty = seal.seal(&key, b"[]".to_vec())?;
        let proving = async {
            let first = put(&*self.store, &key, None, &CLOSED).await?;
            let repeated = put(&*self.store, &key, None, &empty).await?;
            let replaced = put(&*self.store, &key, first.as_ref(), &empty).await?;
            let stale = put(&*self.store, &key, first.as_ref(), &CLOSED).await?;
            Ok::<_, StateFailure>(matches!((repeated, replaced, stale), (None, Some(_), None)))
        };
        let proven = proving.await;
        let is_conditional = matches!(proven, Ok(true)) || self.open().await?.is_some() || proven?;
        is_conditional.ok_or_else(|| StateFailure::Unconditional { store: self.store.to_string() })?;
        self.replace(None, &mut Head { generation: 0, standing: Standing::Active, lineage: vec![Uuid::new_v4()], departures: Vec::new(), claims: Vec::new(), checkpoint, vault }).await?;
        Ok(())
    }

    async fn replace(&self, at: Option<&UpdateVersion>, next: &mut Head) -> Result<Option<UpdateVersion>, StateFailure> {
        next.generation += 1;
        Ok(put(&*self.store, &self.head(), at, &serde_json::to_vec(next)?.into()).await?)
    }

    async fn save(&self, contents: Vec<u8>, seal: &Seal) -> Result<Uuid, StateFailure> {
        let id = Uuid::new_v4();
        let key = self.checkpoint(id);
        put(&*self.store, &key, None, &seal.seal(&key, contents)?).await?;
        Ok(id)
    }

    async fn listed(&self) -> Result<Vec<Path>, StateFailure> {
        let (checkpoints, claims) = (self.checkpoints(), self.claims());
        let listed = self.store.list(&self.root).await?;
        Ok(listed.into_iter().filter(|key| key.prefix_matches(&checkpoints) || key.prefix_matches(&claims)).collect())
    }

    async fn sweep(&self, listed: Vec<Path>, next: &Head, claim: Uuid) {
        let is_named = |key: &Path| *key == self.checkpoint(next.checkpoint) || next.claims.iter().any(|held| key.prefix_matches(&self.log(held.id)));
        let owner = |key: &Path| key.parent().filter(|_| key.filename() == Some(HELD))?.filename()?.parse().ok().filter(|owner| *owner != claim);
        let unused = stream::iter(listed.into_iter().filter(|key| !is_named(key))).map(async |key| match owner(&key) {
            Some(owner) => self.is_abandoned(owner, claim).await.is_ok_and(|abandoned| abandoned).then_some(key),
            None => Some(key),
        });
        self.discard(unused.buffer_unordered(REQUESTS).filter_map(ready).collect().await).await;
    }

    async fn discard(&self, keys: Vec<Path>) { stream::iter(keys).for_each_concurrent(REQUESTS, async |key| drop(self.store.remove(&key).await)).await; }

    // --- [PRESENCE]

    async fn attend(&self, claim: Uuid) -> Result<Presence, StateFailure> {
        let mark = self.mark(claim);
        if let Some(held) = self.store.hold(&mark).await? {
            return Ok(Presence::new(held, None));
        }
        let (renewals, renewed) = watch::channel(Instant::now());
        let (store, lease) = (Arc::clone(&self.store), self.lease);
        let contents = Bytes::from(serde_json::to_vec(&lease)?);
        let mut version = put(&*store, &mark, None, &contents).await?.ok_or_else(|| self.ended())?;
        let mut renewing = JoinSet::new();
        renewing.spawn(async move {
            loop {
                sleep(lease / 3).await;
                let asked = Instant::now();
                match timeout(lease / 6, put(&*store, &mark, Some(&version), &contents)).await {
                    Ok(Ok(Some(next))) => {
                        version = next;
                        renewals.send_replace(asked);
                    }
                    Ok(Ok(None)) => break,
                    Ok(Err(_)) | Err(_) => (),
                }
            }
        });
        Ok(Presence::new(Box::new(renewing), Some(renewed)))
    }

    async fn is_abandoned(&self, theirs: Uuid, ours: Uuid) -> Result<bool, StateFailure> {
        let (theirs, ours) = (self.mark(theirs), self.mark(ours));
        if let Some(held) = self.store.is_held(&theirs).await? {
            return Ok(!held);
        }
        let (held, now) = tokio::join!(self.store.read(&theirs), self.store.read(&ours));
        let now = now?.ok_or_else(|| self.ended())?.modified;
        held?.map_or(Ok(true), |held| {
            let lease = decode::<Duration>(&*self.store, &theirs, &held.bytes)?;
            Ok(now.duration_since(held.modified) > SignedDuration::try_from(lease).unwrap_or(SignedDuration::MAX))
        })
    }

    // --- [NAMES]

    pub(crate) fn name(&self) -> String { self.root.filename().unwrap_or_default().to_owned() }

    pub(crate) fn ended(&self) -> StateFailure { StateFailure::Ended { environment: self.name() } }

    pub(crate) fn entry(&self, claim: Uuid, step: u64) -> Path { self.log(claim).join(step.to_string()) }

    fn active(&self, head: &Head) -> Result<(), StateFailure> {
        match &head.standing {
            Standing::Active => Ok(()),
            Standing::Arriving { from, holder } => Err(StateFailure::Arriving { environment: self.name(), from: from.clone(), holder: Box::new(holder.clone()) }),
            Standing::Moved { to } => Err(StateFailure::Moved { environment: self.name(), to: to.clone() }),
        }
    }

    fn head(&self) -> Path { self.root.clone().join(HEAD) }

    fn checkpoints(&self) -> Path { self.root.clone().join("checkpoints") }

    fn checkpoint(&self, id: Uuid) -> Path { self.checkpoints().join(id.to_string()) }

    fn claims(&self) -> Path { self.root.clone().join("claims") }

    fn log(&self, claim: Uuid) -> Path { self.claims().join(claim.to_string()) }

    fn mark(&self, claim: Uuid) -> Path { self.log(claim).join(HELD) }
}
