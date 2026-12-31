use core::fmt::{self, Display};
use core::{future::ready, iter, time::Duration};
use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use object_store::{Error, path::Path};
use percent_encoding::percent_decode_str;
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::encryption::{Readers, Seal, StateKey};
use crate::errors::{KeyFault, StateFailure};
use crate::head::{ClaimRecord, Contents, Head, Stage};
use crate::object::Object;
use crate::records::{Address, Change, Snapshot, Value};
use crate::scope::{Holder, Scope};
use crate::store::Store;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const HEAD: &str = "head";

pub(crate) const ATTACHMENTS: &str = "attachments";

pub(crate) const CHECKPOINTS: &str = "checkpoints";

pub(crate) const CLAIMS: &str = "claims";

pub(crate) const DOCUMENTS: &str = "documents";

pub(crate) const LEASE: &str = "lease";

const RESERVED: [&str; 5] = [HEAD, ATTACHMENTS, CHECKPOINTS, CLAIMS, DOCUMENTS];

pub(crate) const OBJECTS: [&str; 3] = [CHECKPOINTS, CLAIMS, ATTACHMENTS];

const EMPTY: &[u8] = b"[]";

pub(crate) const CLOSED: Bytes = Bytes::from_static(b"closed");

pub(crate) const MAX_CONCURRENT_REQUESTS: usize = 32;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Partition {
    pub store: Arc<dyn Store>,
    pub root: Path,
    pub key: Option<Arc<StateKey>> = None,
    pub lease: Duration = Duration::from_secs(60),
}

impl Display for Partition {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "`{}` of {}", self.root, self.store) }
}

#[derive(Debug)]
pub struct Inspection<A, V> {
    pub state: Snapshot<A, V>,
    pub claims: Vec<(Holder, Scope)>,
    pub readers: Option<Readers>,
}

#[derive(Debug)]
pub(crate) struct Loaded<A, V> {
    pub head: Head,
    pub seal: Seal,
    pub state: Snapshot<A, V>,
}

// --- [PARTITIONS]

impl Partition {
    // --- [PLACES]

    pub fn child(&self, name: &str) -> Self { self.at(self.folder(&if is_reserved(name) { format!("{name}~") } else { name.to_owned() })) }

    pub async fn children(&self) -> Result<BTreeMap<String, Self>, StateFailure> { Ok(self.headed().await?.into_iter().map(|(child, _)| (child.name(), child)).collect()) }

    pub async fn location(&self) -> Result<Option<Uuid>, StateFailure> { Ok(self.current().await?.and_then(|head| head.lineage.last().copied())) }

    pub(crate) fn at(&self, root: Path) -> Self { Self { root, ..self.clone() } }

    pub(crate) fn is_document(&self) -> bool { self.root.parent().is_some_and(|folder| folder.filename() == Some(DOCUMENTS)) }

    fn around(&self) -> Option<Self> {
        let folder = self.root.parent()?;
        Some(self.at(if self.is_document() { folder.parent()? } else { folder }))
    }

    pub(crate) async fn ancestors(&self) -> Result<Vec<(Self, Head)>, StateFailure> {
        let reading = stream::iter(iter::successors(self.around(), Self::around)).map(async |ancestor| Ok::<_, StateFailure>(ancestor.current().await?.map(|head| (ancestor, head))));
        reading.buffered(MAX_CONCURRENT_REQUESTS).try_filter_map(|ancestor| ready(Ok(ancestor))).try_collect().await
    }

    async fn headed(&self) -> Result<Vec<(Self, Head)>, StateFailure> {
        let folders = self.store.folders(&self.root).await?.into_iter().filter(|folder| folder.filename().is_some_and(|name| !RESERVED.contains(&name)));
        let reading = stream::iter(folders).map(async |root| {
            let child = self.at(root);
            Ok::<_, StateFailure>(child.read_head().await?.map(|head| (child, head)))
        });
        reading.buffered(MAX_CONCURRENT_REQUESTS).try_filter_map(|child| ready(Ok(child))).try_collect().await
    }

    // --- [HEADS]

    pub(crate) fn head(&self) -> Object<Head> { Object::new(&self.store, self.folder(HEAD)) }

    pub(crate) async fn read_head(&self) -> Result<Option<Head>, StateFailure> { Ok(self.head().read().await?.map(|(_, head)| head).filter(|head| !head.is_removed())) }

    pub(crate) async fn current(&self) -> Result<Option<Head>, StateFailure> { self.active(self.read_head().await?) }

    pub(crate) async fn staying(&self) -> Result<Option<Head>, StateFailure> { self.active(self.read_head().await?.filter(|head| !head.is_moved())) }

