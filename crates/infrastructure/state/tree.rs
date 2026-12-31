use core::future::ready;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use object_store::path::Path;
use uuid::Uuid;

use crate::claim::Attempt;
use crate::encryption::{Readers, Seal};
use crate::errors::StateFailure;
use crate::head::{ClaimRecord, Head, Stage};
use crate::lease::{Fence, LeaseGuard, Term};
use crate::object::Revision;
use crate::partition::{ATTACHMENTS, HEAD, OBJECTS, Partition};
use crate::records::Fingerprint;
use crate::scope::{Holder, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const MAX_CONCURRENT_COPIES: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

struct Tree<'claim> {
    guard: &'claim LeaseGuard,
    places: Vec<Partition>,
    is_plain: bool,
}

struct Move<'transfer> {
    from: &'transfer Partition,
    to: &'transfer Partition,
    holder: &'transfer Holder,
    attempt: Uuid,
    readers: Option<Readers>,
    is_plain: bool,
    fence: Option<&'transfer Fence>,
}

impl Move<'_> {
    fn arrival(&self, place: &Partition) -> Partition { self.to.at(self.to.relocated(&place.root, self.from)) }

    async fn confirm(&self) -> Result<(), StateFailure> {
        match self.fence {
            Some(fence) => fence.require_open(),
            None => self.to.read_head().await?.is_some_and(|root| !root.is_moved() && self.is_ours(&root)).ok_or_else(|| self.to.ended()),
        }
    }

    fn is_ours(&self, root: &Head) -> bool { root.lineage.last() == Some(&self.attempt) }

    async fn has_left(&self, place: &Partition, head: &Head) -> Result<bool, StateFailure> {
        Ok(place.root != self.from.root && place.list(&[ATTACHMENTS]).await?.is_empty() && place.is_vacant(head).await?)
    }

    // --- [ARRIVAL]

    async fn copy(&self, place: &Partition) -> Result<(), StateFailure> {
        while let Some(head) = place.staying().await? {
            if self.has_left(place, &head).await? || self.carry(place, &head).await? {
                break;
            }
        }
        Ok(())
    }

    async fn carry(&self, place: &Partition, head: &Head) -> Result<bool, StateFailure> {
        let (to, is_root) = (self.arrival(place), place.root == self.from.root);
        let (of, lineage) = (Fingerprint::of(head)?, head.relocated(self.attempt));
        let carrying = to.change(async |found: Option<Head>| {
            let Some(found) = found else { return Ok(Revision::Continue(Head::new())) };
            let is_free = match &found.stage {
                Stage::Arriving { of: copied, .. } if found.lineage == lineage && *copied == of => return Ok(Revision::Keep(true)),
                Stage::Arriving { .. } => !is_root || found.lineage.last().is_some_and(|attempt| head.departures.contains(attempt)),
                Stage::Moved { .. } => !is_root || head.lineage.starts_with(&found.lineage),
                Stage::Active | Stage::Removed => !(is_root && found.lineage.starts_with(&head.lineage)) && to.is_vacant(&found).await?,
            };
            is_free.ok_or_else(|| to.require_active(&found).err().unwrap_or_else(|| occupied(&to)))?;
            if found.clearing.is_some() {
                return Ok(Revision::Continue(Head { clearing: None, ..found }));
            }
            let seal = Seal::create(self.readers.clone().filter(|_| head.vault.is_some() || self.is_plain))?;
            let Some(Head { vault, contents, .. }) = place.fold(head, Vec::new(), &to, &seal).await? else { return Ok(Revision::Keep(false)) };
            place.copy_blobs(&to).await?;
            if place.read_head().await?.as_ref() != Some(head) {
                return Ok(Revision::Keep(false));
            }
            self.confirm().await?;
            let stage = Stage::Arriving { from: place.to_string(), holder: self.holder.clone(), of };
            Ok::<_, StateFailure>(Revision::Replace(Head { lineage: lineage.clone(), vault, contents, stage, .. }, true))
        });
        Box::pin(carrying).await
    }

    // --- [DEPARTURE]

    async fn leave(&self, place: &Partition) -> Result<Option<(Vec<Uuid>, Term)>, StateFailure> {
        let leaving = place.change(async |head: Option<Head>| {
            let Some(head) = head else { return Ok(Revision::Keep(None)) };
            let head = if head.is_moved() {
                head
            } else {
                let head = match self.fence {
                    Some(fence) => fence.held(Some(head))?,
                    None => place.require_active(&head).map(|()| head)?,
                };
                if self.has_left(place, &head).await? {
                    return Ok(Revision::Keep(None));
                }
                if !self.carry(place, &head).await? {
                    return Ok(Revision::Outdated);
                }
                Head { lineage: head.relocated(self.attempt), vault: head.vault, stage: Stage::Moved { to: self.arrival(place).to_string() }, .. }
            };
            self.confirm().await?;
            let ((term, clearing), lineage) = (place.clearing(), head.lineage.clone());
            Ok::<_, StateFailure>(Revision::Replace(Head { clearing, ..head }, Some((lineage, term))))
        });
        Box::pin(leaving).await
    }

    async fn settle(&self, place: &Partition) -> Result<(), StateFailure> {
        let to = self.arrival(place);
        loop {
            let left = place.list(&OBJECTS).await?;
            if let Some((lineage, term)) = self.leave(place).await? {
                let clearing = async {
                    if to.read_head().await?.is_some_and(|head| head.lineage == lineage) {
                        place.remove_all(left).await?;
                        to.activate(&lineage).await?;
                    }
                    Ok(())
                };
                match term.during(clearing).await {
                    Some(cleared) => break cleared,
                    None => continue,
                }
            }
            let clearing = to.erase(async |found: &Head| {
                let is_vacated = match place.read_head().await? {
                    Some(head) => place.is_vacant(&head).await?,
                    None => true,
                };
                let is_awaited = self.to.read_head().await?.is_some_and(|root| self.is_ours(&root) && matches!(root.stage, Stage::Arriving { .. }));
                Ok(is_vacated && is_awaited && (found.is_blank() || !matches!(found.stage, Stage::Active)))
            });
            Box::pin(clearing).await?;
            let leaving = place.erase(async |head: &Head| {
                self.confirm().await?;
                place.is_vacant(head).await
            });
            if Box::pin(leaving).await? {
                break Ok(());
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    // --- [READERS]

    pub async fn share(&self, readers: &Readers, holder: &Holder, displaced: &[Self]) -> Result<(), StateFailure> {
        self.require_reader(readers)?;
        let sharing = self.with_tree(holder, displaced, async |Tree { guard, places, is_plain }| {
            each(places, async |place| place.reseal(readers, is_plain, Some(guard)).await).await?;
            self.reseal(readers, true, Some(guard)).await
        });
        Box::pin(sharing).await
    }

    pub(crate) async fn reseal(&self, readers: &Readers, seals_plain: bool, fence: Option<&Fence>) -> Result<(), StateFailure> {
        let (clock, claim) = (self.clock(), fence.map(|fence| fence.claim));
        let resealing = self.change(async |head: Option<Head>| {
            let Some(head) = self.active(head.filter(|head| !head.is_moved()))? else { return Ok(Revision::Keep(Vec::new())) };
            fence.map_or(Ok(()), Fence::require_open)?;
            let seal = Seal::create((seals_plain || head.vault.is_some()).then(|| readers.clone()))?;
            let late = head.claims.iter().map(|record| record.id).filter(|&id| Some(id) != claim).collect();
            self.close_logs(&late).await?;
            let former = head.ending(&late);
            self.succeed(&former, claim.into_iter().fold(former.clone(), Head::without), Vec::new(), &seal, &clock).await
        });
        let unused = Box::pin(resealing).await?;
        drop(self.remove_all(unused).await);
        Ok(())
    }

    // --- [MOVES]

    pub async fn transfer(&self, to: &Self, holder: &Holder, displaced: &[Self]) -> Result<(), StateFailure> {
        let departed = Box::pin(self.with_tree(holder, displaced, async |tree| self.depart(to, holder, tree).await)).await;
        let Some(Head { lineage, vault, stage: Stage::Moved { to: place }, .. }) = self.read_head().await? else { return departed };
        let arrived = to.read_head().await?.filter(|head| head.lineage == lineage).ok_or_else(|| StateFailure::Moved { partition: self.name(), to: place })?;
        let Stage::Arriving { .. } = arrived.stage else { return to.require_active(&arrived) };
        let attempt = lineage.last().copied().ok_or_else(|| self.ended())?;
        let moving = Move { from: self, to, holder, attempt, readers: arrived.vault.and_then(|vault| vault.readers), is_plain: vault.is_none(), fence: None };
        let (here, there) = tokio::join!(self.places(), to.places());
        let places = here?.into_iter().chain(there?.into_iter().map(|place| self.at(self.relocated(&place.root, to)))).unique_by(|place| place.root.clone());
        each(places, async |place| moving.settle(&place).await).await?;
        moving.settle(self).await
    }

    async fn depart(&self, to: &Self, holder: &Holder, Tree { guard, places, is_plain }: Tree<'_>) -> Result<(), StateFailure> {
        let arriving = async || {
            let recording = self.change(async |head: Option<Head>| {
                let head = guard.held(head)?;
                Ok::<_, StateFailure>(Revision::Replace(Head { departures: [head.departures, vec![guard.claim]].concat(), ..head }, ()))
            });
            recording.await?;
            let is_arriving = to.read_head().await?.is_some_and(|head| matches!(head.stage, Stage::Arriving { .. }));
            let within = if is_arriving { Vec::new() } else { to.places().await? };
            let yielding = stream::iter(within).map(async |place| place.yields().await).buffer_unordered(MAX_CONCURRENT_COPIES);
            yielding.try_all(ready).await?.ok_or_else(|| occupied(to))?;
            let known = [if is_plain { None } else { self.readers().await? }, to.readers().await?];
            let readers = to.key.as_deref().map(|key| known.into_iter().flatten().find(|readers| readers.shares(key)).unwrap_or_else(|| key.readers().clone()));
            let moving = Move { from: self, to, holder, attempt: guard.claim, readers, is_plain, fence: Some(guard) };
            moving.copy(self).await.map(|()| moving)
        };
        let moving = match Box::pin(to.with_tree(holder, &[], async |_| arriving().await)).await {
            Err(StateFailure::Arriving { .. } | StateFailure::Moved { .. }) => {
                to.ancestors().await?;
                Box::pin(arriving()).await?
            }
            arrived => arrived?,
        };
        each(places, async |place| moving.copy(&place).await).await?;
        moving.leave(self).await.map(drop)
    }

    async fn yields(&self) -> Result<bool, StateFailure> {
        let yielding = self.change(async |head: Option<Head>| {
            let Some(head) = head.filter(|head| !head.is_moved()) else { return Ok(Revision::Keep(true)) };
            Ok::<_, StateFailure>(if self.is_vacant(&head).await? { Revision::Replace(head, true) } else { Revision::Keep(false) })
        });
        yielding.await
    }

    async fn activate(&self, lineage: &[Uuid]) -> Result<(), StateFailure> {
        let activating = self.change(async |head: Option<Head>| {
            Ok::<_, StateFailure>(match head {
                Some(head) if head.lineage == lineage && matches!(head.stage, Stage::Arriving { .. }) => Revision::Replace(Head { stage: Stage::Active, ..head }, ()),
                Some(_) | None => Revision::Keep(()),
            })
        });
        activating.await
    }

    async fn copy_blobs(&self, to: &Self) -> Result<(), StateFailure> {
        let (sources, arrived) = tokio::join!(self.list(&[ATTACHMENTS]), to.list(&[ATTACHMENTS]));
        let arrived = arrived?;
        let missing = sources?.into_iter().map(|source| (to.relocated(&source, self), source)).filter(|(target, _)| !arrived.contains(target));
        let copying = each(missing, async |(target, source)| {
            let stored = self.store.read(&source).await?.ok_or_else(|| self.altered(&source))?;
            to.store.write_confirmed(&target, None, &stored.bytes).await?.map(drop).ok_or_else(|| StateFailure::conflict(&target, "already holds other contents"))
        });
        copying.await
    }

    // --- [PLACES]

    fn relocated(&self, key: &Path, from: &Self) -> Path { self.root.parts().chain(key.prefix_match(&from.root).into_iter().flatten()).collect() }

    async fn places(&self) -> Result<Vec<Self>, StateFailure> {
        let heads = self.store.list(&self.root).await?.into_iter().filter(|key| key.filename() == Some(HEAD));
        Ok(heads.filter_map(|key| key.parent()).filter(|root| *root != self.root).map(|root| self.at(root)).collect())
    }

    // --- [CLAIMS]

    async fn with_tree<T>(&self, holder: &Holder, displaced: &[Self], work: impl AsyncFnOnce(Tree<'_>) -> Result<T, StateFailure>) -> Result<T, StateFailure> {
        let everything = Scope::everything();
        let record = |id: Uuid| ClaimRecord { id, holder: holder.clone(), scope: everything.clone(), covers_children: true, .. };
        let load = async |head: Head, _: Uuid, attempt: &Attempt| {
            let places = self.places().await?;
            let judging = stream::iter(places.iter().filter(|place| !place.is_document())).map(async |place| {
                let head = place.staying().await?;
                Ok::<_, StateFailure>((place, attempt.unattended(place, head.iter().flat_map(|head| head.rivals(&everything))).await?))
            });
            let judged = judging.buffer_unordered(MAX_CONCURRENT_COPIES).try_collect::<Vec<_>>().await?;
            each(judged, async |(place, ended)| place.end(&ended).await.map(drop)).await?;
            Ok::<_, StateFailure>((places, head.vault.is_none()))
        };
        let (guard, (places, is_plain)) = Box::pin(self.enter(record, displaced, ready(()), load)).await?;
        let worked = work(Tree { guard: &guard, places, is_plain }).await;
        guard.close();
        let withdrawn = self.withdraw(guard.claim).await;
        guard.discard().await;
        worked.and_then(|worked| withdrawn.map(|()| worked))
    }
}

// --- [STEPS]

async fn each<T, Work: Future<Output = Result<(), StateFailure>>>(items: impl IntoIterator<Item = T>, work: impl Fn(T) -> Work) -> Result<(), StateFailure> {
    let working = stream::iter(items).map(work).buffer_unordered(MAX_CONCURRENT_COPIES);
    working.fold(Ok(()), async |settled: Result<(), StateFailure>, outcome| settled.and(outcome)).await
}

fn occupied(place: &Partition) -> StateFailure { StateFailure::conflict(place, "already holds state") }
