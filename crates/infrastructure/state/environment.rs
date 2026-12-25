use core::any::Any;
use core::fmt::{self, Display};
use core::future::ready;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::SignedDuration;
use object_store::UpdateVersion;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio::time::sleep;
use uuid::Uuid;

use crate::claim::{Claim, Holder, Scope};
use crate::encryption::{Readers, Seal, StateKey, Vault};
use crate::errors::StateFailure;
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
        if let Some((_, head)) = self.open().await? {
            return Ok(head.vault.map(|vault| vault.readers));
        }
        let Some(key) = &self.key else { return Ok(None) };
        let parent = Self { root: self.root.parent().unwrap_or_default(), ..self.clone() };
        for root in parent.stored().await? {
            let beside = Self { root, ..self.clone() }.open().await?.filter(|(_, head)| head.standing == Standing::Active);
            if let Some(vault) = beside.and_then(|(_, head)| head.vault).filter(|vault| vault.readers.shares(key)) {
                return Ok(Some(vault.readers));
            }
        }
        Ok(Some(key.readers().clone()))
    }

    async fn load<A: Address, V: Value>(
        &self,
        known: Option<(UpdateVersion, Head)>,
        written: &[Change<A, V>],
        included: impl Fn(&Claimed) -> bool,
    ) -> Result<Option<Loaded<A, V>>, StateFailure> {
        let (mut read, mut missed) = (BTreeMap::new(), None);
        let mut opened = if known.is_some() { known } else { self.open().await? };
        while let Some((version, head)) = opened {
            self.active(&head)?;
            let seal = Seal::of(head.vault.as_ref(), self.key.as_deref())?;
            let logs = head.claims.iter().filter(|held| included(held)).map(async |held| Ok::<_, StateFailure>((1..=self.entries(held.id).await?).map(|step| self.entry(held.id, step))));
            let entries = join_all(logs).await.into_iter().flatten_ok().collect::<Result<Vec<_>, _>>()?;
            let unread = entries.iter().filter(|key| !read.contains_key(*key)).cloned().collect::<Vec<_>>();
            let found = stream::iter(unread).map(|key| self.changes(key, &seal)).buffer_unordered(REQUESTS).try_collect::<Vec<_>>().await?;
            read.extend(found.into_iter().flatten());
            let checkpoint = self.changes(self.checkpoint(head.checkpoint), &seal).await?;
            let logged = entries.iter().map(|key| read.remove(key)).collect::<Option<Vec<_>>>();
            if let Some(((_, checkpoint), logged)) = checkpoint.zip(logged) {
                let state = Snapshot::replay(checkpoint.iter().chain(logged.iter().flatten()).chain(written));
                return Ok(Some(Loaded { version, head, seal, checkpoint, state }));
            }
            (missed.as_ref() != Some(&version)).ok_or_else(|| StateFailure::unread(&*self.store, &self.head(), "a record it names is missing"))?;
            missed = Some(version);
            opened = self.open().await?;
        }
        Ok(None)
    }

    async fn entries(&self, claim: Uuid) -> Result<u64, StateFailure> {
        let mut steps = self.store.list(&self.log(claim)).await?.iter().filter_map(|key| key.filename()?.parse::<u64>().ok()).collect::<Vec<_>>();
        steps.sort_unstable();
        Ok(steps.into_iter().zip(1..).take_while(|(step, expected)| step == expected).map(|(step, _)| step).last().unwrap_or(0))
    }

    async fn changes<A: Address, V: Value>(&self, key: Path, seal: &Seal) -> Result<Option<(Path, Vec<Change<A, V>>)>, StateFailure> {
        let Some(found) = self.store.read(&key).await? else { return Ok(None) };
        let opened = |sealed: &[u8]| decode(&*self.store, &key, &seal.open(&key, sealed).map_err(|reason| StateFailure::unread(&*self.store, &key, reason))?);
        let changes = if found.bytes == CLOSED { Vec::new() } else { opened(&found.bytes)? };
        Ok(Some((key, changes)))
    }

    pub(crate) async fn open(&self) -> Result<Option<(UpdateVersion, Head)>, StateFailure> {
        let (store, key) = (&*self.store, self.head());
        store.read(&key).await?.map(|found| Ok((found.version, decode(store, &key, &found.bytes)?))).transpose()
    }

    // --- [CLAIMS]

    pub async fn claim<A: Address, V: Value>(&self, scope: Scope, holder: &Holder) -> Result<Claim<A, V>, StateFailure> {
        let id = Uuid::new_v4();
        let presence = self.attend(id).await?;
        let opened = async {
            let admitted = self.admit(id, &scope, holder).await?;
            self.load(Some(admitted), &[], |held| held.id != id).await?.ok_or_else(|| self.ended())
        };
        match opened.await {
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
            let contested = head.claims.iter_mut().filter(|held| !held.ended && scope.contested(&held.scope).is_some()).collect::<Vec<_>>();
            if contested.is_empty() {
                break;
            }
            for held in contested {
                self.close(held).await?;
                ended.insert(held.id, held.holder.clone());
            }
            if self.replace(Some(&version), &mut head).await?.is_some() {
                break;
            }
        }
        Ok(ended.into_values().collect())
    }

    async fn admit(&self, id: Uuid, scope: &Scope, holder: &Holder) -> Result<(UpdateVersion, Head), StateFailure> {
        loop {
            let Some((version, mut head)) = self.open().await? else {
                self.initialize(true).await?;
                continue;
            };
            self.active(&head)?;
            if head.claims.iter().any(|held| held.id == id) {
                return Ok((version, head));
            }
            for held in head.claims.iter_mut().filter(|held| !held.ended) {
                if let Some(address) = scope.contested(&held.scope).map(str::to_owned) {
                    let refused = || StateFailure::Held { environment: self.name(), address, holder: Box::new(held.holder.clone()) };
                    self.is_abandoned(held.id, id).await?.ok_or_else(refused)?;
                    self.close(held).await?;
                }
            }
            head.claims.push(Claimed { id, ended: false, holder: holder.clone(), scope: scope.clone() });
            if let Some(version) = self.replace(Some(&version), &mut head).await? {
                return Ok((version, head));
            }
        }
    }

    async fn close(&self, held: &mut Claimed) -> Result<(), StateFailure> {
        let mut step = self.entries(held.id).await?.max(1);
        while put(&*self.store, &self.entry(held.id, step), None, &CLOSED).await?.is_none() {
            step += 1;
        }
        held.ended = true;
        Ok(())
    }

    pub(crate) async fn fold<A: Address, V: Value>(&self, claim: Uuid, written: &[Change<A, V>], readers: Option<&Readers>) -> Result<bool, StateFailure> {
        loop {
            let (listed, loaded) = tokio::join!(self.listed(), self.load(None, written, |held| held.ended));
            let Some(Loaded { version, head, seal, checkpoint: earlier, state }) = loaded?.filter(|loaded| loaded.head.is_held(claim)) else { return Ok(false) };
            let (vault, seal) = if readers.is_some() { Vault::create(readers.cloned())? } else { (head.vault.clone(), seal) };
            let (listed, changes) = (listed?, state.changes());
            let is_folded = readers.is_none() && serde_json::to_vec(&changes)? == serde_json::to_vec(&earlier)?;
            let checkpoint = if is_folded { head.checkpoint } else { self.save(&changes, &seal).await? };
            let claims = head.claims.iter().filter(|held| !held.ended && held.id != claim).cloned().collect();
            let mut next = Head { claims, checkpoint, vault, ..head };
            if self.replace(Some(&version), &mut next).await?.is_some() {
                self.sweep(listed, &next, claim).await;
                return Ok(true);
            }
        }
    }

    // --- [READERS]

    pub async fn share<A: Address, V: Value>(&self, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
        let is_reader = self.key.as_deref().is_some_and(|key| readers.shares(key));
        is_reader.ok_or_else(|| StateFailure::key("is not among the new readers. Add its public key, or change the readers with a key that stays"))?;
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
        match self.claim::<A, V>(Scope::everything(), holder).await {
            Ok(claim) =>
                if let Err(refused) = self.depart(&claim, to, holder).await {
                    drop(claim.release().await);
                    return Err(refused);
                },
            Err(StateFailure::Moved { .. }) => (),
            Err(refused) => return Err(refused),
        }
        self.arrive(to).await
    }

    async fn depart<A: Address, V: Value>(&self, claim: &Claim<A, V>, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        let Head { lineage: earlier, departures, .. } = loop {
            let (version, mut head) = self.open().await?.filter(|(_, head)| head.is_held(claim.id)).ok_or_else(|| self.ended())?;
            head.departures.push(claim.id);
            if self.replace(Some(&version), &mut head).await?.is_some() {
                break head;
            }
        };
        let (state, lineage) = (claim.state(), [&*earlier, &[claim.id]].concat());
        let readers = match &to.key {
            Some(key) => self.readers().await?.or(to.readers().await?).or_else(|| Some(key.readers().clone())),
            None => None,
        };
        let (vault, seal) = Vault::create(readers)?;
        to.initialize(false).await?;
        loop {
            let (version, head) = to.open().await?.ok_or_else(|| to.ended())?;
            let is_free = match &head.standing {
                Standing::Active => to.load::<A, V>(None, &[], |_| true).await?.is_some_and(|held| held.head.claims.iter().all(|held| held.ended) && held.state.is_empty()),
                Standing::Arriving { .. } => head.lineage.split_last().is_some_and(|(attempt, left)| *left == *earlier && departures.contains(attempt)),
                Standing::Moved { .. } => earlier.starts_with(&head.lineage),
            };
            is_free.ok_or_else(|| to.active(&head).err().unwrap_or_else(|| StateFailure::conflict(to, "already holds state")))?;
            let checkpoint = to.save(&state.changes(), &seal).await?;
            claim.require_current().await?;
            let standing = Standing::Arriving { from: self.to_string(), holder: holder.clone() };
            if to.replace(Some(&version), &mut Head { standing, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint, vault: vault.clone(), ..head }).await?.is_some() {
                break;
            }
        }
        while let Some((version, head)) = self.open().await?.filter(|(_, head)| head.lineage != lineage) {
            head.is_held(claim.id).ok_or_else(|| self.ended())?;
            let standing = Standing::Moved { to: to.to_string() };
            self.replace(Some(&version), &mut Head { standing, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint: Uuid::nil(), ..head }).await?;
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

    async fn initialize(&self, is_sealed: bool) -> Result<(), StateFailure> {
        if self.store.read(&self.head()).await?.is_none() {
            let (vault, seal) = Vault::create(if is_sealed { self.readers().await? } else { None })?;
            let checkpoint = Uuid::new_v4();
            let key = self.checkpoint(checkpoint);
            let empty = seal.seal(&key, b"[]".to_vec())?;
            let first = put(&*self.store, &key, None, &CLOSED).await?;
            let repeated = put(&*self.store, &key, None, &empty).await?;
            let replaced = put(&*self.store, &key, first.as_ref(), &empty).await?;
            let stale = put(&*self.store, &key, first.as_ref(), &CLOSED).await?;
            matches!((repeated, replaced, stale), (None, Some(_), None)).ok_or_else(|| StateFailure::Unconditional { store: self.store.to_string() })?;
            self.replace(None, &mut Head { generation: 0, standing: Standing::Active, lineage: vec![Uuid::new_v4()], departures: Vec::new(), claims: Vec::new(), checkpoint, vault }).await?;
        }
        Ok(())
    }

    async fn replace(&self, at: Option<&UpdateVersion>, next: &mut Head) -> Result<Option<UpdateVersion>, StateFailure> {
        next.generation += 1;
        Ok(put(&*self.store, &self.head(), at, &serde_json::to_vec(next)?.into()).await?)
    }

    async fn save<A: Address, V: Value>(&self, changes: &[Change<A, V>], seal: &Seal) -> Result<Uuid, StateFailure> {
        let id = Uuid::new_v4();
        let key = self.checkpoint(id);
        put(&*self.store, &key, None, &seal.seal(&key, serde_json::to_vec(changes)?)?).await?;
        Ok(id)
    }

    async fn listed(&self) -> Result<Vec<Path>, StateFailure> {
        let (checkpoints, claims) = (self.checkpoints(), self.claims());
        let (listed, logged) = tokio::join!(self.store.list(&checkpoints), self.store.list(&claims));
        Ok(listed?.into_iter().chain(logged?).collect())
    }

    async fn sweep(&self, listed: Vec<Path>, next: &Head, claim: Uuid) {
        let is_named = |key: &Path| *key == self.checkpoint(next.checkpoint) || next.claims.iter().any(|held| key.prefix_matches(&self.log(held.id)));
        let owner = |key: &Path| key.parent().filter(|_| key.filename() == Some(HELD))?.filename()?.parse().ok().filter(|owner| *owner != claim);
        let unused = stream::iter(listed.into_iter().filter(|key| !is_named(key))).filter_map(async |key| match owner(&key) {
            Some(owner) => self.is_abandoned(owner, claim).await.is_ok_and(|abandoned| abandoned).then_some(key),
            None => Some(key),
        });
        self.discard(unused.collect().await).await;
    }

    async fn discard(&self, keys: Vec<Path>) {
        let (checkpoints, logs) = keys.into_iter().partition::<Vec<_>, _>(|key| key.prefix_matches(&self.checkpoints()));
        let remove =
            async |batch: Vec<Path>| stream::iter(batch).map(async |key| self.store.remove(&key).await.is_ok()).buffer_unordered(REQUESTS).fold(true, |done, removed| ready(done && removed)).await;
        if remove(checkpoints).await {
            remove(logs).await;
        }
    }

    // --- [PRESENCE]

    async fn attend(&self, claim: Uuid) -> Result<Box<dyn Any + Send + Sync>, StateFailure> {
        let mark = self.mark(claim);
        if let Some(held) = self.store.hold(&mark).await? {
            return Ok(held);
        }
        let (store, lease) = (Arc::clone(&self.store), self.lease);
        let contents = Bytes::from(serde_json::to_vec(&lease)?);
        let mut version = put(&*store, &mark, None, &contents).await?.ok_or_else(|| self.ended())?;
        let mut renewing = JoinSet::new();
        renewing.spawn(async move {
            loop {
                sleep(lease / 3).await;
                match put(&*store, &mark, Some(&version), &contents).await {
                    Ok(Some(renewed)) => version = renewed,
                    Ok(None) => break,
                    Err(_) => (),
                }
            }
        });
        Ok(Box::new(renewing))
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
