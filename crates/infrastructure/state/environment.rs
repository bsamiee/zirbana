use core::any::Any;
use core::future::ready;
use core::time::Duration;
use std::sync::Arc;

use bytes::Bytes;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::SignedDuration;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio::time::sleep;
use uuid::Uuid;

use crate::claim::{Holder, Scope};
use crate::encryption::{Readers, Seal, StateKey, Vault};
use crate::errors::StateFailure;
use crate::records::{Address, Delta, Model, Snapshot};
use crate::store::{Document, Store, decode, put};

// --- [VALUES] --------------------------------------------------------------------------

const CLOSED: Bytes = Bytes::from_static(b"closed");

const READS: usize = 32;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Standing {
    Untried,
    Active,
    Arriving { from: String },
    Moved { to: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub(crate) struct Head<A: Address> {
    pub(crate) generation: u64,
    pub(crate) standing: Standing,
    pub(crate) transfer: Option<Uuid>,
    pub(crate) logs: Vec<Log<A>>,
    pub(crate) checkpoint: Option<Uuid>,
    pub(crate) vault: Option<Vault>,
}

impl<A: Address> Head<A> {
    pub(crate) fn log(&self, claim: Uuid) -> Option<&Log<A>> { self.logs.iter().find(|log| log.claim.as_ref().is_some_and(|claimed| claimed.id == claim)) }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub(crate) struct Log<A: Address> {
    pub(crate) generation: u64,
    pub(crate) folded: u64,
    pub(crate) claim: Option<Claimed<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub(crate) struct Claimed<A: Address> {
    pub(crate) id: Uuid,
    pub(crate) holder: Holder,
    pub(crate) lease: Duration,
    pub(crate) scope: Option<Scope<A>>,
}

impl<A: Address> Claimed<A> {
    pub(crate) fn contested(&self, scope: Option<&Scope<A>>) -> Option<String> {
        match (&self.scope, scope) {
            (Some(held), Some(wanted)) => wanted.contested(held).map(ToString::to_string),
            (None, _) | (_, None) => Some("every address".to_owned()),
        }
    }
}

#[derive(Debug, Clone, derive_more::Display)]
#[display("`{root}` of {store}")]
pub(crate) struct Environment {
    pub(crate) store: Arc<dyn Store>,
    pub(crate) root: Path,
    pub(crate) name: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Environment {
    // --- [KEYS]

    pub(crate) fn head(&self) -> Path { self.root.clone().join("head") }

    pub(crate) fn checkpoint(&self, id: Uuid) -> Path { self.root.clone().join("checkpoints").join(id.to_string()) }

    pub(crate) fn entry(&self, generation: u64, step: u64) -> Path { self.log(generation).join(step.to_string()) }

    pub(crate) fn mark(&self, claim: Uuid) -> Path { self.root.clone().join("claims").join(claim.to_string()) }

    fn log(&self, generation: u64) -> Path { self.root.clone().join("journal").join(generation.to_string()) }

    // --- [READS]

    pub(crate) async fn open<A: Address>(&self) -> Result<Document<'_, Head<A>>, StateFailure> { Document::open(&*self.store, self.head()).await }

    pub(crate) async fn load<M: Model>(&self, key: Option<&StateKey>) -> Result<Option<(Head<M::Address>, Snapshot<M>, Seal)>, StateFailure> {
        let mut current = self.open::<M::Address>().await?;
        loop {
            let Some(head) = current.value.clone() else { return Ok(None) };
            let gathered = self.gather(&head, key).await;
            let latest = self.open().await?;
            if latest.version == current.version {
                return gathered.map(|(state, seal)| Some((head, state, seal)));
            }
            current = latest;
        }
    }

    async fn gather<M: Model>(&self, head: &Head<M::Address>, key: Option<&StateKey>) -> Result<(Snapshot<M>, Seal), StateFailure> {
        let seal = Seal::of(head.vault.as_ref(), key)?;
        let folded = self.folded(head, &seal).await?;
        let entries = self.entries(head.logs.iter().map(|log| (log.generation, log.folded)).collect(), &seal).await?;
        Ok((Delta::replay(folded.into_iter().chain(entries.into_iter().map(|(_, change)| change))), seal))
    }

    pub(crate) async fn folded<M: Model>(&self, head: &Head<M::Address>, seal: &Seal) -> Result<Option<Delta<M>>, StateFailure> {
        match head.checkpoint {
            Some(id) => Ok(self.change(self.checkpoint(id), seal).await?.map(|(_, change)| change)),
            None => Ok(None),
        }
    }

    pub(crate) async fn entries<M: Model>(&self, logs: Vec<(u64, u64)>, seal: &Seal) -> Result<Vec<(Path, Delta<M>)>, StateFailure> {
        let mut entries = Vec::new();
        for (generation, folded) in logs {
            let mut steps = self.steps(generation).await?;
            steps.retain(|step| *step > folded);
            steps.sort_unstable();
            entries.extend(steps.into_iter().map(|step| self.entry(generation, step)));
        }
        stream::iter(entries.into_iter().map(|key| self.change(key, seal))).buffered(READS).try_filter_map(|change| ready(Ok(change))).try_collect().await
    }

    async fn steps(&self, generation: u64) -> Result<Vec<u64>, StateFailure> { Ok(self.store.list(&self.log(generation)).await?.iter().filter_map(|key| key.filename()?.parse().ok()).collect()) }

    async fn change<M: Model>(&self, key: Path, seal: &Seal) -> Result<Option<(Path, Delta<M>)>, StateFailure> {
        let store = &*self.store;
        let found = store.read(&key).await?.ok_or_else(|| StateFailure::unread(store, &key, "the record is missing"))?;
        let change = (found.bytes != CLOSED).then(|| decode(store, &key, &seal.open(&key, &found.bytes)?)).transpose()?;
        Ok(change.map(|change| (key, change)))
    }

    pub(crate) fn active<A: Address>(&self, head: &Head<A>) -> Result<(), StateFailure> {
        match &head.standing {
            Standing::Untried | Standing::Active => Ok(()),
            Standing::Arriving { from } => Err(StateFailure::conflict(self, format_args!("is still arriving from {from}"))),
            Standing::Moved { to } => Err(StateFailure::Moved { environment: self.name.clone(), to: to.clone() }),
        }
    }

    pub(crate) fn ended(&self) -> StateFailure { StateFailure::Ended { environment: self.name.clone() } }

    // --- [WRITES]

    pub(crate) async fn initialize<A: Address>(&self, readers: Option<&Readers>) -> Result<(), StateFailure> {
        let mut current = self.open::<A>().await?;
        loop {
            let first = || {
                Ok::<_, StateFailure>(Head {
                    generation: 0,
                    standing: Standing::Untried,
                    transfer: None,
                    logs: Vec::new(),
                    checkpoint: None,
                    vault: readers.cloned().map(Vault::create).transpose()?.map(|(vault, _)| vault),
                })
            };
            match current.value.clone() {
                None => drop(current.replace(first()?).await?),
                Some(untried @ Head { standing: Standing::Untried, .. }) => {
                    let (stale, repeated) = (current.version.clone(), serde_json::to_vec(&untried)?.into());
                    if current.replace(Head { generation: untried.generation + 1, ..untried.clone() }).await? {
                        for at in [None, stale.as_ref()] {
                            put(&*self.store, &self.head(), at, &repeated).await?.map_or(Ok(()), |_| Err(StateFailure::Unconditional { store: self.store.to_string() }))?;
                        }
                        current.replace(Head { generation: untried.generation + 2, standing: Standing::Active, ..untried }).await?;
                    }
                }
                Some(_) => return Ok(()),
            }
        }
    }

    pub(crate) async fn save<M: Model>(&self, id: Uuid, state: &Snapshot<M>, seal: &Seal) -> Result<(), StateFailure> {
        let key = self.checkpoint(id);
        let contents = seal.seal(&key, serde_json::to_vec(&Delta::between(&Snapshot::default(), state))?)?;
        let mut held = None;
        while let Err(found) = put(&*self.store, &key, held.as_ref(), &contents).await? {
            held = found.map(|found| found.version);
        }
        Ok(())
    }

    pub(crate) async fn close<A: Address>(&self, log: &mut Log<A>) -> Result<Option<Claimed<A>>, StateFailure> {
        let mut step = self.steps(log.generation).await?.into_iter().max().unwrap_or(log.folded + 1);
        while put(&*self.store, &self.entry(log.generation, step), None, &CLOSED).await?.is_err() {
            step += 1;
        }
        Ok(log.claim.take())
    }

    pub(crate) async fn discard(&self, keys: Vec<Path>) { drop(join_all(keys.iter().map(|key| self.store.remove(key))).await); }

    pub(crate) async fn clear(&self) -> Result<(), StateFailure> {
        let (head, mut copied) = (self.head(), Vec::new());
        for key in self.store.list(&self.root).await?.into_iter().filter(|key| *key != head) {
            let fence = self.store.read(&key).await?.is_some_and(|found| found.bytes == CLOSED);
            copied.extend((!fence).then_some(key));
        }
        self.discard(copied).await;
        Ok(())
    }

    // --- [PRESENCE]

    pub(crate) async fn attend(&self, claim: Uuid, lease: Duration) -> Result<Box<dyn Any + Send + Sync>, StateFailure> {
        let mark = self.mark(claim);
        if let Some(held) = self.store.hold(&mark).await? {
            return Ok(held);
        }
        let contents = Bytes::from(claim.to_string());
        let mut version = put(&*self.store, &mark, None, &contents).await?.map_err(|_| self.ended())?;
        let store = Arc::clone(&self.store);
        let mut renewing = JoinSet::new();
        renewing.spawn(async move {
            loop {
                sleep(lease / 3).await;
                match put(&*store, &mark, Some(&version), &contents).await {
                    Ok(Ok(renewed)) => version = renewed,
                    Ok(Err(_)) => break,
                    Err(_) => (),
                }
            }
        });
        Ok(Box::new(renewing))
    }

    pub(crate) async fn abandoned<A: Address>(&self, rival: &Claimed<A>, claim: Uuid) -> Result<bool, StateFailure> {
        let (theirs, ours) = (self.mark(rival.id), self.mark(claim));
        match self.store.is_held(&theirs).await? {
            Some(held) => Ok(!held),
            None => {
                let (theirs, ours) = tokio::join!(self.store.read(&theirs), self.store.read(&ours));
                let (theirs, ours) = (theirs?, ours?.ok_or_else(|| self.ended())?);
                Ok(theirs.is_none_or(|theirs| ours.modified.duration_since(theirs.modified) > SignedDuration::try_from(rival.lease).unwrap_or(SignedDuration::MAX)))
            }
        }
    }
}
