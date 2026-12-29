use core::fmt::{self, Display};
use core::{future::ready, iter, pin::pin, time::Duration};
use std::collections::BTreeSet;
use std::sync::Arc;

use backon::{BackoffBuilder, ExponentialBuilder};
use bytes::Bytes;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::SignedDuration;
use object_store::{UpdateVersion, path::Path};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout};
use tokio::{sync::watch, task::JoinSet};
use uuid::Uuid;

use crate::claim::{Claim, ClaimGuard, Holder, Scope};
use crate::encryption::{Readers, Seal, StateKey, Vault};
use crate::errors::{KeyFault, StateFailure};
use crate::journal::{CLOSED, Journal};
use crate::records::{Address, Change, Snapshot, Value};
use crate::store::{Store, decode, write_confirmed};

// --- [MODULES] -------------------------------------------------------------------------

mod transfer;

// --- [VALUES] --------------------------------------------------------------------------

const CONTENTION: ExponentialBuilder = ExponentialBuilder::new().with_min_delay(Duration::from_millis(100)).with_max_delay(Duration::from_secs(2)).without_max_times().with_jitter();

const HEAD: &str = "head";

const HELD: &str = "held";

pub(crate) const MAX_CONCURRENT_REQUESTS: usize = 32;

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
struct Head {
    generation: u64,
    #[serde(rename = "standing")]
    transfer_status: TransferStatus,
    lineage: Vec<Uuid>,
    departures: Vec<Uuid>,
    claims: Vec<ClaimRecord>,
    checkpoint: Uuid,
    vault: Option<Vault>,
}

impl Head {
    fn is_held(&self, claim: Uuid) -> bool { self.claims.iter().any(|held| held.id == claim && !held.ended) }