    pub(crate) fn active(&self, head: Option<Head>) -> Result<Option<Head>, StateFailure> { head.map(|head| self.require_active(&head).map(|()| head)).transpose() }

    pub(crate) fn require_active(&self, head: &Head) -> Result<(), StateFailure> {
        match &head.stage {
            Stage::Active | Stage::Removed => Ok(()),
            Stage::Arriving { from, holder, .. } => Err(StateFailure::Arriving { partition: self.name(), from: from.clone(), holder: Box::new(holder.clone()) }),
            Stage::Moved { to } => Err(StateFailure::Moved { partition: self.name(), to: to.clone() }),
        }
    }

    // --- [CONTENTS]

    pub async fn inspect<A: Address, V: Value>(&self) -> Result<Inspection<A, V>, StateFailure> {
        Ok(match self.load(self.current().await?, |_| true).await? {
            Some(Loaded { head, state, .. }) => {
                let claims = head.claims.into_iter().map(|record| (record.holder, record.scope)).collect();
                Inspection { state, claims, readers: head.vault.and_then(|vault| vault.readers) }
            }
            None => Inspection { state: Snapshot::default(), claims: Vec::new(), readers: None },
        })
    }

    pub async fn read<A: Address, V: Value>(&self, scope: &Scope) -> Result<Snapshot<A, V>, StateFailure> {
        let loaded = self.load(self.current().await?, |record| scope.conflict(&record.scope).is_some()).await?;
        Ok(loaded.map_or_default(|loaded| loaded.state.within(scope)))
    }

    pub(crate) async fn load<A: Address, V: Value>(&self, mut head: Option<Head>, is_included: impl Fn(&ClaimRecord) -> bool) -> Result<Option<Loaded<A, V>>, StateFailure> {
        while let Some(current) = head {
            let seal = Seal::of(current.vault.as_ref(), self.key.as_deref())?;
            let claimed = current.claims.iter().filter(|record| is_included(record)).map(|record| (record.id, record.compacted));
            let logs = claimed.chain(current.ended.iter().map(|(&claim, &compacted)| (claim, compacted))).collect::<Vec<_>>();
            if let Some(lists) = self.lists(&current, &seal, &logs).await? {
                let state = self.decode(lists).await?;
                return Ok(Some(Loaded { head: current, seal, state }));
            }
            head = self.current().await?;
        }
        Ok(None)
    }

    pub(crate) async fn lists(&self, head: &Head, seal: &Seal, logs: &[(Uuid, usize)]) -> Result<Option<Vec<(Path, Vec<u8>)>>, StateFailure> {
        let listed = if logs.is_empty() { Vec::new() } else { self.store.list(&self.folder(CLAIMS)).await? };
        let entries = logs.iter().flat_map(|&(claim, compacted)| (compacted + 1..=self.last_entry(claim, &listed)).map(move |position| self.entry(claim, position)));
        let reading = stream::iter(self.saved(head).into_iter().chain(entries)).map(async |path| {
            let stored = self.store.read(&path).await?;
            let list = stored.map(|stored| if stored.bytes == CLOSED { Ok(EMPTY.to_vec()) } else { seal.open(&path, &stored.bytes) }).transpose()?;
            Ok::<_, StateFailure>(list.map(|list| (path, list)))
        });
        let lists = reading.buffered(MAX_CONCURRENT_REQUESTS).try_collect::<Vec<_>>().await?.into_iter().collect::<Option<Vec<_>>>();
        if lists.is_some() && logs.is_empty() {
            return Ok(lists);
        }
        let names = |current: &Head| current.contents == head.contents && logs.iter().all(|(claim, _)| current.logs().any(|(known, _)| known == *claim));
        let is_current = self.read_head().await?.is_some_and(|current| names(&current));
        (lists.is_some() || !is_current).ok_or_else(|| StateFailure::altered(format_args!("a record that `{}` of {} names", self.folder(HEAD), self.store)))?;
        Ok(lists.filter(|_| is_current))
    }

    pub(crate) async fn decode<A: Address, V: Value>(&self, lists: Vec<(Path, Vec<u8>)>) -> Result<Snapshot<A, V>, StateFailure> {
        let store = Arc::clone(&self.store);
        let decoding = spawn_blocking(move || {
            lists.iter().try_fold(Snapshot::default(), |mut state, (path, list)| {
                store.decode::<Vec<Change<A, V>>>(path, list)?.into_iter().for_each(|change| state.apply(change));
                Ok::<_, StateFailure>(state)
            })
        });
        decoding.await.map_err(Error::from)?
    }

