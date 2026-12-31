use core::fmt::{self, Display};
use core::{future::ready, iter, mem, ptr, time::Duration};
use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use object_store::{Error, path::Path};
use percent_encoding::percent_decode_str;
use serde_json::value::RawValue;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, sleep_until};
use uuid::Uuid;

use crate::encryption::{Readers, Seal, StateKey};
use crate::errors::{KeyFault, StateFailure};
use crate::head::{Active, ClaimRecord, Contents, Head, Stage, Superseded};
use crate::lease::{Fence, has_passed};
use crate::object::{Object, Revision};
use crate::records::{Address, Change, RawAddress, Snapshot, Value};
use crate::scope::{Holder, Scope, Subtree};
use crate::store::{Store, Stored, decode, write_confirmed};

// --- [VALUES] --------------------------------------------------------------------------

const HEAD: &str = "head";

const ATTACHMENTS: &str = "attachments";

const CHECKPOINTS: &str = "checkpoints";

const CLAIMS: &str = "claims";

const DOCUMENTS: &str = "documents";

const LEASE: &str = "lease";

const RESERVED: [&str; 5] = [HEAD, ATTACHMENTS, CHECKPOINTS, CLAIMS, DOCUMENTS];

const EMPTY: &[u8] = b"[]";

const FIRST: u64 = 1;

const CLOSED: Bytes = Bytes::from_static(b"closed");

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
    pub head: Head<Active>,
    pub seal: Seal,
    pub state: Snapshot<A, V>,
}

enum Record {
    Checkpoint(Uuid),
    Lease(Uuid),
    Entry(Uuid, u64),
}

// --- [PARTITIONS]

impl Partition {
    // --- [PLACES]

    pub fn child(&self, name: &str) -> Self { self.at(self.root.clone().join(if is_reserved(name) { format!("{name}~") } else { name.to_owned() })) }

    pub(crate) fn document_folder(&self) -> Path { self.root.clone().join(DOCUMENTS) }

    pub(crate) fn document_place(&self, name: &str) -> Self { self.at(self.document_folder()).child(name) }

    pub(crate) fn is_document(&self) -> bool { self.root.parent().is_some_and(|folder| folder.filename() == Some(DOCUMENTS)) }

    pub(crate) fn at(&self, root: Path) -> Self { Self { root, ..self.clone() } }

    fn around(&self) -> Option<Self> {
        let folder = self.root.parent()?;
        Some(self.at(if self.is_document() { folder.parent()? } else { folder }))
    }

    pub async fn stored(&self) -> Result<BTreeSet<Path>, StateFailure> { Ok(self.children().await?.into_iter().map(|(child, _)| child.root).collect()) }

    async fn children(&self) -> Result<Vec<(Self, Head)>, StateFailure> {
        let folders = self.store.folders(&self.root).await?.into_iter().filter(|folder| folder.filename().is_some_and(|name| !RESERVED.contains(&name)));
        let reading = stream::iter(folders).map(async |root| {
            let child = self.at(root);
            Ok::<_, StateFailure>(child.read_head().await?.map(|head| (child, head)))
        });
        reading.buffered(MAX_CONCURRENT_REQUESTS).try_filter_map(|child| ready(Ok(child))).try_collect().await
    }

    pub async fn location(&self) -> Result<Option<Uuid>, StateFailure> { Ok(self.current().await?.and_then(|head| head.lineage.last().copied())) }

    // --- [CONTENTS]

    pub async fn inspect<A: Address, V: Value>(&self) -> Result<Inspection<A, V>, StateFailure> {
        let loaded = self.load(self.current().await?, |_| true).await?;
        Ok(loaded.map_or_else(
            || Inspection { state: Snapshot::default(), claims: Vec::new(), readers: None },
            |Loaded { head, state, .. }| {
                let claims = head.stage.claims.into_iter().filter(|record| !record.ended).map(|record| (record.holder, record.scope)).collect();
                Inspection { state, claims, readers: head.vault.map(|vault| vault.readers) }
            },
        ))
    }

