use std::{collections::BTreeSet, sync::Arc};

use bytes::Bytes;
use itertools::Itertools;
use object_store::{Result, path::Path};

use crate::store::{Store, write_confirmed};

// --- [VALUES] --------------------------------------------------------------------------

const FIRST: u64 = 1;

const CLOSED: Bytes = Bytes::from_static(b"closed");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum Entry {
    Written(Bytes),
    Closed,
}

#[derive(Debug, Clone)]
pub(crate) struct Journal {
    store: Arc<dyn Store>,
    folder: Path,
}

impl Journal {
    pub(crate) fn new(store: &Arc<dyn Store>, folder: Path) -> Self { Self { store: Arc::clone(store), folder } }

    pub(crate) fn path(&self, position: u64) -> Path { self.folder.clone().join(position.to_string()) }

    pub(crate) fn listed(&self, listed: &[Path]) -> BTreeSet<u64> { listed.iter().filter_map(|key| key.prefix_match(&self.folder)?.exactly_one().ok()?.as_ref().parse().ok()).collect() }

    pub(crate) async fn read(&self, position: u64) -> Result<Option<Entry>> {
        let stored = self.store.read(&self.path(position)).await?;
        Ok(stored.map(|entry| if entry.bytes == CLOSED { Entry::Closed } else { Entry::Written(entry.bytes) }))
    }

    pub(crate) async fn append(&self, position: u64, contents: &Bytes) -> Result<bool> { Ok(write_confirmed(&*self.store, &self.path(position), None, contents).await?.is_some()) }

    pub(crate) async fn close(&self) -> Result<()> {
        let mut position = self.listed(&self.store.list(&self.folder).await?).last().copied().unwrap_or(FIRST);
        while !self.append(position, &CLOSED).await? {
            if let Some(Entry::Written(_)) = self.read(position).await? {
                position += 1;
            }
        }
        Ok(())
    }
}

// --- [WRITING]

#[derive(Debug)]
struct Pending<T> {
    contents: Bytes,
    outcome: T,
}

#[derive(Debug)]
pub(crate) enum Settled<T> {
    Idle,
    Written(T),
    Closed,
}

#[derive(Debug)]
pub(crate) struct Writer<T> {
    journal: Journal,
    position: u64,
    pending: Option<Pending<T>>,
}

impl<T> Writer<T> {
    pub(crate) const fn new(journal: Journal) -> Self { Self { journal, position: FIRST, pending: None } }

    pub(crate) const fn position(&self) -> u64 { self.position }

    pub(crate) fn path(&self) -> Path { self.journal.path(self.position) }

    pub(crate) fn stage(&mut self, contents: Bytes, outcome: T) { self.pending = Some(Pending { contents, outcome }); }

    pub(crate) async fn settle(&mut self) -> Result<Settled<T>> {
        let Some(Pending { contents, .. }) = &self.pending else { return Ok(Settled::Idle) };
        if !self.journal.append(self.position, contents).await? {
            return Ok(Settled::Closed);
        }
        Ok(self.pending.take().map_or(Settled::Idle, |Pending { outcome, .. }| {
            self.position += 1;
            Settled::Written(outcome)
        }))
    }
}
