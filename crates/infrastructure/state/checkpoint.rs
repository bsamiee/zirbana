use core::future::ready;
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use serde_json::value::RawValue;
use uuid::Uuid;

use crate::claim::Attempt;
use crate::encryption::Seal;
use crate::errors::StateFailure;
use crate::head::{Contents, Head};
use crate::object::{Object, Revision};
use crate::partition::{CHECKPOINTS, CLAIMS, CLOSED, LEASE, MAX_CONCURRENT_REQUESTS, Partition};
use crate::records::{Change, RawAddress, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Attempt {
    pub(crate) async fn succeed(&self, former: &Head, next: Head, written: Vec<(Path, Vec<u8>)>, seal: &Seal) -> Result<Revision<Head, Vec<Path>>, StateFailure> {
        if written.is_empty() && next.claims.iter().all(|record| !record.has_ended) && seal.vault() == next.vault.as_ref() {
            return Ok(Revision::Replace(next, Vec::new()));
        }
        let (listed, folded) = tokio::join!(self.partition.list(&[CHECKPOINTS, CLAIMS]), self.partition.fold(&next, written, &self.partition, seal));
        let Some(next) = folded? else { return Ok(Revision::Outdated) };
        let unused = self.unused(former, Some(&next), listed.unwrap_or_default()).await;
        Ok(Revision::Replace(next, unused))
    }

    pub(crate) async fn unused(&self, former: &Head, next: Option<&Head>, listed: Vec<Path>) -> Vec<Path> {
        let partition = &self.partition;
        let named = next.into_iter().flat_map(|next| next.claims.iter().map(move |record| partition.log(record.id)).chain(partition.saved(next))).collect::<Vec<_>>();
        let over = former.claims.iter().map(|record| partition.log(record.id)).collect::<Vec<_>>();
        let unnamed = listed.into_iter().filter(|key| !named.iter().any(|name| key.prefix_matches(name)));
        let judging = stream::iter(unnamed).map(async |key| {
            let is_over = key.filename() != Some(LEASE) || over.iter().any(|log| key.prefix_matches(log)) || self.is_abandoned(&Object::new(&partition.store, key.clone())).await.unwrap_or(false);
            is_over.then_some(key)
        });
        judging.buffer_unordered(MAX_CONCURRENT_REQUESTS).filter_map(ready).collect().await
    }
}

impl Partition {
    pub(crate) async fn fold(&self, head: &Head, written: Vec<(Path, Vec<u8>)>, to: &Self, seal: &Seal) -> Result<Option<Head>, StateFailure> {
        let current = Seal::of(head.vault.as_ref(), self.key.as_deref())?;
        let contents = match self.value(head, &current)? {
            Some(value) => Some(to.sealed(value, seal)?),
            None => {
                let Some(lists) = self.lists(head, &current, |record| record.has_ended).await? else { return Ok(None) };
                let folded = self.decode::<RawAddress, Box<RawValue>>(lists.into_iter().chain(written).collect()).await?;
                to.save(&folded.changes_since(&Snapshot::default())?, seal).await?
            }
        };
        Ok(Some(Head { vault: seal.vault().cloned(), claims: head.live().cloned().collect(), contents, ..head.clone() }))
    }

    pub(crate) async fn close_logs(&self, claims: &BTreeSet<Uuid>) -> Result<(), StateFailure> {
        let closing = stream::iter(claims.iter().copied()).map(async |claim| {
            let mut position = self.last_entry(claim, &self.store.list(&self.log(claim)).await?).max(1);
            while self.store.write_confirmed(&self.entry(claim, position), None, &CLOSED).await?.is_none() {
                position += 1;
            }
            Ok::<_, StateFailure>(())
        });
        closing.buffer_unordered(MAX_CONCURRENT_REQUESTS).try_collect::<()>().await
    }

    async fn save(&self, changes: &[Change<RawAddress, Box<RawValue>>], seal: &Seal) -> Result<Option<Contents>, StateFailure> {
        if changes.is_empty() {
            return Ok(None);
        }
        let id = Uuid::new_v4();
        let path = self.checkpoint(id);
        self.store.write_confirmed(&path, None, &seal.seal(&path, serde_json::to_vec(changes)?)?.into()).await?.ok_or_else(|| self.altered(&path))?;
        Ok(Some(Contents::Checkpoint(id)))
    }

    pub(crate) async fn list(&self, folders: &[&str]) -> Result<Vec<Path>, StateFailure> {
        let folders = folders.iter().filter(|_| !self.is_document()).map(|name| self.folder(name)).collect::<Vec<_>>();
        let listing = stream::iter(folders).map(async |folder| self.store.list(&folder).await).buffered(MAX_CONCURRENT_REQUESTS);
        Ok(listing.try_concat().await?)
    }

    pub(crate) async fn remove_all(&self, keys: impl IntoIterator<Item = Path>) -> Result<(), StateFailure> {
        let removing = stream::iter(keys).map(async |key| self.store.remove(&key).await).buffer_unordered(MAX_CONCURRENT_REQUESTS);
        Ok(removing.fold(Ok(()), async |removed, result| removed.and(result)).await?)
    }
}