    pub async fn read<A: Address, V: Value>(&self, scope: &Scope) -> Result<Snapshot<A, V>, StateFailure> {
        let loaded = self.load(self.current().await?, |record| scope.conflict(&record.scope).is_some()).await?;
        Ok(loaded.map_or_default(|loaded| loaded.state.within(scope)))
    }

    pub(crate) async fn load<A: Address, V: Value>(&self, mut head: Option<Head<Active>>, included: impl Fn(&ClaimRecord) -> bool) -> Result<Option<Loaded<A, V>>, StateFailure> {
        while let Some(current) = head {
            let seal = Seal::of(current.vault.as_ref(), self.key.as_deref())?;
            if let Some(lists) = self.lists(&current, &seal, &included).await? {
                let state = self.decode(lists).await?;
                return Ok(Some(Loaded { head: current, seal, state }));
            }
            head = self.current().await?;
        }
        Ok(None)
    }

    async fn decode<A: Address, V: Value>(&self, lists: Vec<(Path, Vec<u8>)>) -> Result<Snapshot<A, V>, StateFailure> {
        let store = Arc::clone(&self.store);
        let decoding = spawn_blocking(move || {
            let changes = lists.iter().map(|(path, list)| decode::<Vec<Change<A, V>>>(&*store, path, list)).collect::<Result<Vec<_>, _>>()?;
            Ok::<_, StateFailure>(Snapshot::default().replayed(changes.iter().flatten()))
        });
        decoding.await.map_err(Error::from)?
    }

    async fn lists(&self, head: &Head<Active>, seal: &Seal, included: impl Fn(&ClaimRecord) -> bool) -> Result<Option<Vec<(Path, Vec<u8>)>>, StateFailure> {
        let logs = head.stage.claims.iter().filter(|record| included(record)).collect::<Vec<_>>();
        let listed = if logs.is_empty() { Vec::new() } else { self.list_claims().await? };
        let entries = logs.iter().flat_map(|record| (record.compacted + 1..=self.last_entry(record.id, &listed).unwrap_or_default()).map(move |position| self.entry(record.id, position)));
        let reading = stream::iter(self.saved(head.stage.contents.as_ref()).into_iter().chain(entries)).map(async |path| {
            let stored = self.store.read(&path).await?;
            let list = stored.map(|stored| if stored.bytes == CLOSED { Ok(EMPTY.to_vec()) } else { seal.open(&path, &stored.bytes) }).transpose()?;
            Ok::<_, StateFailure>(list.map(|list| (path, list)))
        });
        let lists = reading.buffered(MAX_CONCURRENT_REQUESTS).try_collect::<Vec<_>>().await?.into_iter().collect::<Option<Vec<_>>>();
        if lists.is_some() && logs.is_empty() {
            return Ok(lists);
        }
        let current = self.read_head().await?;
        let names_logs = logs.iter().all(|log| current.iter().flat_map(Head::claims).any(|record| record.id == log.id));
        let is_altered = lists.is_none() && names_logs && current.as_ref().and_then(Head::contents) == head.stage.contents.as_ref();
        (!is_altered).ok_or_else(|| StateFailure::altered(format_args!("a record that `{}` of {} names", self.head_path(), self.store)))?;
        Ok(lists.filter(|_| names_logs))
    }

    pub(crate) async fn is_vacant(&self, head: &Head<Active>) -> Result<bool, StateFailure> {
        if head.stage.contents.is_some() {
            return Ok(false);
        }
        let lists = self.lists(head, &Seal::of(head.vault.as_ref(), self.key.as_deref())?, |_| true).await?;
        Ok(lists.is_some_and(|lists| lists.iter().all(|(_, list)| list == EMPTY)))
    }

    // --- [READERS]

