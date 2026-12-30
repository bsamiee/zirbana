use core::future::ready;
use std::collections::BTreeSet;

use futures::future::join;
use futures::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use uuid::Uuid;

use crate::document::{Contents, Document, Entry};
use crate::encryption::{Readers, Vault};
use crate::errors::StateFailure;
use crate::head::{Active, ClaimRecord, Head, Status};
use crate::lease::{Fence, LeaseGuard};
use crate::object::Revision;
use crate::partition::{EMPTY, Partition};
use crate::scope::{Holder, Scope};
use crate::store::write_confirmed;

// --- [VALUES] --------------------------------------------------------------------------

const MAX_CONCURRENT_COPIES: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

struct Tree {
    guard: LeaseGuard,
    partitions: Vec<Partition>,
    documents: Vec<Partition>,
    is_plain: bool,
}

struct Passage {
    attempt: Uuid,
    departures: Vec<Uuid>,
    readers: Option<Readers>,
    is_plain: bool,
}

impl Passage {
    fn readers(&self, was_sealed: bool) -> Option<Readers> { self.readers.clone().filter(|_| was_sealed || self.is_plain) }

    fn owns(&self, arrival: Option<&Uuid>) -> bool { arrival.is_some_and(|attempt| self.departures.contains(attempt)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    // --- [READERS]

    pub async fn share(&self, readers: &Readers, holder: &Holder, displaced: &[Self]) -> Result<(), StateFailure> {
        self.require_reader(readers)?;
        let Tree { guard, partitions, documents, is_plain } = Box::pin(self.claim_tree(holder, displaced)).await?;
        let sharing = async {
            let partitions = each(partitions, async |child| child.reseal(readers, is_plain, &guard.fence).await);
            let documents = each(documents, async |place| place.into_document::<serde_json::Value>().reseal(readers, is_plain).await);
            let (partitions, documents) = join(partitions, documents).await;
            partitions.and(documents)?;
            self.reseal(readers, true, &guard.fence).await
        };
        let shared = Box::pin(sharing).await;
        self.finish(&guard, shared).await
    }

    async fn reseal(&self, readers: &Readers, seals_plain: bool, fence: &Fence) -> Result<(), StateFailure> {
        let object = self.head();
        let resealing = object.revise(async |head: Option<&Head>| {
            let Some(head) = head.filter(|head| !head.is_moved() && (seals_plain || head.vault.is_some())) else { return Ok(Revision::Keep(None)) };
            let head = self.active(head.clone())?;
            let late = head.status.claims.iter().filter(|record| !record.ended && record.id != fence.claim).map(|record| record.id).collect::<BTreeSet<_>>();
            self.close_logs(&late).await?;
            let Some((head, superseded)) = self.refold(head.ending(&late), Some(readers.clone())).await? else { return Ok(Revision::Outdated) };
            fence.require_open()?;
            let next = head.without(fence.claim);
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), Some((next, superseded))))
        });
        if let Some((head, superseded)) = Box::pin(resealing).await? {
            self.remove_superseded(superseded, &head, fence).await;
        }
        Ok(())
    }

    // --- [MOVES]

    pub async fn transfer(&self, to: &Self, holder: &Holder, displaced: &[Self]) -> Result<(), StateFailure> {
        let Tree { guard, partitions, documents, is_plain } = match Box::pin(self.claim_tree(holder, displaced)).await {
            Err(StateFailure::Moved { .. }) => return Box::pin(self.settle(to)).await,
            tree => tree?,
        };
        let moving = async {
            let (head, passage) = self.depart(to, holder, is_plain, &guard.fence).await?;
            let partitions = each(partitions, async |child| child.copy(&child.beside(&self.root, to), &passage, holder, &guard.fence).await.map(drop));
            let documents = each(documents, async |place| {
                let arrival = place.beside(&self.root, to).into_document();
                place.into_document::<serde_json::Value>().copy(&arrival, &passage, &guard.fence).await
            });
            let (partitions, documents) = join(partitions, documents).await;
            partitions.and(documents)?;
            self.leave(to, &head, &guard.fence).await
        };
        match Box::pin(moving).await {
            Ok(()) => Box::pin(self.settle(to)).await,
            refused => self.finish(&guard, refused).await,
        }
    }

    async fn depart(&self, to: &Self, holder: &Holder, is_plain: bool, fence: &Fence) -> Result<(Head<Active>, Passage), StateFailure> {
        let arrival = match Box::pin(to.claim_tree(holder, &[])).await {
            Err(StateFailure::Arriving { .. } | StateFailure::Moved { .. }) => to.ancestors().await.map(|_| None)?,
            tree => Some(tree?.guard),
        };
        let departing = async {
            let object = self.head();
            let recording = object.revise(async |head: Option<&Head>| {
                let head = head.and_then(|head| head.claimed_by(fence.claim)).ok_or_else(|| fence.lost())?.departing(fence.claim);
                Ok::<_, StateFailure>(Revision::Replace(head.clone().into(), head.status.departures))
            });
            let departures = recording.await?;
            let is_arriving = to.read_head().await?.is_some_and(|head| matches!(head.status, Status::Arriving { .. }));
            (is_arriving || to.is_vacant_below().await?).ok_or_else(|| occupied(to))?;
            let known = [if is_plain { None } else { self.readers().await? }, to.readers().await?];
            let readers = to.key.as_deref().map(|key| known.into_iter().flatten().find(|readers| readers.shares(key)).unwrap_or_else(|| key.readers().clone()));
            let passage = Passage { attempt: fence.claim, departures, readers, is_plain };
            let copied = Box::pin(self.copy(to, &passage, holder, fence)).await?;
            Ok::<_, StateFailure>((copied.ok_or_else(|| self.ended())?, passage))
        };
        let departed = departing.await;
        match &arrival {
            Some(guard) => to.finish(guard, departed).await,
            None => departed,
        }
    }

    async fn copy(&self, to: &Self, passage: &Passage, holder: &Holder, fence: &Fence) -> Result<Option<Head<Active>>, StateFailure> {
        let (head, changes) = loop {
            let Some(head) = self.read_head().await?.filter(|head| !head.is_moved()) else { return Ok(None) };
            let head = self.active(head)?;
            if let Some(records) = self.records(&head, |record| record.ended).await? {
                break (head, records.joined()?);
            }
        };
        let (vault, seal) = Vault::create(passage.readers(head.vault.is_some()))?;
        let destination = to.head();
        let arriving = destination.revise(async |found: Option<&Head>| {
            let is_free = match found.map(|found| (&found.lineage, &found.status)) {
                Some((lineage, Status::Arriving { .. })) => passage.owns(lineage.last()),
                Some((lineage, Status::Moved { .. })) => head.lineage.starts_with(lineage),
                Some((lineage, Status::Active(_))) => !lineage.starts_with(&head.lineage) && to.is_vacant(found).await?,
                None => true,
            };
            is_free.ok_or_else(|| found.and_then(|found| to.active(found.clone()).err()).unwrap_or_else(|| occupied(to)))?;
            fence.require_open()?;
            let status = Status::Arriving { from: self.to_string(), holder: holder.clone(), checkpoint: to.save(changes.clone(), &seal).await? };
            Ok::<_, StateFailure>(Revision::Replace(head.arriving(passage.attempt, vault.clone(), status), ()))
        });
        Box::pin(arriving).await?;
        self.copy_attachments(to).await?;
        Ok(Some(head))
    }

    async fn copy_attachments(&self, to: &Self) -> Result<(), StateFailure> {
        let (stored, arrived) = tokio::join!(self.attached(), to.attached());
        let (stored, arrived) = (stored?, arrived?);
        each(&stored - &arrived, async |name| {
            let [from, target] = [self, to].map(|place| place.root.parts().chain(name.parts()).collect::<Path>());
            let source = self.store.read(&from).await?.ok_or_else(|| StateFailure::altered(format_args!("`{from}` of {}", self.store)))?;
            write_confirmed(&*to.store, &target, None, &source.bytes).await?.map(drop).ok_or_else(|| StateFailure::conflict(&target, "already holds other contents"))
        })
        .await
    }

    async fn leave(&self, to: &Self, departed: &Head<Active>, fence: &Fence) -> Result<(), StateFailure> {
        let (object, expected) = (self.head(), Head::from(departed.clone()));
        let leaving = object.revise(async |head: Option<&Head>| {
            (head == Some(&expected)).ok_or_else(|| fence.lost())?;
            fence.require_open()?;
            Ok::<_, StateFailure>(Revision::Replace(departed.moved(fence.claim, to.to_string()), ()))
        });
        leaving.await
    }

    // --- [ARRIVALS]

    async fn settle(&self, to: &Self) -> Result<(), StateFailure> {
        let Some(Head { lineage, vault, status: Status::Moved { to: place } }) = self.read_head().await? else { return Err(self.ended()) };
        let arrived = to.read_head().await?.filter(|head| head.lineage == lineage).ok_or_else(|| StateFailure::Moved { partition: self.name(), to: place })?;
        let Status::Arriving { .. } = arrived.status else { return to.active(arrived).map(drop) };
        let attempt = lineage.last().copied().ok_or_else(|| self.ended())?;
        let passage = Passage { attempt, departures: vec![attempt], readers: arrived.vault.map(|vault| vault.readers), is_plain: vault.is_none() };
        let (partitions, documents) = self.below(self.store.list(&self.root).await?);
        let partitions = each(partitions, async |child| child.vacate(&child.beside(&self.root, to), attempt).await);
        let documents = each(documents, async |place| {
            let arrival = place.beside(&self.root, to).into_document();
            place.into_document::<serde_json::Value>().vacate(&arrival, &passage).await
        });
        let (partitions, documents) = join(partitions, documents).await;
        partitions.and(documents)?;
        let object = self.head();
        let clearing = object.revise(async |head: Option<&Head>| {
            let contents = self.list_contents().await?;
            let head = head.filter(|head| head.lineage == lineage).ok_or_else(|| self.ended())?;
            Ok::<_, StateFailure>(Revision::Replace(head.clone(), contents))
        });
        self.remove_records(clearing.await?).await?;
        to.activate(&lineage).await.map(drop)
    }

    async fn vacate(&self, to: &Self, attempt: Uuid) -> Result<(), StateFailure> {
        let object = self.head();
        let vacating = object.revise(async |head: Option<&Head>| {
            let Some(head) = head else { return Ok(Revision::Keep(Vec::new())) };
            let contents = self.list_contents().await?;
            let next = match &head.status {
                Status::Moved { .. } if to.activate(&head.lineage).await? => head.clone(),
                Status::Moved { .. } => return Ok(Revision::Keep(Vec::new())),
                Status::Active(_) | Status::Arriving { .. } => {
                    let active = self.active(head.clone())?;
                    let has_arrived = to.activate(&active.relocated(attempt)).await? || self.is_vacant(Some(head)).await?;
                    has_arrived.ok_or_else(|| StateFailure::altered(format_args!("the copy of {self} in {to}")))?;
                    active.moved(attempt, to.to_string())
                }
            };
            Ok::<_, StateFailure>(Revision::Replace(next, contents))
        });
        self.remove_records(vacating.await?).await
    }

    async fn activate(&self, lineage: &[Uuid]) -> Result<bool, StateFailure> {
        let object = self.head();
        let activating = object.revise(async |head: Option<&Head>| {
            Ok::<_, StateFailure>(match head.filter(|head| head.lineage == lineage) {
                Some(Head { vault, status: Status::Arriving { checkpoint, .. }, .. }) => {
                    let status = Active { checkpoint: *checkpoint, ..Active::default() };
                    Revision::Replace(Head { lineage: lineage.to_vec(), vault: vault.clone(), status }.into(), true)
                }
                Some(Head { status: Status::Active(_), .. }) => Revision::Keep(true),
                Some(Head { status: Status::Moved { .. }, .. }) | None => Revision::Keep(false),
            })
        });
        activating.await
    }

    async fn list_contents(&self) -> Result<Vec<Path>, StateFailure> {
        let (records, attachments) = tokio::join!(self.list_records(), self.list_attachments());
        Ok([records?, attachments?].concat())
    }

    async fn is_vacant(&self, head: Option<&Head>) -> Result<bool, StateFailure> {
        let Some(head) = head.filter(|head| !head.is_moved()) else { return Ok(true) };
        let records = self.records(&self.active(head.clone())?, |_| true).await?;
        records.map_or(Ok(false), |records| Ok(records.joined()? == EMPTY))
    }

    async fn is_vacant_below(&self) -> Result<bool, StateFailure> {
        let (partitions, documents) = self.below(self.store.list(&self.root).await?);
        let partitions = stream::iter(partitions).map(async |child| child.is_vacant(child.read_head().await?.as_ref()).await).buffer_unordered(MAX_CONCURRENT_COPIES);
        let documents = stream::iter(documents).map(async |place| place.into_document::<serde_json::Value>().is_vacant().await).buffer_unordered(MAX_CONCURRENT_COPIES);
        Ok(partitions.try_all(ready).await? && documents.try_all(ready).await?)
    }

    fn beside(&self, root: &Path, to: &Self) -> Self {
        let names = self.root.prefix_match(root).into_iter().flatten();
        Self { root: to.root.parts().chain(names).collect(), ..to.clone() }
    }

    async fn attached(&self) -> Result<BTreeSet<Path>, StateFailure> { Ok(self.list_attachments().await?.iter().filter_map(|key| key.prefix_match(&self.root).map(Iterator::collect)).collect()) }

    // --- [CLAIMS]

    async fn claim_tree(&self, holder: &Holder, displaced: &[Self]) -> Result<Tree, StateFailure> {
        let (record, displaces) = (ClaimRecord::new(holder, Scope::everything(), true), |place: &Self| displaced.iter().any(|partition| partition.root == place.root));
        let guard = self.acquire_lease(record.id).await?;
        let entering = self.enter(&record, &guard.fence, displaces(self), async |head| {
            let (partitions, documents) = self.below(self.store.list(&self.root).await?);
            let judging = stream::iter(&partitions).map(async |child| {
                let Some(head) = child.read_head().await?.filter(|head| !head.is_moved()) else { return Ok(None) };
                let rivals = child.rivals_to_end(&child.active(head)?.status, &record.scope, &guard.fence, displaces(child)).await?;
                Ok::<_, StateFailure>((!rivals.is_empty()).then_some((child, rivals)))
            });
            let judged = judging.buffer_unordered(MAX_CONCURRENT_COPIES).try_filter_map(|judged| ready(Ok(judged))).try_collect::<Vec<_>>().await?;
            each(judged, async |(child, rivals)| child.end(&rivals).await.map(drop)).await?;
            Ok((partitions, documents, head.vault.is_none()))
        });
        match Box::pin(entering).await {
            Ok((partitions, documents, is_plain)) => {
                guard.fence.lease.open();
                Ok(Tree { guard, partitions, documents, is_plain })
            }
            Err(refused) => {
                drop(self.store.remove(&guard.fence.lease_path()).await);
                Err(refused)
            }
        }
    }

    async fn finish<T>(&self, guard: &LeaseGuard, rewritten: Result<T, StateFailure>) -> Result<T, StateFailure> {
        guard.fence.lease.close();
        let withdrawn = self.withdraw(&guard.fence).await;
        drop(self.store.remove(&guard.fence.lease_path()).await);
        rewritten.and_then(|rewritten| withdrawn.map(|()| rewritten))
    }
}