    pub(crate) async fn is_vacant(&self, head: &Head) -> Result<bool, StateFailure> {
        if head.is_moved() {
            return Ok(false);
        }
        self.require_active(head)?;
        if head.contents.is_some() {
            return Ok(false);
        }
        let lists = self.lists(head, &Seal::of(head.vault.as_ref(), self.key.as_deref())?, &head.logs().collect::<Vec<_>>()).await?;
        Ok(lists.is_some_and(|lists| lists.iter().all(|(_, list)| list == EMPTY)))
    }

    pub(crate) fn value(&self, head: &Head, seal: &Seal) -> Result<Option<serde_json::Value>, StateFailure> {
        match &head.contents {
            Some(Contents::Plain(value)) => Ok(Some(value.clone())),
            Some(Contents::Sealed(value)) => self.store.decode(&self.root, &seal.open(&self.root, value)?).map(Some),
            Some(Contents::Checkpoint(_)) | None => Ok(None),
        }
    }

    pub(crate) fn sealed(&self, value: serde_json::Value, seal: &Seal) -> Result<Contents, StateFailure> {
        Ok(match seal.vault() {
            Some(_) => Contents::Sealed(seal.seal(&self.root, serde_json::to_vec(&value)?)?),
            None => Contents::Plain(value),
        })
    }

    // --- [READERS]

    pub async fn readers(&self) -> Result<Option<Readers>, StateFailure> {
        match self.read_head().await? {
            Some(Head { vault: Some(vault), .. }) => vault.verified(self.key.as_deref()),
            Some(Head { stage: Stage::Arriving { .. } | Stage::Moved { .. }, .. }) => Ok(None),
            Some(_) | None => self.inherited(self.ancestors().await?.into_iter().map(|(_, head)| head)).await,
        }
    }

    pub(crate) async fn inherited(&self, above: impl IntoIterator<Item = Head>) -> Result<Option<Readers>, StateFailure> {
        let Some(key) = self.key.as_deref() else { return Ok(None) };
        let vault = match above.into_iter().find_map(|head| head.vault) {
            Some(vault) => Some(vault),
            None => {
                let beside = self.around().unwrap_or_else(|| self.clone()).headed().await?;
                beside.into_iter().filter(|(_, head)| matches!(head.stage, Stage::Active)).filter_map(|(_, head)| head.vault).find(|vault| vault.is_shared_with(key))
            }
        };
        match vault {
            Some(vault) if vault.is_shared_with(key) => vault.verified(Some(key)),
            Some(_) => Err(StateFailure::Key(KeyFault::Excluded)),
            None => Ok(Some(key.readers().clone())),
        }
    }

    pub(crate) fn require_reader(&self, readers: &Readers) -> Result<(), StateFailure> { self.key.as_deref().is_some_and(|key| readers.shares(key)).ok_or(StateFailure::Key(KeyFault::Departing)) }

    // --- [KEYS]

    pub(crate) fn name(&self) -> String {
        let name = percent_decode_str(self.root.filename().unwrap_or_default()).decode_utf8_lossy();
        name.strip_suffix('~').filter(|unmarked| is_reserved(unmarked)).unwrap_or(&name).to_owned()
    }

    pub(crate) fn folder(&self, name: &str) -> Path { self.root.clone().join(name) }

    pub(crate) fn checkpoint(&self, id: Uuid) -> Path { self.folder(CHECKPOINTS).join(id.to_string()) }

    pub(crate) fn saved(&self, head: &Head) -> Option<Path> { if let Some(Contents::Checkpoint(id)) = head.contents { Some(self.checkpoint(id)) } else { None } }

    pub(crate) fn log(&self, claim: Uuid) -> Path { self.folder(CLAIMS).join(claim.to_string()) }

    pub(crate) fn entry(&self, claim: Uuid, position: usize) -> Path { self.log(claim).join(position.to_string()) }

    pub(crate) fn last_entry(&self, claim: Uuid, listed: &[Path]) -> usize {
        let log = self.log(claim);
        listed.iter().filter(|key| key.prefix_matches(&log)).filter_map(|key| key.filename()?.parse().ok()).max().unwrap_or_default()
    }

    pub(crate) fn lease_of(&self, claim: Uuid) -> Object<Duration> { Object::new(&self.store, self.log(claim).join(LEASE)) }

    // --- [FAILURES]

    pub(crate) fn ended(&self) -> StateFailure { StateFailure::Ended { partition: self.name() } }

    pub(crate) fn altered(&self, key: &Path) -> StateFailure { StateFailure::altered(format_args!("`{key}` of {}", self.store)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_reserved(name: &str) -> bool { RESERVED.contains(&name.trim_end_matches('~')) }