    pub async fn readers(&self) -> Result<Option<Readers>, StateFailure> {
        match self.read_head().await? {
            Some(Head { vault: Some(vault), .. }) => vault.verify_reader(self.key.as_deref()).map(Some),
            Some(Head { stage: Stage::Arriving { .. } | Stage::Moved { .. }, .. }) => Ok(None),
            Some(Head { stage: Stage::Active(_) | Stage::Removed { .. }, .. }) | None => self.inherited(self.ancestors().await?.into_iter().map(|(_, head)| head)).await,
        }
    }

    pub(crate) async fn inherited(&self, above: impl IntoIterator<Item = Head<Active>>) -> Result<Option<Readers>, StateFailure> {
        let Some(key) = self.key.as_deref() else { return Ok(None) };
        let vault = match above.into_iter().find_map(|head| head.vault) {
            Some(vault) => Some(vault),
            None => {
                let beside = self.around().unwrap_or_else(|| self.clone()).children().await?;
                beside.into_iter().filter(|(_, head)| matches!(head.stage, Stage::Active(_))).filter_map(|(_, head)| head.vault).find(|vault| vault.readers.shares(key))
            }
        };
        match vault {
            Some(vault) if vault.readers.shares(key) => vault.verify_reader(Some(key)).map(Some),
            Some(_) => Err(StateFailure::Key(KeyFault::Excluded)),
            None => Ok(Some(key.readers().clone())),
        }
    }

    pub(crate) fn require_reader(&self, readers: &Readers) -> Result<(), StateFailure> { self.key.as_deref().is_some_and(|key| readers.shares(key)).ok_or(StateFailure::Key(KeyFault::Departing)) }

    // --- [HEADS]

    pub(crate) fn head(&self) -> Object<Head> { Object::new(&self.store, self.head_path()) }

    pub(crate) async fn stored_head(&self) -> Result<Option<(Stored, Head)>, StateFailure> { Ok(self.head().read().await?.filter(|(_, head)| !head.is_removed())) }

    pub(crate) async fn read_head(&self) -> Result<Option<Head>, StateFailure> { Ok(self.stored_head().await?.map(|(_, head)| head)) }

    pub(crate) async fn current(&self) -> Result<Option<Head<Active>>, StateFailure> { self.read_head().await?.map(|head| self.active(head)).transpose() }

    pub(crate) fn active(&self, Head { lineage, vault, stage }: Head) -> Result<Head<Active>, StateFailure> {
        match stage {
            Stage::Active(stage) => Ok(Head { lineage, vault, stage }),
            Stage::Arriving { from, holder, .. } => Err(StateFailure::Arriving { partition: self.name(), from, holder: Box::new(holder) }),
            Stage::Moved { to } => Err(StateFailure::Moved { partition: self.name(), to }),
            Stage::Removed { .. } => Ok(Head { lineage, vault, stage: Active::default() }),
        }
    }

    pub(crate) async fn ancestors(&self) -> Result<Vec<(Self, Head<Active>)>, StateFailure> {
        let reading = stream::iter(iter::successors(self.around(), Self::around)).map(async |ancestor| Ok::<_, StateFailure>(ancestor.current().await?.map(|head| (ancestor, head))));
        reading.buffered(MAX_CONCURRENT_REQUESTS).try_filter_map(|ancestor| ready(Ok(ancestor))).try_collect().await
    }

    pub(crate) async fn surveyed(&self, head: &Head<Active>, fence: Option<&Fence>, is_proven: &mut bool) -> Result<Option<Vec<Head<Active>>>, StateFailure> {
        let above = self.free_ancestors(fence).await?;
        if above.is_empty() && head.stage.is_blank() && !mem::replace(is_proven, true) {
            self.head().require_conditional_writes().await?;
            return Ok(None);
        }
        Ok(Some(above))
    }

    // --- [CHANGES]