// --- [DOCUMENTS]

impl Document<serde_json::Value> {
    async fn copy(&self, to: &Self, passage: &Passage, fence: &Fence) -> Result<(), StateFailure> {
        let object = self.object();
        let copying = object.revise(async |entry: Option<&Entry>| match entry {
            Some(entry @ Entry { contents: Contents::Reserved, .. }) => Ok::<_, StateFailure>(Revision::Replace(entry.clone(), Some(Contents::Reserved))),
            Some(Entry { contents: contents @ (Contents::Plain(_) | Contents::Sealed { .. }), .. }) => Ok(Revision::Keep(Some(contents.clone()))),
            Some(Entry { contents: Contents::Moved { .. }, .. }) | None => Ok(Revision::Keep(None)),
        });
        let Some(contents) = copying.await? else { return Ok(()) };
        fence.require_open()?;
        self.deposit(&contents, to, passage).await
    }

    async fn vacate(&self, to: &Self, passage: &Passage) -> Result<(), StateFailure> {
        let object = self.object();
        let vacating = object.revise(async |entry: Option<&Entry>| {
            let Some(Entry { contents, .. }) = entry.filter(|entry| !matches!(entry.contents, Contents::Moved { .. })) else { return Ok(Revision::Keep(())) };
            self.deposit(contents, to, passage).await?;
            Ok::<_, StateFailure>(Revision::Replace(Contents::Moved { to: to.to_string() }.into(), ()))
        });
        vacating.await
    }

