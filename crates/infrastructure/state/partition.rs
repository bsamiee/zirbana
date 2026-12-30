use core::fmt::{self, Display};
use core::mem::{Discriminant, discriminant};
use core::{future::ready, iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use object_store::{Error, UpdateVersion, path::Path};
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::changes::{Versioned, changes};
use crate::encryption::{Readers, Seal, StateKey, Vault};
use crate::errors::{KeyFault, StateFailure};
use crate::head::{Active, ClaimRecord, Head, Status};
use crate::journal::{Entry, Journal};
use crate::lease::Fence;
use crate::object::Object;
use crate::records::{Address, Change, Snapshot, Value};
use crate::scope::{Holder, Scope, Subtree};
use crate::store::{Since, Store, decode, require_conditional_writes, write_confirmed};

// --- [VALUES] --------------------------------------------------------------------------

const HEAD: &str = "head";

const ATTACHMENTS: &str = "attachments";

const CHECKPOINTS: &str = "checkpoints";

const CLAIMS: &str = "claims";

const RESERVED: [&str; 3] = [ATTACHMENTS, CHECKPOINTS, CLAIMS];

pub(crate) const EMPTY: &[u8] = b"[]";

const LEASE: &str = "lease";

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
pub(crate) struct Records {
    pub seal: Seal,
    pub lists: Arc<[(Path, Vec<u8>)]>,
}

impl Records {
    pub(crate) fn joined(&self) -> Result<Vec<u8>, StateFailure> {
        let changes = self.lists.iter().map(|(path, list)| list.strip_prefix(b"[").and_then(|list| list.strip_suffix(b"]")).ok_or_else(|| StateFailure::altered(path)));
        let changes = changes.filter_ok(|changes| !changes.is_empty()).collect::<Result<Vec<_>, _>>()?;
        Ok([b"[".as_slice(), &changes.join(&b','), b"]"].concat())
    }
}

#[derive(Debug)]
pub(crate) struct Loaded<A, V> {
    pub head: Head<Active>,
    pub seal: Seal,
    pub state: Snapshot<A, V>,
}

#[derive(Debug, Default)]
pub(crate) struct Superseded {
    pub ended: BTreeSet<Uuid>,
    pub listed: Vec<Path>,
}

// --- [CHANGES]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Contents {
    status: Option<Discriminant<Status>>,
    location: Option<Uuid>,
    checkpoint: Option<Uuid>,
    logs: BTreeMap<Uuid, BTreeSet<u64>>,
}

impl Contents {
    fn new(head: &Head, scope: &Scope) -> Self {
        let logs = head.claims().iter().filter(|record| scope.conflict(&record.scope).is_some()).map(|record| (record.id, BTreeSet::new()));
        Self { status: Some(discriminant(&head.status)), location: head.lineage.last().copied(), checkpoint: head.checkpoint(), logs: logs.collect() }
    }
}

#[derive(Debug, Clone, Default)]
struct Version {
    head: Option<UpdateVersion>,
    contents: Contents,
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool { self.contents == other.contents }
}

struct Scoped {
    partition: Partition,
    scope: Scope,
}

impl Versioned for Scoped {
    type Version = Version;

    fn place(&self) -> (&Arc<dyn Store>, &Path) { (&self.partition.store, &self.partition.root) }

    async fn version(&self, known: Option<&Version>) -> Result<Version, StateFailure> {
        let Self { partition, scope } = self;
        let (object, Version { head: known, contents }) = (partition.head(), known.cloned().unwrap_or_default());
        let (head, contents) = match partition.store.read_since(object.path(), known.as_ref()).await? {
            Since::Unchanged => (known, contents),
            Since::Changed(Some(stored)) => {
                let contents = Contents::new(&object.decode(&stored.bytes)?, scope);
                (Some(stored.version), contents)
            }
            Since::Changed(None) => (None, Contents::default()),
        };
        let listed = if contents.logs.is_empty() { Vec::new() } else { partition.store.list(&partition.claims()).await? };
        let logs = contents.logs.into_keys().map(|claim| (claim, partition.journal(claim).listed(&listed))).collect();
        Ok(Version { head, contents: Contents { logs, ..contents } })
    }
}

