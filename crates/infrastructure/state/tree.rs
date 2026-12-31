use core::future::ready;
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use object_store::path::Path;
use uuid::Uuid;

use crate::encryption::{Readers, Seal};
use crate::errors::StateFailure;
use crate::head::{Active, ClaimRecord, Head, Stage};
use crate::lease::{Fence, LeaseGuard};
use crate::object::Revision;
use crate::partition::Partition;
use crate::records::Fingerprint;
use crate::scope::{Holder, Scope};
use crate::store::write_confirmed;

// --- [VALUES] --------------------------------------------------------------------------

const MAX_CONCURRENT_COPIES: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

struct Tree {
    guard: LeaseGuard,
    root: Place,
    places: Vec<Place>,
    is_plain: bool,
}

struct Passage<'transfer> {
    from: &'transfer Partition,
    to: &'transfer Partition,
    holder: &'transfer Holder,
    attempt: Uuid,
    readers: Option<Readers>,
    is_plain: bool,
    fence: Option<&'transfer Fence>,
}

impl Passage<'_> {
    fn readers(&self, was_sealed: bool) -> Option<Readers> { self.readers.clone().filter(|_| was_sealed || self.is_plain) }

    fn arrival(&self, place: &Partition) -> Partition { self.to.beside(place, self.from) }

    async fn confirm(&self) -> Result<(), StateFailure> {
        match self.fence {
            Some(fence) => fence.require_open(),
            None => self.to.read_head().await?.is_some_and(|head| !head.is_moved() && head.lineage.last() == Some(&self.attempt)).ok_or_else(|| self.to.ended()),
        }
    }
}

// --- [PLACES]

struct Place {
    partition: Partition,
    keys: Vec<Path>,
}

impl Place {
    async fn is_empty(&self, head: &Head<Active>, passage: &Passage<'_>) -> Result<bool, StateFailure> {
        let holds_blobs = !self.partition.attached(&self.keys).is_empty();
        Ok(!holds_blobs && self.partition.root != passage.from.root && self.partition.is_vacant(head).await?)
    }

    async fn copy(&self, passage: &Passage<'_>) -> Result<(), StateFailure> {
        while let Some(head) = self.partition.read_head().await?.filter(|head| !head.is_moved()) {
            let head = self.partition.active(head)?;
            if self.is_empty(&head, passage).await? || self.carry(&head, passage).await? {
                break;
            }
        }
        Ok(())
    }

    async fn carry(&self, head: &Head<Active>, passage: &Passage<'_>) -> Result<bool, StateFailure> {
        let (from, to) = (&self.partition, passage.arrival(&self.partition));
        let (of, lineage, is_root) = (Fingerprint::of(head)?, head.relocated(passage.attempt), from.root == passage.from.root);
        let carrying = to.change(async |found: Option<&Head>| {
            let Some(found) = found else { return Ok(Revision::Continue(Head::new().into())) };
            let is_free = match &found.stage {
                Stage::Arriving { of: copied, .. } if found.lineage == lineage && *copied == of => return Ok(Revision::Keep(true)),
                Stage::Arriving { .. } => !is_root || found.lineage.last().is_some_and(|attempt| head.stage.departures.contains(attempt)),
                Stage::Moved { .. } => !is_root || head.lineage.starts_with(&found.lineage),
                Stage::Active(_) | Stage::Removed { .. } => !(is_root && found.lineage.starts_with(&head.lineage)) && to.is_spent(found).await?,
            };
            is_free.ok_or_else(|| to.active(found.clone()).err().unwrap_or_else(|| occupied(&to)))?;
            let seal = Seal::create(passage.readers(head.vault.is_some()))?;
            let Some(Active { contents, .. }) = from.fold(head, Vec::new(), &to, &seal).await? else { return Ok(Revision::Keep(false)) };
            self.carry_attached(&to).await?;
            if from.read_head().await? != Some(head.clone().into()) {
                return Ok(Revision::Keep(false));
            }
            passage.confirm().await?;
            let stage = Stage::Arriving { from: from.to_string(), holder: passage.holder.clone(), of, contents };
            Ok::<_, StateFailure>(Revision::Replace(Head { lineage: lineage.clone(), vault: seal.vault().cloned(), stage }, true))
        });
        Box::pin(carrying).await
    }