    fn is_plain(&self) -> bool { self.vault.is_none() && self.transfer_status == TransferStatus::Active }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum TransferStatus {
    Active,
    Arriving { from: String, holder: Holder },
    Moved { to: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimRecord {
    id: Uuid,
    ended: bool,
    holder: Holder,
    scope: Scope,
}

struct LoadedSnapshot<A, V> {
    version: UpdateVersion,
    head: Head,
    seal: Seal,
    checkpoint: Vec<Change<A, V>>,
    state: Snapshot<A, V>,
}

impl<A: Address, V: Value> Claim<A, V> {
    pub async fn reset(self) -> Result<(), StateFailure> {
        self.rewrite(async {
            let store = &self.environment;
            let (records, attachments, opened) = tokio::join!(store.list_state_records(), store.list_attachments(), store.read_head());
            let (listed, attached) = (records?, attachments?);
            let (version, head) = opened?.filter(|(_, head)| head.is_held(self.id())).ok_or_else(|| store.ended())?;
            let checkpoint = store.save_checkpoint(b"[]".to_vec(), &Seal::of(None, None)?).await?;
            let mut empty = Head { lineage: vec![Uuid::new_v4()], departures: Vec::new(), claims: Vec::new(), checkpoint, vault: None, ..head };
            self.require_current().await?;
            store.write_head(Some(&version), &mut empty).await?.ok_or_else(|| store.ended())?;
            store.remove_obsolete_records(listed, &empty, self.id()).await;
            store.remove_records(attached).await
        })
        .await
    }

    pub async fn share(self, readers: &Readers, nested: impl AsyncFnOnce(Snapshot<A, V>) -> Result<(), StateFailure>) -> Result<(), StateFailure> {
        self.rewrite(async {
            self.environment.keeps_reader(readers)?;
            nested(self.state()).await?;
            self.seal(readers).await
        })
        .await
    }

    async fn seal(&self, readers: &Readers) -> Result<(), StateFailure> {
        let shared = self.release_with_readers(Some(readers)).await?;
        let is_shared = shared || self.environment.read_head().await?.is_some_and(|(_, head)| head.vault.is_some_and(|vault| vault.readers == *readers));
        is_shared.ok_or_else(|| self.environment.ended())
    }
}

impl Environment {
    // --- [SNAPSHOTS]

    #[must_use]
    pub fn partition(&self, name: &str) -> Self { Self { root: self.root.clone().join(name), ..self.clone() } }

    pub async fn is_initialized(&self) -> Result<bool, StateFailure> { Ok(self.read_head().await?.is_some()) }

    pub async fn location(&self) -> Result<Option<Uuid>, StateFailure> {
        match self.read_head().await? {
            Some((_, head)) => self.require_active(&head).map(|()| head.lineage.last().copied()),
            None => Ok(None),
        }
    }

    pub async fn inspect<A: Address, V: Value>(&self) -> Result<Inspection<A, V>, StateFailure> {
        let loaded = self.load_snapshot(self.read_head().await?, &[], |_| true).await?;
        Ok(loaded.map_or_else(
            || Inspection { state: Snapshot::default(), claims: Vec::new(), readers: None },
            |LoadedSnapshot { head, state, .. }| {
                let claims = head.claims.into_iter().filter(|held| !held.ended).map(|held| (held.holder, held.scope)).collect();
                Inspection { state, claims, readers: head.vault.map(|vault| vault.readers) }
            },
        ))
    }

    pub async fn read<A: Address, V: Value>(&self, scope: &Scope) -> Result<Snapshot<A, V>, StateFailure> {
        let loaded = self.load_snapshot(self.read_head().await?, &[], |held| scope.write_conflict(&held.scope).is_some()).await?;
        Ok(loaded.map_or_else(Snapshot::default, |loaded| loaded.state.within(scope)))
    }

    pub async fn stored(&self) -> Result<BTreeSet<Path>, StateFailure> {
        let listed = self.store.list(&self.root).await?;
        let heads = listed.iter().filter(|key| key.filename() == Some(HEAD));
        Ok(heads.filter_map(Path::parent).filter(|root| root.parent().as_ref() == Some(&self.root)).collect())
    }

    pub async fn readers(&self) -> Result<Option<Readers>, StateFailure> {
        match self.read_head().await? {
            Some((_, head)) if !head.is_plain() => head.vault.map(|vault| vault.verify_reader(self.key.as_deref())).transpose(),
            _ => self.inherited_readers().await,
        }
    }

    async fn inherited_readers(&self) -> Result<Option<Readers>, StateFailure> {
        let inherited = self.key.as_deref().map(async |key| {
            let read = async |root| Self { root, ..self.clone() }.read_head().await;
            let ancestors = stream::iter(iter::successors(self.root.parent(), Path::parent)).then(read);
            let nearest = ancestors.try_filter_map(|opened| ready(Ok(opened.and_then(|(_, head)| head.vault))));
            let selected = match pin!(nearest).try_next().await? {
                Some(vault) => Some(vault),
                None => {
                    let parent = Self { root: self.root.parent().unwrap_or_default(), ..self.clone() };
                    let siblings = stream::iter(parent.stored().await?).map(read).buffered(MAX_CONCURRENT_REQUESTS);
                    let shared = siblings
                        .try_filter_map(|opened| ready(Ok(opened.and_then(|(_, head)| head.vault.filter(|vault| head.transfer_status == TransferStatus::Active && vault.readers.shares(key))))));
                    pin!(shared).try_next().await?
                }
            };
            match selected {
                Some(vault) if vault.readers.shares(key) => vault.verify_reader(Some(key)),
                Some(_) => Err(StateFailure::Key(KeyFault::Excluded)),
                None => Ok(key.readers().clone()),
            }
        });
        OptionFuture::from(inherited).await.transpose()
    }

    async fn load_snapshot<A: Address, V: Value>(
        &self,
        mut opened: Option<(UpdateVersion, Head)>,
        written: &[Change<A, V>],
        included: impl Fn(&ClaimRecord) -> bool,
    ) -> Result<Option<LoadedSnapshot<A, V>>, StateFailure> {
        while let Some((version, head)) = opened {
            self.require_active(&head)?;
            let seal = Seal::of(head.vault.as_ref(), self.key.as_deref())?;
            let logs = head.claims.iter().filter(|held| included(held)).map(|held| held.id).collect::<Vec<_>>();
            let reading = async {
                let listed = if logs.is_empty() { Vec::new() } else { self.store.list(&self.claims()).await? };
                let entries = logs.iter().copied().flat_map(|claim| {
                    let journal = self.journal(claim);
                    (1..=self.last_log_sequence(&listed, claim)).map(move |sequence| journal.entry(sequence))
                });
                let read = stream::iter(entries).map(|key| self.changes(key, &seal)).buffered(MAX_CONCURRENT_REQUESTS).try_collect::<Vec<_>>().await?;
                Ok::<_, StateFailure>(read.into_iter().collect::<Option<Vec<Vec<Change<A, V>>>>>())
            };
            let (baseline, entries) = tokio::join!(self.changes(self.checkpoint(head.checkpoint), &seal), reading);
            let found = baseline?.zip(entries?);
            let next = if found.is_some() && logs.is_empty() { None } else { self.read_head().await? };
            let logs_still_referenced = logs.iter().all(|claim| next.iter().any(|(_, current)| current.claims.iter().any(|held| held.id == *claim)));
            if let Some((checkpoint, logged)) = found.filter(|_| logs_still_referenced) {
                let state = Snapshot::replay(checkpoint.iter().chain(logged.iter().flatten()).chain(written));
                return Ok(Some(LoadedSnapshot { version, head, seal, checkpoint, state }));
            }
            next.as_ref().is_some_and(|(current, _)| *current != version).ok_or_else(|| StateFailure::altered(format_args!("a record that `{}` of {} names", self.head(), self.store)))?;
            opened = next;
        }
        Ok(None)
    }

    fn last_log_sequence(&self, listed: &[Path], claim: Uuid) -> u64 {
        let log = self.log(claim);
        listed.iter().filter_map(|key| key.prefix_match(&log)?.exactly_one().ok()?.as_ref().parse().ok()).max().unwrap_or(0)
    }

    async fn changes<A: Address, V: Value>(&self, key: Path, seal: &Seal) -> Result<Option<Vec<Change<A, V>>>, StateFailure> {
        match self.store.read(&key).await? {
            Some(found) if found.bytes == CLOSED && key.prefix_matches(&self.claims()) => Ok(Some(Vec::new())),
            Some(found) => decode(&*self.store, &key, &seal.open(&key, &found.bytes)?).map(Some),
            None => Ok(None),
        }
    }

    async fn read_head(&self) -> Result<Option<(UpdateVersion, Head)>, StateFailure> {
        let (store, key) = (&*self.store, self.head());
        store.read(&key).await?.map(|found| Ok((found.version, decode(store, &key, &found.bytes)?))).transpose()
    }

    // --- [CLAIMS]

    pub(crate) async fn require_held(&self, claim: Uuid, renewed: Option<&watch::Sender<Option<Instant>>>) -> Result<(), StateFailure> {
        self.require_live(renewed)?;
        match self.read_head().await? {
            Some((_, head)) if head.is_held(claim) => self.require_live(renewed),
            _ => {
                renewed.into_iter().for_each(|last| last.send_modify(|at| *at = None));
                Err(self.ended())
            }
        }
    }

    pub async fn claim<A: Address, V: Value>(&self, scope: Scope, holder: &Holder) -> Result<Claim<A, V>, StateFailure> { self.claim_until(scope, holder, ready(())).await }

    pub async fn claim_until<A: Address, V: Value>(&self, scope: Scope, holder: &Holder, stop: impl Future) -> Result<Claim<A, V>, StateFailure> {
        let id = Uuid::new_v4();
        let (guard, opened) = tokio::join!(self.acquire_claim_guard(id), self.read_head());
        let guard = guard?;
        let opening = async {
            let LoadedSnapshot { state, seal, .. } = self.await_registration((id, &scope, holder), opened?, stop).await?;
            let claim = Claim::new(self.clone(), id, scope, (state, seal), guard);
            claim.require_current().await?;
            Ok(claim)
        };
        match Box::pin(opening).await {
            Ok(claim) => Ok(claim),
            Err(refused) => {
                drop(self.store.remove(&self.lease_path(id)).await);
                Err(refused)
            }
        }
    }

    async fn await_registration<A: Address, V: Value>(
        &self,
        (id, scope, holder): (Uuid, &Scope, &Holder),
        opened: Option<(UpdateVersion, Head)>,
        stop: impl Future,
    ) -> Result<LoadedSnapshot<A, V>, StateFailure> {
        let (mut stop, mut pauses) = (pin!(stop), CONTENTION.build());
        let mut answer = self.register_claim(id, scope, holder, opened).await;
        while let Err(StateFailure::Held { .. }) = &answer {
            tokio::select! {
                biased;
                _ = stop.as_mut() => break,
                () = sleep(pauses.next().unwrap_or(self.lease)) => (),
            }
            answer = self.register_claim(id, scope, holder, self.read_head().await?).await;
        }
        answer
    }

    pub async fn take_over(&self, scope: &Scope) -> Result<Vec<Holder>, StateFailure> {
        let mut opened = self.read_head().await?;
        let initial_claims = opened.iter().flat_map(|(_, head)| &head.claims);
        let targets = initial_claims.filter(|held| !held.ended && scope.write_conflict(&held.scope).is_some()).map(|held| held.id).collect::<BTreeSet<_>>();
        stream::iter(targets.iter().copied()).map(|id| self.close_claim_log(id)).buffer_unordered(MAX_CONCURRENT_REQUESTS).try_collect::<()>().await?;
        while let Some((version, mut head)) = opened {
            let conflicts = head.claims.iter_mut().filter(|held| !held.ended && targets.contains(&held.id));
            let ended = conflicts
                .map(|held| {
                    held.ended = true;
                    held.holder.clone()
                })
                .collect::<Vec<_>>();
            if ended.is_empty() || self.write_head(Some(&version), &mut head).await?.is_some() {
                return Ok(ended);
            }
            opened = self.read_head().await?;
        }
        Ok(Vec::new())
    }

    async fn register_claim<A: Address, V: Value>(&self, id: Uuid, scope: &Scope, holder: &Holder, mut opened: Option<(UpdateVersion, Head)>) -> Result<LoadedSnapshot<A, V>, StateFailure> {
        loop {
            let Some((version, mut head)) = opened else {
                self.initialize(self.inherited_readers().await?).await?;
                opened = self.read_head().await?;
                continue;
            };
            if self.key.is_some() && head.is_plain() {
                opened = self.encrypt_existing::<A, V>(holder).await?;
                continue;
            }
            self.require_active(&head)?;
            for held in head.claims.iter_mut().filter(|held| held.id != id) {
                if let Some(refused) = self.claim_conflict(scope, held) {
                    self.is_abandoned(held.id, id).await?.ok_or(refused)?;
                    self.close_claim_log(held.id).await?;
                    held.ended = true;
                }
            }
            let loading = self.load_snapshot(Some((version.clone(), head.clone())), &[], |held| held.id != id);
            let registering = async {
                if head.claims.iter().any(|held| held.id == id) {
                    return Ok(true);
                }
                head.claims.push(ClaimRecord { id, ended: false, holder: holder.clone(), scope: scope.clone() });
                Ok::<_, StateFailure>(self.write_head(Some(&version), &mut head).await?.is_some())
            };
            let (registered, loaded) = tokio::join!(registering, loading);
            if registered? {
                if loaded.is_err() {
                    drop(self.release_claim::<A, V>(id, &[], None, None).await);
                }
                return loaded?.ok_or_else(|| self.ended());
            }
            opened = self.read_head().await?;
        }
    }

    fn claim_conflict(&self, scope: &Scope, held: &ClaimRecord) -> Option<StateFailure> {
        let contested = scope.write_conflict(&held.scope).filter(|_| !held.ended)?;
        let address = (!contested.is_empty()).then(|| contested.to_owned());
        Some(StateFailure::Held { environment: self.name(), address, holder: Box::new(held.holder.clone()) })
    }

    async fn close_claim_log(&self, claim: Uuid) -> Result<(), StateFailure> { self.journal(claim).close(1, |position, _| Ok(position + 1)).await.map(drop) }

    pub(crate) async fn release_claim<A: Address, V: Value>(
        &self,
        claim: Uuid,
        written: &[Change<A, V>],
        readers: Option<&Readers>,
        renewed: Option<&watch::Sender<Option<Instant>>>,
    ) -> Result<bool, StateFailure> {
        loop {
            let compacting = async {
                let Some(opened) = self.read_head().await?.filter(|(_, head)| head.is_held(claim)) else { return Ok(None) };
                if written.is_empty() && readers.is_none() && opened.1.claims.iter().all(|held| !held.ended) {
                    return Ok(Some(opened));
                }
                let loaded = self.load_snapshot(Some(opened), written, |held| held.ended).await?.filter(|loaded| loaded.head.is_held(claim));
                let Some(LoadedSnapshot { version, head, seal, checkpoint: earlier, state }) = loaded else { return Ok(None) };
                let (vault, seal) = if readers.is_some() { Vault::create(readers.cloned())? } else { (head.vault.clone(), seal) };
                let contents = serde_json::to_vec(&state.changes())?;
                let reuse_checkpoint = readers.is_none() && contents == serde_json::to_vec(&earlier)?;
                let checkpoint = if reuse_checkpoint { head.checkpoint } else { self.save_checkpoint(contents, &seal).await? };
                Ok::<_, StateFailure>(Some((version, Head { checkpoint, vault, ..head })))
            };
            let (records, compacted) = tokio::join!(self.list_state_records(), compacting);
            let Some((version, mut next)) = compacted? else { return Ok(false) };
            next.claims.retain(|held| !held.ended && held.id != claim);
            self.require_live(renewed)?;
            if self.write_head(Some(&version), &mut next).await?.is_some() {
                self.remove_obsolete_records(records.unwrap_or_default(), &next, claim).await;
                return Ok(true);
            }
        }
    }

    // --- [READERS]

    pub async fn share<A: Address, V: Value>(&self, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
        self.keeps_reader(readers)?;
        self.reseal::<A, V>(readers, holder).await
    }

    fn keeps_reader(&self, readers: &Readers) -> Result<(), StateFailure> { self.key.as_deref().is_some_and(|key| readers.shares(key)).ok_or_else(|| StateFailure::Key(KeyFault::Departing)) }

    async fn encrypt_existing<A: Address, V: Value>(&self, holder: &Holder) -> Result<Option<(UpdateVersion, Head)>, StateFailure> {
        let (plain, readers) = (Self { key: None, ..self.clone() }, self.inherited_readers().await?);
        let sealing = OptionFuture::from(readers.as_ref().map(|readers| Box::pin(plain.reseal::<A, V>(readers, holder)))).await;
        let opened = self.read_head().await?;
        match sealing {
            Some(Err(refused)) if opened.as_ref().is_some_and(|(_, head)| head.is_plain()) => Err(refused),
            _ => Ok(opened),
        }
    }

    async fn reseal<A: Address, V: Value>(&self, readers: &Readers, holder: &Holder) -> Result<(), StateFailure> {
        let claim = self.claim::<A, V>(Scope::everything(), holder).await?;
        claim.rewrite(claim.seal(readers)).await
    }

    // --- [WRITES]

    async fn initialize(&self, readers: Option<Readers>) -> Result<(), StateFailure> {
        let (vault, seal) = Vault::create(readers)?;
        let checkpoint = Uuid::new_v4();
        let key = self.checkpoint(checkpoint);
        let empty = seal.seal(&key, b"[]".to_vec())?;
        let proving = async {
            let first = write_confirmed(&*self.store, &key, None, &CLOSED).await?.ok_or_else(|| StateFailure::altered(&key))?;
            let repeated = write_confirmed(&*self.store, &key, None, &empty).await?;
            let replaced = write_confirmed(&*self.store, &key, Some(&first), &empty).await?;
            let stale = write_confirmed(&*self.store, &key, Some(&first), &CLOSED).await?;
            Ok::<_, StateFailure>(matches!((repeated, replaced, stale), (None, Some(_), None)))
        };
        let proven = proving.await;
        let is_conditional = matches!(proven, Ok(true)) || self.read_head().await?.is_some() || proven?;
        is_conditional.ok_or_else(|| StateFailure::Unconditional { store: self.store.to_string() })?;
        let mut head = Head { generation: 0, transfer_status: TransferStatus::Active, lineage: vec![Uuid::new_v4()], departures: Vec::new(), claims: Vec::new(), checkpoint, vault };
        self.write_head(None, &mut head).await?;
        Ok(())
    }

    async fn write_head(&self, at: Option<&UpdateVersion>, next: &mut Head) -> Result<Option<UpdateVersion>, StateFailure> {
        next.generation += 1;
        Ok(write_confirmed(&*self.store, &self.head(), at, &serde_json::to_vec(next)?.into()).await?)
    }

    async fn save_checkpoint(&self, contents: Vec<u8>, seal: &Seal) -> Result<Uuid, StateFailure> {
        let id = Uuid::new_v4();
        let key = self.checkpoint(id);
        write_confirmed(&*self.store, &key, None, &seal.seal(&key, contents)?).await?.ok_or_else(|| StateFailure::altered(&key))?;
        Ok(id)
    }

    async fn list_state_records(&self) -> Result<Vec<Path>, StateFailure> {
        let (checkpoints, claims) = (self.checkpoints(), self.claims());
        let (saved, logs) = tokio::join!(self.store.list(&checkpoints), self.store.list(&claims));
        let saved = saved?.into_iter().filter(|key| key.parent().as_ref() == Some(&checkpoints) && key.filename().is_some_and(|name| name.parse::<Uuid>().is_ok()));
        let logs = logs?.into_iter().filter(|key| {
            key.filename().is_some_and(|name| name == HELD || name.parse::<u64>().is_ok())
                && key.parent().is_some_and(|log| log.parent().as_ref() == Some(&claims) && log.filename().is_some_and(|name| name.parse::<Uuid>().is_ok()))
        });
        Ok(saved.chain(logs).collect())
    }

    pub(crate) async fn list_attachments(&self) -> Result<Vec<Path>, StateFailure> { Ok(self.store.list(&self.attachments()).await?) }

    async fn remove_obsolete_records(&self, listed: Vec<Path>, next: &Head, claim: Uuid) {
        let is_named = |key: &Path| *key == self.checkpoint(next.checkpoint) || next.claims.iter().any(|held| key.prefix_matches(&self.log(held.id)));
        let owner = |key: &Path| key.parent().filter(|_| key.filename() == Some(HELD))?.filename()?.parse().ok().filter(|owner| *owner != claim);
        let unused = stream::iter(listed.into_iter().filter(|key| !is_named(key))).map(async |key| match owner(&key) {
            Some(owner) => self.is_abandoned(owner, claim).await.is_ok_and(|abandoned| abandoned).then_some(key),
            None => Some(key),
        });
        drop(self.remove_records(unused.buffer_unordered(MAX_CONCURRENT_REQUESTS).filter_map(ready).collect().await).await);
    }

    pub(crate) async fn remove_records(&self, keys: Vec<Path>) -> Result<(), StateFailure> {
        stream::iter(keys).map(async |key| self.store.remove(&key).await).buffer_unordered(MAX_CONCURRENT_REQUESTS).fold(Ok(()), async |removed, result| removed.and(result)).await.map_err(Into::into)
    }

    // --- [CLAIM_LEASES]

    pub(crate) fn require_live(&self, renewed: Option<&watch::Sender<Option<Instant>>>) -> Result<(), StateFailure> {
        renewed.is_none_or(|last| last.borrow().is_some_and(|at| at.elapsed() < self.lease)).ok_or_else(|| self.ended())
    }

    async fn acquire_claim_guard(&self, claim: Uuid) -> Result<ClaimGuard, StateFailure> {
        let path = self.lease_path(claim);
        if let Some(held) = self.store.hold(&path).await? {
            return Ok(ClaimGuard::new(held, None));
        }
        let renewed = watch::Sender::new(Some(Instant::now()));
        let renewals = renewed.clone();
        let (store, lease) = (Arc::clone(&self.store), self.lease);
        let initial = Bytes::from(serde_json::to_vec(&(lease, 0_u64))?);
        let mut version = write_confirmed(&*store, &path, None, &initial).await?.ok_or_else(|| self.ended())?;
        let mut renewing = JoinSet::new();
        renewing.spawn(async move {
            'renew: for sequence in 1_u64.. {
                sleep(lease / 3).await;
                let Ok(contents) = serde_json::to_vec(&(lease, sequence)).map(Bytes::from) else { break };
                let asked = Instant::now();
                loop {
                    let Some(remaining) = renewals.borrow().and_then(|at| lease.checked_sub(at.elapsed())) else { break 'renew };
                    match timeout(remaining.min(lease / 6), write_confirmed(&*store, &path, Some(&version), &contents)).await {
                        Ok(Ok(Some(next))) => {
                            version = next;
                            renewals.send_modify(|last| *last = last.filter(|at| at.elapsed() < lease).map(|_| asked));
                            break;
                        }
                        Ok(Ok(None)) => break 'renew,
                        Ok(Err(_)) | Err(_) => sleep(lease / 6).await,
                    }
                }
            }
            renewals.send_replace(None);
        });
        Ok(ClaimGuard::new(Box::new(renewing), Some(renewed)))
    }

    async fn is_abandoned(&self, theirs: Uuid, ours: Uuid) -> Result<bool, StateFailure> {
        let (theirs, ours) = (self.lease_path(theirs), self.lease_path(ours));
        if let Some(held) = self.store.is_held(&theirs).await? {
            return Ok(!held);
        }
        let now = self.store.read(&ours).await?.ok_or_else(|| self.ended())?.modified;
        self.store.read(&theirs).await?.map_or(Ok(true), |held| {
            let (lease, _) = decode::<(Duration, u64)>(&*self.store, &theirs, &held.bytes)?;
            Ok(now.duration_since(held.modified) > SignedDuration::try_from(lease).unwrap_or(SignedDuration::MAX))
        })
    }

    // --- [STATUS]

    pub(crate) fn name(&self) -> String { self.root.filename().unwrap_or_default().to_owned() }

    pub(crate) fn ended(&self) -> StateFailure { StateFailure::Ended { environment: self.name() } }

    fn require_active(&self, head: &Head) -> Result<(), StateFailure> {
        match &head.transfer_status {
            TransferStatus::Active => Ok(()),
            TransferStatus::Arriving { from, holder } => Err(StateFailure::Arriving { environment: self.name(), from: from.clone(), holder: Box::new(holder.clone()) }),
            TransferStatus::Moved { to } => Err(StateFailure::Moved { environment: self.name(), to: to.clone() }),
        }
    }

    // --- [RECORD_PATHS]

    fn head(&self) -> Path { self.root.clone().join(HEAD) }

    fn checkpoints(&self) -> Path { self.root.clone().join("checkpoints") }

    fn checkpoint(&self, id: Uuid) -> Path { self.checkpoints().join(id.to_string()) }

    fn claims(&self) -> Path { self.root.clone().join("claims") }

    fn log(&self, claim: Uuid) -> Path { self.claims().join(claim.to_string()) }

    pub(crate) fn journal(&self, claim: Uuid) -> Journal { Journal::new(self.clone(), self.log(claim)) }

    fn lease_path(&self, claim: Uuid) -> Path { self.log(claim).join(HELD) }

    pub(crate) fn attachments(&self) -> Path { self.root.clone().join("attachments") }
}