// --- [PARTITIONS]

impl Partition {
    // --- [PLACES]

    #[must_use]
    pub fn child(&self, name: &str) -> Self {
        let is_reserved = RESERVED.iter().chain([&HEAD]).any(|reserved| *reserved == name.trim_end_matches('~'));
        let root = self.root.clone().join(if is_reserved { format!("{name}~") } else { name.to_owned() });
        Self { root, ..self.clone() }
    }

    pub async fn stored(&self) -> Result<BTreeSet<Path>, StateFailure> { Ok(self.children().await?.into_iter().map(|(child, _)| child.root).collect()) }

    async fn children(&self) -> Result<Vec<(Self, Head)>, StateFailure> {
        let reading = stream::iter(self.store.folders(&self.root).await?).map(async |root| {
            let child = Self { root, ..self.clone() };
            Ok::<_, StateFailure>(child.read_head().await?.map(|head| (child, head)))
        });
        reading.buffered(MAX_CONCURRENT_REQUESTS).try_filter_map(|child| ready(Ok(child))).try_collect().await
    }

    pub async fn is_initialized(&self) -> Result<bool, StateFailure> { Ok(self.read_head().await?.is_some()) }

    pub async fn location(&self) -> Result<Option<Uuid>, StateFailure> {
        let head = self.read_head().await?.map(|head| self.active(head)).transpose()?;
        Ok(head.and_then(|head| head.lineage.last().copied()))
    }

    // --- [CONTENTS]

    pub async fn inspect<A: Address, V: Value>(&self) -> Result<Inspection<A, V>, StateFailure> {
        let loaded = self.load_current(|_| true).await?;
        Ok(loaded.map_or_else(
            || Inspection { state: Snapshot::default(), claims: Vec::new(), readers: None },
            |Loaded { head: Head { status: Active { claims, .. }, vault, .. }, state, .. }| {
                let claims = claims.into_iter().filter(|record| !record.ended).map(|record| (record.holder, record.scope)).collect();
                Inspection { state, claims, readers: vault.map(|vault| vault.readers) }
            },
        ))
    }

    pub async fn read<A: Address, V: Value>(&self, scope: &Scope) -> Result<Snapshot<A, V>, StateFailure> {
        let loaded = self.load_current(|record| scope.conflict(&record.scope).is_some()).await?;
        Ok(loaded.map_or_default(|loaded| loaded.state.within(scope)))
    }