    async fn deposit(&self, contents: &Contents, to: &Self, passage: &Passage) -> Result<(), StateFailure> {
        let (value, object) = (self.open(contents)?, to.object());
        let depositing = object.revise(async |found: Option<&Entry>| {
            let is_free = match found {
                None | Some(Entry { contents: Contents::Reserved | Contents::Moved { .. }, .. }) => true,
                Some(Entry { arrival, contents: Contents::Plain(_) | Contents::Sealed { .. } }) => passage.owns(arrival.as_ref()),
            };
            is_free.ok_or_else(|| occupied(&to.place))?;
            Ok::<_, StateFailure>(match (&value, found) {
                (None, None) => Revision::Keep(()),
                (None, Some(_)) => Revision::Replace(Contents::Reserved.into(), ()),
                (Some(value), _) => {
                    let contents = to.seal(value.clone(), passage.readers(matches!(contents, Contents::Sealed { .. })))?;
                    Revision::Replace(Entry { arrival: Some(passage.attempt), contents }, ())
                }
            })
        });
        depositing.await
    }

    async fn is_vacant(&self) -> Result<bool, StateFailure> {
        let object = self.object();
        let fencing = object.revise(async |entry: Option<&Entry>| {
            Ok::<_, StateFailure>(match entry {
                Some(entry @ Entry { contents: Contents::Reserved, .. }) => Revision::Replace(entry.clone(), true),
                Some(Entry { contents: Contents::Moved { .. }, .. }) | None => Revision::Keep(true),
                Some(Entry { contents: Contents::Plain(_) | Contents::Sealed { .. }, .. }) => Revision::Keep(false),
            })
        });
        fencing.await
    }
}

// --- [STEPS]

async fn each<T, Work: Future<Output = Result<(), StateFailure>>>(items: impl IntoIterator<Item = T>, work: impl Fn(T) -> Work) -> Result<(), StateFailure> {
    let working = stream::iter(items).map(work).buffer_unordered(MAX_CONCURRENT_COPIES);
    working.fold(Ok(()), async |settled: Result<(), StateFailure>, outcome| settled.and(outcome)).await
}

fn occupied(place: &Partition) -> StateFailure { StateFailure::conflict(place, "already holds state") }
