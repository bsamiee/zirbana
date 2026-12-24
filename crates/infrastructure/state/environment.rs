use core::any::Any;
use core::fmt::{self, Display};
use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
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

const HELD: &str = "held";

const READS: usize = 32;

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
    Arriving { from: String, transfer: Uuid },
    Moved { to: String, transfer: Uuid },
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
    state: Snapshot<A, V>,
    is_folded: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Environment {
    // --- [READS]

    pub async fn inspect<A: Address, V: Value>(&self) -> Result<Inspection<A, V>, StateFailure> {
        let loaded = self.load(|_| true).await?;
        Ok(loaded.map_or_else(
            || Inspection { state: Snapshot::default(), claims: Vec::new(), readers: None },
            |Loaded { head, state, .. }| {
                let claims = head.claims.into_iter().filter(|held| !held.ended).map(|held| (held.holder, held.scope)).collect();
                Inspection { state, claims, readers: head.vault.map(|vault| vault.readers) }
            },
        ))
    }

    async fn load<A: Address, V: Value>(&self, included: impl Fn(&Claimed) -> bool) -> Result<Option<Loaded<A, V>>, StateFailure> {
        let (mut read, mut missed) = (BTreeMap::new(), None);
        while let Some((version, head)) = self.open().await? {
            self.active(&head)?;
            let seal = Seal::of(head.vault.as_ref(), self.key.as_deref())?;
            let logs = head.claims.iter().filter(|held| included(held)).map(async |held| Ok::<_, StateFailure>((1..=self.entries(held.id).await?).map(|step| self.entry(held.id, step))));
            let logs = join_all(logs).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let entries = logs.into_iter().flatten().collect::<Vec<_>>();
            let unread = entries.iter().filter(|key| !read.contains_key(*key)).cloned().collect::<Vec<_>>();
            let found = stream::iter(unread).map(|key| self.changes(key, &seal)).buffer_unordered(READS).try_collect::<Vec<_>>().await?;
            read.extend(found.into_iter().flatten());
            let checkpoint = self.changes(self.checkpoint(head.checkpoint), &seal).await?.map(|(_, changes)| changes);
            if let Some(changes) = iter::once(checkpoint).chain(entries.iter().map(|key| read.remove(key))).collect::<Option<Vec<_>>>() {
                return Ok(Some(Loaded { version, head, seal, state: Snapshot::replay(changes.into_iter().flatten()), is_folded: entries.is_empty() }));
            }
            (missed.as_ref() != Some(&version)).ok_or_else(|| StateFailure::unread(&*self.store, &self.head(), "a record it names is missing"))?;
            missed = Some(version);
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
        let changes = if found.bytes == CLOSED { Vec::new() } else { decode(&*self.store, &key, &seal.open(&key, &found.bytes)?)? };
        Ok(Some((key, changes)))
    }

    pub(crate) async fn open(&self) -> Result<Option<(UpdateVersion, Head)>, StateFailure> {
        let (store, key) = (&*self.store, self.head());
        store.read(&key).await?.map(|found| Ok((found.version, decode(store, &key, &found.bytes)?))).transpose()
    }

    // --- [CLAIMS]

    pub async fn claim<A: Address, V: Value>(&self, scope: Scope, holder: &Holder) -> Result<Claim<A, V>, StateFailure> {
        let id = Uuid::new_v4();
        self.initialize(self.key.as_deref().map(StateKey::readers)).await?;
        let presence = self.attend(id).await?;
        let opened = async {
            self.admit(id, &scope, holder).await?;
            self.load::<A, V>(|held| held.ended).await?.ok_or_else(|| self.ended())
        };
        match opened.await {
            Ok(Loaded { state, seal, .. }) => Ok(Claim::new(self.clone(), id, scope, (&state, seal), presence)),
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
            if self.replace(Some(&version), &mut head).await? {
                break;
            }
        }
        Ok(ended.into_values().collect())
    }

    async fn admit(&self, id: Uuid, scope: &Scope, holder: &Holder) -> Result<(), StateFailure> {
        loop {
            let (version, mut head) = self.open().await?.ok_or_else(|| self.ended())?;
            self.active(&head)?;
            if head.claims.iter().any(|held| held.id == id) {
                return Ok(());
            }
            for held in head.claims.iter_mut().filter(|held| !held.ended) {
                if let Some(address) = scope.contested(&held.scope).map(str::to_owned) {
                    let refused = || StateFailure::Held { environment: self.name(), address, holder: Box::new(held.holder.clone()) };
                    self.is_abandoned(held.id, id).await?.ok_or_else(refused)?;
                    self.close(held).await?;
                }
            }
            head.claims.push(Claimed { id, ended: false, holder: holder.clone(), scope: scope.clone() });
            if self.replace(Some(&version), &mut head).await? {
                return Ok(());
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

    pub(crate) async fn fold<A: Address, V: Value>(&self, claim: Uuid, readers: Option<&Readers>) -> Result<bool, StateFailure> {
        let fresh = readers.cloned().map(Vault::create).transpose()?;
        let is_done = |held: &Claimed| held.ended || held.id == claim;
        while let Some(Loaded { version, head, seal, state, is_folded }) = self.load::<A, V>(is_done).await? {
            if !head.is_held(claim) {
                return Ok(false);
            }
            let (vault, seal) = fresh.as_ref().map_or((head.vault.as_ref(), &seal), |(vault, seal)| (Some(vault), seal));
            let listed = self.listed().await?;
            let checkpoint = if is_folded && fresh.is_none() { head.checkpoint } else { self.save(&state, seal).await? };
            let claims = head.claims.iter().filter(|held| !is_done(held)).cloned().collect();
            let mut next = Head { claims, checkpoint, vault: vault.cloned(), ..head.clone() };
            if self.replace(Some(&version), &mut next).await? {
                self.sweep(listed, &[&head, &next], claim).await;
                return Ok(true);
            }
        }
        Ok(false)
    }

    // --- [READERS]

    pub async fn share<A: Address, V: Value>(&self, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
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
                if let Err(refused) = self.depart(&claim, to).await {
                    drop(claim.release().await);
                    return Err(refused);
                },
            Err(StateFailure::Moved { to: held, .. }) if held == to.to_string() => (),
            Err(refused) => return Err(refused),
        }
        self.arrive(to).await
    }

    async fn depart<A: Address, V: Value>(&self, claim: &Claim<A, V>, to: &Self) -> Result<(), StateFailure> {
        let (from, transfer, state) = (self.to_string(), claim.id, claim.state());
        let readers = self.open().await?.and_then(|(_, head)| head.vault).map(|vault| vault.readers).or_else(|| to.key.as_deref().map(StateKey::readers).cloned());
        let (vault, seal) = readers.map(Vault::create).transpose()?.unzip();
        to.initialize(None).await?;
        loop {
            let (version, head) = to.open().await?.ok_or_else(|| to.ended())?;
            let is_free = match &head.standing {
                Standing::Arriving { from: origin, .. } => *origin == from,
                Standing::Moved { .. } => true,
                Standing::Active => to.load::<A, V>(|_| true).await?.is_some_and(|held| held.head.claims.iter().all(|held| held.ended) && held.state.is_empty()),
            };
            is_free.ok_or_else(|| StateFailure::conflict(to, "already holds state"))?;
            let checkpoint = to.save(&state, seal.as_ref().unwrap_or(&Seal::default())).await?;
            claim.require_current().await?;
            let mut next = Head { standing: Standing::Arriving { from: from.clone(), transfer }, claims: Vec::new(), checkpoint, vault: vault.clone(), ..head };
            if to.replace(Some(&version), &mut next).await? {
                break;
            }
        }
        while let Some((version, head)) = self.open().await?.filter(|(_, head)| !matches!(head.standing, Standing::Moved { transfer: moved, .. } if moved == transfer)) {
            head.is_held(transfer).ok_or_else(|| self.ended())?;
            self.replace(Some(&version), &mut Head { standing: Standing::Moved { to: to.to_string(), transfer }, claims: Vec::new(), checkpoint: Uuid::nil(), ..head }).await?;
        }
        Ok(())
    }

    async fn arrive(&self, to: &Self) -> Result<(), StateFailure> {
        let moved = async || Ok::<_, StateFailure>(self.open().await?.and_then(|(version, head)| if let Standing::Moved { transfer, .. } = head.standing { Some((version, head, transfer)) } else { None }));
        let Some((_, _, transfer)) = moved().await? else { return Ok(()) };
        while let Some((version, head)) = to.open().await?.filter(|(_, head)| matches!(head.standing, Standing::Arriving { transfer: arriving, .. } if arriving == transfer)) {
            to.replace(Some(&version), &mut Head { standing: Standing::Active, ..head }).await?;
        }
        while let Some((version, mut head, _)) = moved().await?.filter(|(_, _, held)| *held == transfer) {
            let listed = self.listed().await?;
            if self.replace(Some(&version), &mut head).await? {
                join_all(listed.iter().map(|key| self.store.remove(key))).await;
                break;
            }
        }
        Ok(())
    }

    // --- [WRITES]

    async fn initialize(&self, readers: Option<&Readers>) -> Result<(), StateFailure> {
        if self.store.read(&self.head()).await?.is_none() {
            let (vault, seal) = readers.cloned().map(Vault::create).transpose()?.unzip();
            let checkpoint = Uuid::new_v4();
            let key = self.checkpoint(checkpoint);
            let empty = seal.unwrap_or_default().seal(&key, b"[]".to_vec())?;
            let first = put(&*self.store, &key, None, &CLOSED).await?;
            let repeated = put(&*self.store, &key, None, &empty).await?;
            let replaced = put(&*self.store, &key, first.as_ref(), &empty).await?;
            let stale = put(&*self.store, &key, first.as_ref(), &CLOSED).await?;
            matches!((repeated, replaced, stale), (None, Some(_), None)).ok_or_else(|| StateFailure::Unconditional { store: self.store.to_string() })?;
            self.replace(None, &mut Head { generation: 0, standing: Standing::Active, claims: Vec::new(), checkpoint, vault }).await?;
        }
        Ok(())
    }

    async fn replace(&self, at: Option<&UpdateVersion>, next: &mut Head) -> Result<bool, StateFailure> {
        next.generation += 1;
        Ok(put(&*self.store, &self.head(), at, &serde_json::to_vec(next)?.into()).await?.is_some())
    }

    async fn save<A: Address, V: Value>(&self, state: &Snapshot<A, V>, seal: &Seal) -> Result<Uuid, StateFailure> {
        let id = Uuid::new_v4();
        let key = self.checkpoint(id);
        put(&*self.store, &key, None, &seal.seal(&key, serde_json::to_vec(&state.changes())?)?).await?;
        Ok(id)
    }

    async fn listed(&self) -> Result<Vec<Path>, StateFailure> {
        let mut listed = self.store.list(&self.checkpoints()).await?;
        listed.extend(self.store.list(&self.claims()).await?);
        Ok(listed)
    }

    async fn sweep(&self, listed: Vec<Path>, heads: &[&Head], claim: Uuid) {
        let is_named = |key: &Path| heads.iter().any(|head| *key == self.checkpoint(head.checkpoint) || head.claims.iter().any(|held| key.prefix_matches(&self.log(held.id))));
        let (checkpoints, logs): (Vec<_>, Vec<_>) = listed.into_iter().filter(|key| !is_named(key)).partition(|key| key.prefix_matches(&self.checkpoints()));
        let superseded = join_all(checkpoints.iter().map(|key| self.store.remove(key))).await;
        if superseded.iter().all(Result::is_ok) {
            join_all(logs.iter().map(async |key| {
                let mark = key.filename().is_some_and(|name| name == HELD);
                let owner = key.parts().nth_back(1).and_then(|id| id.as_ref().parse().ok());
                match owner.filter(|_| mark) {
                    Some(owner) if !self.is_abandoned(owner, claim).await.unwrap_or(false) => Ok(()),
                    _ => self.store.remove(key).await,
                }
            }))
            .await;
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
            Standing::Arriving { from, .. } => Err(StateFailure::conflict(self, format_args!("is still arriving from {from}"))),
            Standing::Moved { to, .. } => Err(StateFailure::Moved { environment: self.name(), to: to.clone() }),
        }
    }

    fn head(&self) -> Path { self.root.clone().join("head") }

    fn checkpoints(&self) -> Path { self.root.clone().join("checkpoints") }

    fn checkpoint(&self, id: Uuid) -> Path { self.checkpoints().join(id.to_string()) }

    fn claims(&self) -> Path { self.root.clone().join("claims") }

    fn log(&self, claim: Uuid) -> Path { self.claims().join(claim.to_string()) }

    fn mark(&self, claim: Uuid) -> Path { self.log(claim).join(HELD) }
}