    pub fn changes(&self, scope: &Scope, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<> {
        changes(Scoped { partition: self.clone(), scope: scope.clone() }, interval)
    }

    async fn load_current<A: Address, V: Value>(&self, included: impl Fn(&ClaimRecord) -> bool) -> Result<Option<Loaded<A, V>>, StateFailure> {
        match self.read_head().await? {
            Some(head) => self.load(self.active(head)?, included).await.map(Some),
            None => Ok(None),
        }
    }

    pub(crate) async fn load<A: Address, V: Value>(&self, mut head: Head<Active>, included: impl Fn(&ClaimRecord) -> bool) -> Result<Loaded<A, V>, StateFailure> {
        loop {
            match self.records(&head, &included).await? {
                Some(records) => {
                    let state = self.decode(&records).await?;
                    break Ok(Loaded { head, seal: records.seal, state });
                }
                None => head = self.active(self.read_head().await?.ok_or_else(|| self.altered())?)?,
            }
        }
    }

    pub(crate) async fn decode<A: Address, V: Value>(&self, records: &Records) -> Result<Snapshot<A, V>, StateFailure> {
        let (store, lists) = (Arc::clone(&self.store), Arc::clone(&records.lists));
        let decoding = spawn_blocking(move || {
            let changes = lists.iter().map(|(path, list)| decode::<Vec<Change<A, V>>>(&*store, path, list)).collect::<Result<Vec<_>, _>>()?;
            Ok::<_, StateFailure>(Snapshot::default().replayed(changes.iter().flatten()))
        });
        decoding.await.map_err(Error::from)?
    }

    pub(crate) async fn records(&self, head: &Head<Active>, included: impl Fn(&ClaimRecord) -> bool) -> Result<Option<Records>, StateFailure> {
        let seal = Seal::of(head.vault.as_ref(), self.key.as_deref())?;
        let logs = head.status.claims.iter().filter(|record| included(record)).collect::<Vec<_>>();
        let (checkpoint, entries) = tokio::join!(self.checkpoint_list(head.status.checkpoint, &seal), self.log_lists(&logs, &seal));
        match checkpoint?.zip(entries?).map(|(checkpoint, entries)| checkpoint.into_iter().chain(entries).collect::<Arc<[_]>>()) {
            Some(lists) if logs.is_empty() => Ok(Some(Records { seal, lists })),
            lists => {
                let current = self.read_head().await?;
                let names_logs = logs.iter().all(|log| current.iter().flat_map(Head::claims).any(|record| record.id == log.id));
                let names_checkpoint = current.as_ref().and_then(Head::checkpoint) == head.status.checkpoint;
                match lists {
                    Some(lists) => Ok(names_logs.then_some(Records { seal, lists })),
                    None if names_logs && names_checkpoint => Err(self.altered()),
                    None => Ok(None),
                }
            }
        }
    }

    async fn checkpoint_list(&self, checkpoint: Option<Uuid>, seal: &Seal) -> Result<Option<Vec<(Path, Vec<u8>)>>, StateFailure> {
        let Some(path) = checkpoint.map(|id| self.checkpoint(id)) else { return Ok(Some(Vec::new())) };
        let stored = self.store.read(&path).await?;
        stored.map(|stored| Ok(vec![(path.clone(), seal.open(&path, &stored.bytes)?)])).transpose()
    }

    async fn log_lists(&self, logs: &[&ClaimRecord], seal: &Seal) -> Result<Option<Vec<(Path, Vec<u8>)>>, StateFailure> {
        let listed = if logs.is_empty() { Vec::new() } else { self.store.list(&self.claims()).await? };
        let positions = logs.iter().flat_map(|record| {
            let journal = self.journal(record.id);
            let last = journal.listed(&listed).last().copied().unwrap_or_default();
            (record.compacted + 1..=last).map(move |position| (journal.clone(), position))
        });
        let reading = stream::iter(positions).map(async |(journal, position)| {
            let entry = journal.read(position).await?;
            let path = journal.path(position);
            let list = entry.map(|entry| match entry {
                Entry::Written(sealed) => seal.open(&path, &sealed),
                Entry::Closed => Ok(EMPTY.to_vec()),
            });
            Ok::<_, StateFailure>(list.transpose()?.map(|list| (path, list)))
        });
        Ok(reading.buffered(MAX_CONCURRENT_REQUESTS).try_collect::<Vec<_>>().await?.into_iter().collect())
    }

    // --- [READERS]

    pub async fn readers(&self) -> Result<Option<Readers>, StateFailure> {
        match self.read_head().await? {
            Some(head) if !head.is_plain() => head.vault.map(|vault| vault.verify_reader(self.key.as_deref())).transpose(),
            Some(_) | None => self.inherited_readers().await,
        }
    }

    pub(crate) async fn inherited_readers(&self) -> Result<Option<Readers>, StateFailure> {
        let Some(key) = self.key.as_deref() else { return Ok(None) };
        let ancestors = stream::iter(iter::successors(self.root.parent(), Path::parent)).then(async |root| Self { root, ..self.clone() }.read_head().await);
        let nearest = pin!(ancestors.try_filter_map(|head| ready(Ok(head.and_then(|head| head.vault))))).try_next().await?;
        let vault = match nearest {
            Some(vault) => Some(vault),
            None => self.vault_beside(key).await?,
        };
        match vault {
            Some(vault) if vault.readers.shares(key) => vault.verify_reader(Some(key)).map(Some),
            Some(_) => Err(StateFailure::Key(KeyFault::Excluded)),
            None => Ok(Some(key.readers().clone())),
        }
    }

    async fn vault_beside(&self, key: &StateKey) -> Result<Option<Vault>, StateFailure> {
        let beside = Self { root: self.root.parent().unwrap_or_default(), ..self.clone() }.children().await?;
        let active = beside.into_iter().filter(|(_, head)| matches!(head.status, Status::Active(_)));
        Ok(active.filter_map(|(_, head)| head.vault).find(|vault| vault.readers.shares(key)))
    }

    pub(crate) fn require_reader(&self, readers: &Readers) -> Result<(), StateFailure> { self.key.as_deref().is_some_and(|key| readers.shares(key)).ok_or(StateFailure::Key(KeyFault::Departing)) }

    // --- [HEADS]

    pub(crate) fn head(&self) -> Object<Head> { Object::new(&self.store, self.head_path()) }

    pub(crate) async fn read_head(&self) -> Result<Option<Head>, StateFailure> { Ok(self.head().read().await?.map(|(_, head)| head)) }

    pub(crate) async fn first_head(&self) -> Result<Head<Active>, StateFailure> {
        let (readers, ancestors) = tokio::join!(self.inherited_readers(), self.ancestors());
        if ancestors?.is_empty() {
            self.require_conditional_writes().await?;
        }
        Ok(Head::new(Vault::create(readers?)?.0))
    }

    async fn require_conditional_writes(&self) -> Result<(), StateFailure> {
        let (store, trial) = (&*self.store, self.checkpoint(Uuid::new_v4()));
        let trying = async {
            let created = write_confirmed(store, &trial, None, &Bytes::new()).await?.ok_or_else(|| StateFailure::altered(&trial))?;
            require_conditional_writes(store, &trial, &created, [b"first".as_slice(), b"second"].map(Bytes::from_static)).await
        };
        let (proven, removed) = (trying.await, store.remove(&trial).await);
        proven?;
        Ok(removed?)
    }

    pub(crate) fn active(&self, Head { lineage, vault, status }: Head) -> Result<Head<Active>, StateFailure> {
        match status {
            Status::Active(status) => Ok(Head { lineage, vault, status }),
            Status::Arriving { from, holder, .. } => Err(StateFailure::Arriving { partition: self.name(), from, holder: Box::new(holder) }),
            Status::Moved { to } => Err(StateFailure::Moved { partition: self.name(), to }),
        }
    }

    // --- [RECORDS]

    pub(crate) async fn save(&self, changes: Vec<u8>, seal: &Seal) -> Result<Option<Uuid>, StateFailure> {
        if changes == EMPTY {
            return Ok(None);
        }
        let id = Uuid::new_v4();
        let path = self.checkpoint(id);
        write_confirmed(&*self.store, &path, None, &seal.seal(&path, changes)?).await?.ok_or_else(|| StateFailure::altered(&path))?;
        Ok(Some(id))
    }

    pub(crate) async fn list_records(&self) -> Result<Vec<Path>, StateFailure> {
        let (checkpoints, claims) = (self.checkpoints(), self.claims());
        let (saved, logs) = tokio::join!(self.store.list(&checkpoints), self.store.list(&claims));
        let is_identity = |folder: &Path| folder.filename().is_some_and(|name| name.parse::<Uuid>().is_ok());
        let saved = saved?.into_iter().filter(|key| key.parent().as_ref() == Some(&checkpoints) && is_identity(key));
        let logs = logs?.into_iter().filter(|key| {
            key.filename().is_some_and(|name| name == LEASE || name.parse::<u64>().is_ok()) && key.parent().is_some_and(|log| log.parent().as_ref() == Some(&claims) && is_identity(&log))
        });
        Ok(saved.chain(logs).collect())
    }

    pub(crate) async fn list_attachments(&self) -> Result<Vec<Path>, StateFailure> { Ok(self.store.list(&self.attachments()).await?) }

    pub(crate) async fn remove_superseded(&self, Superseded { ended, listed }: Superseded, Head { status: next, .. }: &Head<Active>, fence: &Fence) {
        let checkpoint = next.checkpoint.map(|id| self.checkpoint(id));
        let is_named = |key: &Path| checkpoint.as_ref() == Some(key) || next.claims.iter().any(|record| key.prefix_matches(&self.log(record.id)));
        let leaseholder = |key: &Path| key.parent().filter(|_| key.filename() == Some(LEASE))?.filename()?.parse::<Uuid>().ok();
        let unused = stream::iter(listed.into_iter().filter(|key| !is_named(key))).map(async |key| match leaseholder(&key).filter(|claim| *claim != fence.claim && !ended.contains(claim)) {
            Some(waiting) => self.is_abandoned(waiting, Some(fence)).await.is_ok_and(|abandoned| abandoned).then_some(key),
            None => Some(key),
        });
        drop(self.remove_records(unused.buffer_unordered(MAX_CONCURRENT_REQUESTS).filter_map(ready).collect().await).await);
    }

    pub(crate) async fn remove_records(&self, keys: Vec<Path>) -> Result<(), StateFailure> {
        let removing = stream::iter(keys).map(async |key| self.store.remove(&key).await).buffer_unordered(MAX_CONCURRENT_REQUESTS);
        Ok(removing.fold(Ok(()), async |removed, result| removed.and(result)).await?)
    }

    // --- [NAMES]

    pub(crate) fn name(&self) -> String { self.root.filename().unwrap_or_default().to_owned() }

    pub(crate) fn ended(&self) -> StateFailure { StateFailure::Ended { partition: self.name() } }

    fn altered(&self) -> StateFailure { StateFailure::altered(format_args!("a record that `{}` of {} names", self.head().path(), self.store)) }

    pub(crate) fn below(&self, listed: Vec<Path>) -> (Vec<Self>, Vec<Self>) {
        let is_own = |key: &Path| key.prefix_match(&self.root).is_none_or(|mut names| names.any(|name| RESERVED.contains(&name.as_ref())));
        listed.into_iter().filter(|key| !is_own(key) && *key != self.head_path()).partition_map(|key| {
            let place = |root| Self { root, ..self.clone() };
            if key.filename() == Some(HEAD) { Either::Left(place(key.parent().unwrap_or_default())) } else { Either::Right(place(key)) }
        })
    }

    fn head_path(&self) -> Path { self.root.clone().join(HEAD) }

    fn checkpoints(&self) -> Path { self.root.clone().join(CHECKPOINTS) }

    pub(crate) fn checkpoint(&self, id: Uuid) -> Path { self.checkpoints().join(id.to_string()) }

    fn claims(&self) -> Path { self.root.clone().join(CLAIMS) }

    fn log(&self, claim: Uuid) -> Path { self.claims().join(claim.to_string()) }

    pub(crate) fn journal(&self, claim: Uuid) -> Journal { Journal::new(&self.store, self.log(claim)) }

    pub(crate) fn lease_path(&self, claim: Uuid) -> Path { self.log(claim).join(LEASE) }

    fn attachments(&self) -> Path { self.root.clone().join(ATTACHMENTS) }

    pub(crate) fn attached_to(&self, address: &Subtree) -> Path { address.segments().fold(self.attachments(), Path::join) }
}