    pub(crate) async fn change<R, E: From<StateFailure>>(&self, mut derive: impl AsyncFnMut(Option<&Head>) -> Result<Revision<Head, R>, E>) -> Result<R, E> {
        let object = self.head();
        let changing = object.revise(async |head: Option<&Head>| {
            let revision = derive(head.filter(|head| !head.is_removed())).await?;
            Ok(self.succeeding(head, revision).await?)
        });
        changing.await
    }

    pub(crate) async fn erase(&self, is_spent: impl AsyncFn(&Head) -> Result<bool, StateFailure>) -> Result<bool, StateFailure> {
        let (object, lasts, mut is_marked) = (self.head(), self.lease, false);
        loop {
            let mut marked = None;
            let marking = object.revise(async |head: Option<&Head>| {
                marked = None;
                let Some(head) = head.filter(|head| !is_marked || head.is_removed()) else { return Ok(Revision::Keep(true)) };
                if !is_marked && !is_spent(head).await? {
                    return Ok(Revision::Keep(false));
                }
                let deadline = Instant::now() + lasts / 2;
                let mark = Head { lineage: head.lineage.clone(), vault: None, stage: Stage::Removed { since: None, lasts } };
                let revision = self.succeeding(Some(head), Revision::Replace(mark, true)).await?;
                marked = matches!(revision, Revision::Replace(..)).then(|| (deadline, head.claims().iter().map(|record| record.id).collect()));
                Ok::<_, StateFailure>(revision)
            });
            let is_gone = marking.await?;
            let Some((deadline, ended)) = marked else { break Ok(is_gone) };
            is_marked = true;
            tokio::select! {
                biased;
                () = sleep_until(deadline) => (),
                cleared = self.clear(ended) => break cleared.map(|()| true),
            }
        }
    }

    async fn succeeding<R>(&self, head: Option<&Head>, next: Revision<Head, R>) -> Result<Revision<Head, R>, StateFailure> {
        let is_written = matches!(next, Revision::Replace(..) | Revision::Continue(_));
        let Some(Head { lineage, stage: Stage::Removed { since, lasts }, .. }) = head.filter(|_| is_written) else { return Ok(next) };
        let Some((Stored { modified, .. }, _)) = self.head().read().await? else { return Ok(Revision::Outdated) };
        let began = since.unwrap_or(modified);
        if has_passed(began, *lasts, modified) {
            return Ok(next);
        }
        OptionFuture::from(since.map(|_| sleep(*lasts / 60))).await;
        Ok(Revision::Continue(Head { lineage: lineage.clone(), vault: None, stage: Stage::Removed { since: Some(began), lasts: *lasts } }))
    }

    async fn clear(&self, ended: BTreeSet<Uuid>) -> Result<(), StateFailure> {
        let (listed, attached) = tokio::join!(self.list_records(), self.list_attached());
        let superseded = Superseded { ended, listed: listed? };
        let unused = self.unused(Active { superseded, ..Active::default() }, None).await;
        self.remove_all(unused.into_iter().chain(attached?)).await?;
        Ok(self.store.remove(&self.head_path()).await?)
    }

    // --- [FOLDING]

    pub(crate) async fn compacted(&self, head: Head<Active>, written: Vec<(Path, Vec<u8>)>, seal: &Seal) -> Result<Option<Head<Active>>, StateFailure> {
        let ended = head.stage.ended();
        let is_settled = written.is_empty() && ended.is_empty() && seal.vault() == head.vault.as_ref();
        let folding = async { if is_settled { Ok(Some(head.stage.clone())) } else { self.fold(&head, written, self, seal).await } };
        let (listed, folded) = tokio::join!(self.list_records(), folding);
        let superseded = Superseded { ended, listed: listed.unwrap_or_default() };
        Ok(folded?.map(|stage| Head { lineage: head.lineage, vault: seal.vault().cloned(), stage: Active { superseded, ..stage } }))
    }

