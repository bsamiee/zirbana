use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
use object_store::path::Path;
use uuid::Uuid;

use super::{Environment, Head, TransferStatus};
use crate::claim::{Claim, Holder, Scope};
use crate::records::{Address, Snapshot, Value};
use crate::{encryption::Vault, errors::StateFailure, store::write_confirmed};

// --- [VALUES] --------------------------------------------------------------------------

const MAX_CONCURRENT_COPIES: usize = 8;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<A: Address, V: Value> Claim<A, V> {
    pub async fn transfer(self, to: &Environment, holder: &Holder, nested: impl AsyncFnOnce(Snapshot<A, V>) -> Result<(), StateFailure>) -> Result<(), StateFailure> {
        self.rewrite(Box::pin(self.environment.stage_transfer(&self, to, holder, nested))).await?;
        self.environment.finish_transfer(to).await
    }
}

impl Environment {
    pub async fn transfer<A: Address, V: Value>(&self, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        let is_plain = self.read_head().await?.is_some_and(|(_, head)| head.is_plain());
        let origin = Self { key: self.key.clone().filter(|_| !is_plain), ..self.clone() };
        match origin.claim::<A, V>(Scope::everything(), holder).await {
            Ok(claim) => claim.transfer(to, holder, async |_| Ok(())).await,
            Err(StateFailure::Moved { .. }) => self.finish_transfer(to).await,
            Err(refused) => Err(refused),
        }
    }

    async fn stage_transfer<A: Address, V: Value>(
        &self,
        claim: &Claim<A, V>,
        to: &Self,
        holder: &Holder,
        nested: impl AsyncFnOnce(Snapshot<A, V>) -> Result<(), StateFailure>,
    ) -> Result<(), StateFailure> {
        let claim_id = claim.id();
        let Head { lineage: earlier, departures, vault: sealed, .. } = loop {
            let (version, mut head) = self.read_head().await?.filter(|(_, head)| head.is_held(claim_id)).ok_or_else(|| self.ended())?;
            head.departures.push(claim_id);
            if self.write_head(Some(&version), &mut head).await?.is_some() {
                break head;
            }
        };
        let lineage = [&*earlier, &[claim_id]].concat();
        let readers = match &to.key {
            Some(key) => {
                let known = [sealed.map(|vault| vault.verify_reader(self.key.as_deref())).transpose()?, to.readers().await?];
                Some(known.into_iter().flatten().find(|readers| readers.shares(key)).unwrap_or_else(|| key.readers().clone()))
            }
            None => None,
        };
        let snapshot = claim.state();
        let ((vault, seal), contents) = (Vault::create(readers.clone())?, serde_json::to_vec(&snapshot.changes())?);
        loop {
            let Some((version, head)) = to.read_head().await? else {
                to.initialize(readers.clone()).await?;
                continue;
            };
            let is_free = match &head.transfer_status {
                TransferStatus::Active => {
                    let whole = Scope::everything();
                    if head.claims.iter().any(|held| !held.ended && whole.write_conflict(&held.scope).is_some()) {
                        to.claim::<A, V>(whole, holder).await?.release().await?;
                        continue;
                    }
                    to.load_snapshot::<A, V>(Some((version.clone(), head.clone())), &[], |_| true).await?.is_some_and(|found| found.state.is_empty())
                }
                TransferStatus::Arriving { .. } => head.lineage.split_last().is_some_and(|(attempt, left)| *left == *earlier && departures.contains(attempt)),
                TransferStatus::Moved { .. } => earlier.starts_with(&head.lineage),
            };
            is_free.ok_or_else(|| to.require_active(&head).err().unwrap_or_else(|| StateFailure::conflict(to, "already holds state")))?;
            claim.require_current().await?;
            let checkpoint = to.save_checkpoint(contents.clone(), &seal).await?;
            let transfer_status = TransferStatus::Arriving { from: self.to_string(), holder: holder.clone() };
            let mut next = Head { transfer_status, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint, vault: vault.clone(), ..head };
            if to.write_head(Some(&version), &mut next).await?.is_some() {
                break;
            }
        }
        claim.require_current().await?;
        self.copy_attachments(to).await?;
        nested(snapshot).await?;
        loop {
            claim.require_current().await?;
            let (version, head) = self.read_head().await?.ok_or_else(|| self.ended())?;
            head.is_held(claim_id).ok_or_else(|| self.ended())?;
            let transfer_status = TransferStatus::Moved { to: to.to_string() };
            if self.write_head(Some(&version), &mut Head { transfer_status, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint: Uuid::nil(), ..head }).await?.is_some() {
                break;
            }
        }
        Ok(())
    }

    async fn copy_attachments(&self, to: &Self) -> Result<(), StateFailure> {
        let (stored, arrived) = tokio::join!(self.attached(), to.attached());
        let copies = stream::iter(&stored? - &arrived?).map(async |name| {
            let [from, target] = [self, to].map(|place| place.root.parts().chain(name.parts()).collect::<Path>());
            let source = self.store.read(&from).await?.ok_or_else(|| StateFailure::altered(format_args!("`{from}` of {}", self.store)))?;
            write_confirmed(&*to.store, &target, None, &source.bytes).await?.map(drop).ok_or_else(|| StateFailure::conflict(&target, "already holds other contents"))
        });
        copies.buffer_unordered(MAX_CONCURRENT_COPIES).try_collect().await
    }

    async fn attached(&self) -> Result<BTreeSet<Path>, StateFailure> { Ok(self.list_attachments().await?.iter().filter_map(|key| key.prefix_match(&self.root).map(Iterator::collect)).collect()) }

    async fn finish_transfer(&self, to: &Self) -> Result<(), StateFailure> {
        loop {
            let (source, destination) = tokio::join!(self.read_head(), to.read_head());
            let (source, destination) = (source?, destination?);
            let (version, mut head) = source.ok_or_else(|| StateFailure::altered(self))?;
            let TransferStatus::Moved { to: moved } = &head.transfer_status else { return Err(self.ended()) };
            let (at, mut arrived) = destination.filter(|(_, arrived)| arrived.lineage == head.lineage).ok_or_else(|| StateFailure::Moved { environment: self.name(), to: moved.clone() })?;
            match &arrived.transfer_status {
                TransferStatus::Arriving { .. } => {
                    arrived.transfer_status = TransferStatus::Active;
                    to.write_head(Some(&at), &mut arrived).await?;
                }
                TransferStatus::Active => {
                    let (records, attachments) = tokio::join!(self.list_state_records(), self.list_attachments());
                    let listed = [records?, attachments?].concat();
                    if self.write_head(Some(&version), &mut head).await?.is_some() {
                        break self.remove_records(listed).await;
                    }
                }
                TransferStatus::Moved { .. } => break to.require_active(&arrived),
            }
        }
    }
}