    async fn carry_attached(&self, to: &Partition) -> Result<(), StateFailure> {
        let from = &self.partition;
        let attached = from.attached(&self.keys);
        if attached.is_empty() {
            return Ok(());
        }
        let arrived = to.attached(&to.list_attached().await?);
        each(&attached - &arrived, async |name| {
            let [source, target] = [from, to].map(|place| place.root.parts().chain(name.parts()).collect::<Path>());
            let stored = from.store.read(&source).await?.ok_or_else(|| StateFailure::altered(format_args!("`{source}` of {}", from.store)))?;
            write_confirmed(&*to.store, &target, None, &stored.bytes).await?.map(drop).ok_or_else(|| StateFailure::conflict(&target, "already holds other contents"))
        })
        .await
    }

    async fn leave(&self, passage: &Passage<'_>) -> Result<Option<Vec<Uuid>>, StateFailure> {
        let (from, to) = (&self.partition, passage.arrival(&self.partition));
        let leaving = from.change(async |head: Option<&Head>| {
            let Some(head) = head else { return Ok(Revision::Keep(None)) };
            let next = if head.is_moved() {
                head.clone()
            } else {
                let active = passage.fence.map_or_else(|| from.active(head.clone()), |fence| fence.held(Some(head)))?;
                if self.is_empty(&active, passage).await? {
                    return Ok(Revision::Keep(None));
                }
                if !self.carry(&active, passage).await? {
                    return Ok(Revision::Outdated);
                }
                active.moved(passage.attempt, to.to_string())
            };
            passage.confirm().await?;
            let lineage = next.lineage.clone();
            Ok::<_, StateFailure>(Revision::Replace(next, Some(lineage)))
        });
        Box::pin(leaving).await
    }