    pub(crate) async fn fold(&self, head: &Head<Active>, written: Vec<(Path, Vec<u8>)>, to: &Self, seal: &Seal) -> Result<Option<Active>, StateFailure> {
        let (current, contents) = (Seal::of(head.vault.as_ref(), self.key.as_deref())?, head.stage.contents.as_ref());
        if let Some(value) = self.value(head, &current)? {
            return to.sealed(value, seal).map(|value| Some(head.stage.folded(Some(value))));
        }
        let Some(lists) = self.lists(head, &current, |record| record.ended).await? else { return Ok(None) };
        let checkpoint = self.saved(contents);
        let is_changed = lists.iter().chain(&written).any(|(path, list)| Some(path) != checkpoint.as_ref() && list != EMPTY);
        if ptr::eq(self, to) && seal.vault() == head.vault.as_ref() && !is_changed {
            return Ok(Some(head.stage.folded(contents.cloned())));
        }
        let folded = self.decode::<RawAddress, Box<RawValue>>(lists.into_iter().chain(written).collect()).await?;
        Ok(Some(head.stage.folded(to.save(&folded.changes(), seal).await?)))
    }

    async fn save(&self, changes: &[Change<RawAddress, Box<RawValue>>], seal: &Seal) -> Result<Option<Contents>, StateFailure> {
        if changes.is_empty() {
            return Ok(None);
        }
        let id = Uuid::new_v4();
        let path = self.checkpoint(id);
        write_confirmed(&*self.store, &path, None, &seal.seal(&path, serde_json::to_vec(changes)?)?.into()).await?.ok_or_else(|| StateFailure::altered(&path))?;
        Ok(Some(Contents::Checkpoint(id)))
    }

    pub(crate) fn value(&self, head: &Head<Active>, seal: &Seal) -> Result<Option<serde_json::Value>, StateFailure> {
        match &head.stage.contents {
            Some(Contents::Plain(value)) => Ok(Some(value.clone())),
            Some(Contents::Sealed(value)) => decode(&*self.store, &self.root, &seal.open(&self.root, value)?).map(Some),
            Some(Contents::Checkpoint(_)) | None => Ok(None),
        }
    }

    pub(crate) fn sealed(&self, value: serde_json::Value, seal: &Seal) -> Result<Contents, StateFailure> {
        Ok(match seal.vault() {
            Some(_) => Contents::Sealed(seal.seal(&self.root, serde_json::to_vec(&value)?)?),
            None => Contents::Plain(value),
        })
    }

    // --- [RECORDS]

    pub(crate) async fn list_records(&self) -> Result<Vec<Path>, StateFailure> {
        if self.is_document() {
            return Ok(Vec::new());
        }
        let checkpoints = self.root.clone().join(CHECKPOINTS);
        let (saved, logs) = tokio::join!(self.store.list(&checkpoints), self.list_claims());
        Ok(saved?.into_iter().chain(logs?).filter(|key| self.record(key).is_some()).collect())
    }

    pub(crate) async fn list_attached(&self) -> Result<Vec<Path>, StateFailure> { if self.is_document() { Ok(Vec::new()) } else { Ok(self.store.list(&self.attachments()).await?) } }

    pub(crate) async fn list_claims(&self) -> Result<Vec<Path>, StateFailure> { Ok(self.store.list(&self.claims()).await?) }

    pub(crate) async fn sweep(&self, active: Active, fence: Option<&Fence>) { drop(self.remove_all(self.unused(active, fence).await).await); }

    async fn unused(&self, Active { claims, contents, superseded: Superseded { ended, listed }, .. }: Active, fence: Option<&Fence>) -> Vec<Path> {
        let is_named = |claim: Uuid| claims.iter().any(|record| record.id == claim);
        let judging = stream::iter(listed).map(async |key| {
            let is_unused = match self.record(&key) {
                Some(Record::Checkpoint(id)) => contents != Some(Contents::Checkpoint(id)),
                Some(Record::Entry(claim, _)) => !is_named(claim),
                Some(Record::Lease(claim)) if is_named(claim) => false,
                Some(Record::Lease(claim)) if ended.contains(&claim) || fence.is_some_and(|fence| fence.claim == claim) => true,
                Some(Record::Lease(claim)) => self.is_abandoned(claim, fence).await.is_ok_and(|is_abandoned| is_abandoned),
                None => false,
            };
            is_unused.then_some(key)
        });
        judging.buffer_unordered(MAX_CONCURRENT_REQUESTS).filter_map(ready).collect().await
    }

