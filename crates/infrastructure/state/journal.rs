use std::collections::BTreeSet;

use bytes::Bytes;
use itertools::Itertools;
use object_store::path::Path;

use crate::{environment::Environment, errors::StateFailure, store::write_confirmed};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CLOSED: Bytes = Bytes::from_static(b"closed");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Journal {
    pub(crate) environment: Environment,
    folder: Path,
}

impl Journal {
    pub(crate) const fn new(environment: Environment, folder: Path) -> Self { Self { environment, folder } }

    pub(crate) fn entry(&self, position: u64) -> Path { self.folder.clone().join(position.to_string()) }

    pub(crate) async fn positions(&self) -> Result<BTreeSet<u64>, StateFailure> {
        let listed = self.environment.store.list(&self.folder).await?;
        Ok(listed.iter().filter_map(|key| key.prefix_match(&self.folder)?.exactly_one().ok()?.as_ref().parse().ok()).collect())
    }

    pub(crate) async fn read(&self, position: u64) -> Result<Option<Bytes>, StateFailure> {
        let stored = self.environment.store.read(&self.entry(position)).await?;
        Ok(stored.map(|entry| entry.bytes).filter(|contents| *contents != CLOSED))
    }

    pub(crate) async fn close(&self, first: u64, after: impl Fn(u64, &Bytes) -> Result<u64, StateFailure>) -> Result<u64, StateFailure> {
        let mut position = self.positions().await?.last().copied().unwrap_or(first);
        while !self.append(position, &CLOSED).await? {
            position = self.read(position).await?.map_or(Ok(position), |contents| after(position, &contents))?;
        }
        Ok(position)
    }

    async fn append(&self, position: u64, contents: &Bytes) -> Result<bool, StateFailure> { Ok(write_confirmed(&*self.environment.store, &self.entry(position), None, contents).await?.is_some()) }
}

#[derive(Debug)]
pub(crate) struct Entry<T> {
    pub(crate) contents: Bytes,
    pub(crate) after: u64,
    pub(crate) outcome: T,
}

#[derive(Debug)]
pub(crate) struct Writer<T> {
    journal: Journal,
    position: u64,
    pending: Option<Entry<T>>,
}

impl<T> Writer<T> {
    pub(crate) const fn new(journal: Journal, position: u64) -> Self { Self { journal, position, pending: None } }

    pub(crate) const fn position(&self) -> u64 { self.position }

    pub(crate) fn stage(&mut self, entry: Entry<T>) { self.pending = Some(entry); }

    pub(crate) async fn settle(&mut self) -> Result<Option<T>, StateFailure> {
        let Some(Entry { contents, .. }) = &self.pending else { return Ok(None) };
        self.journal.append(self.position, contents).await?.ok_or_else(|| self.journal.environment.ended())?;
        Ok(self.pending.take().map(|Entry { after, outcome, .. }| {
            self.position = after;
            outcome
        }))
    }
}