    async fn settle(&self, passage: &Passage<'_>) -> Result<(), StateFailure> {
        let (from, to) = (&self.partition, passage.arrival(&self.partition));
        loop {
            if let Some(lineage) = self.leave(passage).await? {
                if to.read_head().await?.is_some_and(|head| head.lineage == lineage) {
                    from.remove_all(self.keys.iter().cloned()).await?;
                    to.activate(&lineage).await?;
                }
                break Ok(());
            }
            let clearing = to.erase(async |found: &Head| {
                let is_vacated = match from.read_head().await? {
                    Some(head) => from.is_spent(&head).await?,
                    None => true,
                };
                let is_awaited = passage.to.read_head().await?.is_some_and(|root| root.lineage.last() == Some(&passage.attempt) && matches!(root.stage, Stage::Arriving { .. }));
                Ok(is_vacated && is_awaited && !matches!(&found.stage, Stage::Active(stage) if !stage.is_blank()))
            });
            Box::pin(clearing).await?;
            let leaving = from.erase(async |head: &Head| {
                passage.confirm().await?;
                from.is_spent(head).await
            });
            if Box::pin(leaving).await? {
                break from.remove_all(self.keys.iter().cloned()).await;
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    // --- [READERS]

    pub async fn share(&self, readers: &Readers, holder: &Holder, displaced: &[Self]) -> Result<(), StateFailure> {
        self.require_reader(readers)?;
        let Tree { guard, places, is_plain, .. } = Box::pin(self.claim_tree(holder, displaced)).await?;
        let sharing = async {
            each(places, async |Place { partition, .. }| partition.reseal(readers, is_plain, Some(&guard)).await).await?;
            self.reseal(readers, true, Some(&guard)).await
        };
        let shared = Box::pin(sharing).await;
        guard.finish(shared).await
    }

    pub(crate) async fn reseal(&self, readers: &Readers, seals_plain: bool, fence: Option<&Fence>) -> Result<(), StateFailure> {
        let resealing = self.change(async |head: Option<&Head>| {
            let Some(head) = head.filter(|head| !head.is_moved()) else { return Ok(Revision::Keep(Active::default())) };
            let head = self.active(head.clone())?;
            if head.vault.is_none() && !seals_plain {
                return Ok(Revision::Replace(head.into(), Active::default()));
            }
            let claim = fence.map(|fence| fence.claim);
            let late = head.stage.claims.iter().filter(|record| !record.ended && Some(record.id) != claim).map(|record| record.id).collect::<BTreeSet<_>>();
            self.close_logs(&late).await?;
            let seal = Seal::create(Some(readers.clone()))?;
            let Some(head) = self.compacted(head.ending(&late), Vec::new(), &seal).await? else { return Ok(Revision::Outdated) };
            fence.map_or(Ok(()), Fence::require_open)?;
            let next = claim.into_iter().fold(head, Head::without);
            Ok::<_, StateFailure>(Revision::Replace(next.clone().into(), next.stage))
        });
        let stage = Box::pin(resealing).await?;
        self.sweep(stage, fence).await;
        Ok(())
    }

    // --- [MOVES]

    pub async fn transfer(&self, to: &Self, holder: &Holder, displaced: &[Self]) -> Result<(), StateFailure> {
        match Box::pin(self.claim_tree(holder, displaced)).await {
            Err(StateFailure::Moved { .. }) => (),
            tree => {
                let tree = tree?;
                let departed = Box::pin(self.depart(to, holder, &tree)).await;
                if departed.is_err() {
                    return tree.guard.finish(departed).await;
                }
            }
        }
        Box::pin(self.settle(to, holder)).await
    }

    async fn depart(&self, to: &Self, holder: &Holder, Tree { guard, root, places, is_plain }: &Tree) -> Result<(), StateFailure> {
        let arrival = match Box::pin(to.claim_tree(holder, &[])).await {
            Err(StateFailure::Arriving { .. } | StateFailure::Moved { .. }) => to.ancestors().await.map(|_| None)?,
            tree => Some(tree?.guard),
        };
        let arriving = async {
            let recording = self.change(async |head: Option<&Head>| Ok::<_, StateFailure>(Revision::Replace(guard.held(head)?.departing(guard.claim).into(), ())));
            recording.await?;
            let is_arriving = to.read_head().await?.is_some_and(|head| matches!(head.stage, Stage::Arriving { .. }));
            let within = if is_arriving { Vec::new() } else { to.places().await?.1 };
            let yielding = stream::iter(within).map(async |Place { partition, .. }| partition.yields().await).buffer_unordered(MAX_CONCURRENT_COPIES);
            yielding.try_all(ready).await?.ok_or_else(|| occupied(to))?;
            let known = [if *is_plain { None } else { self.readers().await? }, to.readers().await?];
            let readers = to.key.as_deref().map(|key| known.into_iter().flatten().find(|readers| readers.shares(key)).unwrap_or_else(|| key.readers().clone()));
            let passage = Passage { from: self, to, holder, attempt: guard.claim, readers, is_plain: *is_plain, fence: Some(guard) };
            root.copy(&passage).await?;
            Ok::<_, StateFailure>(passage)
        };
        let arrived = arriving.await;
        let passage = match &arrival {
            Some(guard) => guard.finish(arrived).await?,
            None => arrived?,
        };
        each(places, async |place| place.copy(&passage).await).await?;
        root.leave(&passage).await.map(drop)
    }

    async fn settle(&self, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        let Some(Head { lineage, vault, stage: Stage::Moved { to: place } }) = self.read_head().await? else { return Err(self.ended()) };
        let arrived = to.read_head().await?.filter(|head| head.lineage == lineage).ok_or_else(|| StateFailure::Moved { partition: self.name(), to: place })?;
        let Stage::Arriving { .. } = arrived.stage else { return to.active(arrived).map(drop) };
        let attempt = lineage.last().copied().ok_or_else(|| self.ended())?;
        let passage = Passage { from: self, to, holder, attempt, readers: arrived.vault.map(|vault| vault.readers), is_plain: vault.is_none(), fence: None };
        let (root, places) = self.places().await?;
        let here = places.iter().map(|place| place.partition.root.clone()).collect::<BTreeSet<_>>();
        let arrived = to.places().await?.1.into_iter().map(|place| Place { partition: self.beside(&place.partition, to), keys: Vec::new() });
        each(places.into_iter().chain(arrived.filter(|place| !here.contains(&place.partition.root))), async |place| place.settle(&passage).await).await?;
        root.settle(&passage).await
    }

    async fn yields(&self) -> Result<bool, StateFailure> {
        let yielding = self.change(async |head: Option<&Head>| {
            let Some(head) = head.filter(|head| !head.is_moved()) else { return Ok(Revision::Keep(true)) };
            let is_spent = self.is_spent(head).await?;
            Ok::<_, StateFailure>(if is_spent { Revision::Replace(head.clone(), true) } else { Revision::Keep(false) })
        });
        yielding.await
    }

    async fn is_spent(&self, head: &Head) -> Result<bool, StateFailure> { Ok(!head.is_moved() && self.is_vacant(&self.active(head.clone())?).await?) }

    async fn activate(&self, lineage: &[Uuid]) -> Result<(), StateFailure> {
        let activating = self.change(async |head: Option<&Head>| {
            Ok::<_, StateFailure>(match head {
                Some(Head { lineage: arrived, vault, stage: Stage::Arriving { contents, .. } }) if arrived == lineage => {
                    let stage = Active { contents: contents.clone(), ..Active::default() };
                    Revision::Replace(Head { lineage: arrived.clone(), vault: vault.clone(), stage }.into(), ())
                }
                Some(_) | None => Revision::Keep(()),
            })
        });
        activating.await
    }

    // --- [PLACES]

    fn beside(&self, place: &Self, root: &Self) -> Self { self.at(self.root.parts().chain(place.root.prefix_match(&root.root).into_iter().flatten()).collect()) }

    async fn places(&self) -> Result<(Place, Vec<Place>), StateFailure> {
        let listed = self.store.list(&self.root).await?;
        let mut keys = listed.into_iter().filter_map(|key| Some((self.home(&key)?, key))).into_group_map();
        let root = Place { partition: self.clone(), keys: keys.remove(&self.root).unwrap_or_default() };
        let places = keys.into_iter().map(|(root, keys)| Place { partition: self.at(root), keys }).filter(|place| place.keys.contains(place.partition.head().path()));
        let without_head = |place: Place| {
            let head = place.partition.head();
            Place { keys: place.keys.into_iter().filter(|key| key != head.path()).collect(), ..place }
        };
        Ok((without_head(root), places.map(without_head).collect()))
    }

    fn attached(&self, keys: &[Path]) -> BTreeSet<Path> {
        keys.iter().filter(|key| key.prefix_matches(&self.attachments())).filter_map(|key| key.prefix_match(&self.root).map(Iterator::collect)).collect()
    }

    // --- [CLAIMS]

    async fn claim_tree(&self, holder: &Holder, displaced: &[Self]) -> Result<Tree, StateFailure> {
        let (record, displaces) = (ClaimRecord::new(holder, Scope::everything(), true), |place: &Self| displaced.iter().any(|partition| partition.root == place.root));
        let guard = self.acquire_lease(record.id).await?;
        let entering = self.enter(&record, &guard, displaces(self), async |head| {
            let (root, places) = self.places().await?;
            let partitions = places.iter().map(|place| &place.partition).filter(|partition| !partition.is_document());
            let judging = stream::iter(partitions).map(async |partition| {
                let Some(head) = partition.read_head().await?.filter(|head| !head.is_moved()) else { return Ok(None) };
                let rivals = partition.rivals_to_end(&partition.active(head)?.stage, &record.scope, &guard, displaces(partition)).await?;
                Ok::<_, StateFailure>((!rivals.is_empty()).then_some((partition, rivals)))
            });
            let judged = judging.buffer_unordered(MAX_CONCURRENT_COPIES).try_filter_map(|judged| ready(Ok(judged))).try_collect::<Vec<_>>().await?;
            each(judged, async |(partition, rivals)| partition.end(&rivals).await.map(drop)).await?;
            Ok((root, places, head.vault.is_none()))
        });
        match Box::pin(entering).await {
            Ok((root, places, is_plain)) => {
                guard.open();
                Ok(Tree { guard, root, places, is_plain })
            }
            Err(refused) => {
                guard.discard().await;
                Err(refused)
            }
        }
    }
}

impl LeaseGuard {
    async fn finish<T>(&self, worked: Result<T, StateFailure>) -> Result<T, StateFailure> {
        self.close();
        let withdrawn = self.partition.withdraw(self).await;
        self.discard().await;
        worked.and_then(|worked| withdrawn.map(|()| worked))
    }
}

// --- [STEPS]

async fn each<T, Work: Future<Output = Result<(), StateFailure>>>(items: impl IntoIterator<Item = T>, work: impl Fn(T) -> Work) -> Result<(), StateFailure> {
    let working = stream::iter(items).map(work).buffer_unordered(MAX_CONCURRENT_COPIES);
    working.fold(Ok(()), async |settled: Result<(), StateFailure>, outcome| settled.and(outcome)).await
}

fn occupied(place: &Partition) -> StateFailure { StateFailure::conflict(place, "already holds state") }