    pub(crate) async fn remove_all(&self, keys: impl IntoIterator<Item = Path>) -> Result<(), StateFailure> {
        let removing = stream::iter(keys).map(async |key| self.store.remove(&key).await).buffer_unordered(MAX_CONCURRENT_REQUESTS);
        Ok(removing.fold(Ok(()), async |removed, result| removed.and(result)).await?)
    }

    pub(crate) async fn close_log(&self, claim: Uuid) -> Result<(), StateFailure> {
        let mut position = self.last_entry(claim, &self.store.list(&self.claims().join(claim.to_string())).await?).unwrap_or(FIRST);
        while write_confirmed(&*self.store, &self.entry(claim, position), None, &CLOSED).await?.is_none() {
            position += 1;
        }
        Ok(())
    }

    pub(crate) fn last_entry(&self, claim: Uuid, listed: &[Path]) -> Option<u64> {
        listed.iter().filter_map(|key| if let Record::Entry(of, position) = self.record(key)? { (of == claim).then_some(position) } else { None }).max()
    }

    // --- [NAMES]

    pub(crate) fn name(&self) -> String {
        let name = percent_decode_str(self.root.filename().unwrap_or_default()).decode_utf8_lossy();
        name.strip_suffix('~').filter(|unmarked| is_reserved(unmarked)).unwrap_or(&name).to_owned()
    }

    pub(crate) fn ended(&self) -> StateFailure { StateFailure::Ended { partition: self.name() } }

    fn head_path(&self) -> Path { self.root.clone().join(HEAD) }

    fn claims(&self) -> Path { self.root.clone().join(CLAIMS) }

    fn saved(&self, contents: Option<&Contents>) -> Option<Path> { if let Some(Contents::Checkpoint(id)) = contents { Some(self.checkpoint(*id)) } else { None } }

    pub(crate) fn checkpoint(&self, id: Uuid) -> Path { self.root.clone().join(CHECKPOINTS).join(id.to_string()) }

    pub(crate) fn entry(&self, claim: Uuid, position: u64) -> Path { self.claims().join(claim.to_string()).join(position.to_string()) }

    pub(crate) fn lease_of(&self, claim: Uuid) -> Object<Duration> { Object::new(&self.store, self.claims().join(claim.to_string()).join(LEASE)) }

    pub(crate) fn attachments(&self) -> Path { self.root.clone().join(ATTACHMENTS) }

    pub(crate) fn attached_to(&self, address: &Subtree) -> Path { address.segments().fold(self.attachments(), Path::join) }

    pub(crate) fn home(&self, key: &Path) -> Option<Path> {
        let depth = key.prefix_match(&self.root)?.position(|name| name.as_ref() != DOCUMENTS && RESERVED.contains(&name.as_ref()))?;
        Some(key.parts().take(self.root.parts_count() + depth).collect())
    }

    fn record(&self, key: &Path) -> Option<Record> {
        let mut names = key.prefix_match(&self.root)?;
        let (folder, id) = (names.next()?, names.next()?.as_ref().parse::<Uuid>().ok()?);
        match (folder.as_ref(), names.next(), names.next()) {
            (CHECKPOINTS, None, _) => Some(Record::Checkpoint(id)),
            (CLAIMS, Some(name), None) if name.as_ref() == LEASE => Some(Record::Lease(id)),
            (CLAIMS, Some(name), None) => Some(Record::Entry(id, name.as_ref().parse().ok()?)),
            _ => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_reserved(name: &str) -> bool { RESERVED.contains(&name.trim_end_matches('~')) }
