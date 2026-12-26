use uuid::Uuid;

use super::{Environment, Head, TransferStatus};
use crate::claim::{Claim, Holder, Scope};
use crate::records::{Address, Value};
use crate::{encryption::Vault, errors::StateFailure};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Environment {
    pub async fn transfer<A: Address, V: Value>(&self, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        let is_plain = self.read_head().await?.is_some_and(|(_, head)| head.is_plain());
        let origin = Self { key: self.key.clone().filter(|_| !is_plain), ..self.clone() };
        match origin.claim::<A, V>(Scope::everything(), holder).await {
            Ok(claim) =>
                if let Err(refused) = Box::pin(self.stage_transfer(&claim, to, holder)).await {
                    drop(claim.release().await);
                    return Err(refused);
                },
            Err(StateFailure::Moved { .. }) => (),
            Err(refused) => return Err(refused),
        }
        self.finish_transfer(to).await
    }

    async fn stage_transfer<A: Address, V: Value>(&self, claim: &Claim<A, V>, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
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
        let ((vault, seal), contents) = (Vault::create(readers.clone())?, serde_json::to_vec(&claim.state().changes())?);
        loop {
            let Some((version, head)) = to.read_head().await? else {
                to.initialize(readers.clone()).await?;
                continue;
            };
            let is_free = match &head.transfer_status {
                TransferStatus::Active => {
                    head.claims.iter().find_map(|held| to.claim_conflict(&Scope::everything(), held)).map_or(Ok(()), Err)?;
                    to.load_snapshot::<A, V>(Some((version.clone(), head.clone())), &[], |_| true).await?.is_some_and(|found| found.state.is_empty())
                }
                TransferStatus::Arriving { .. } => head.lineage.split_last().is_some_and(|(attempt, left)| *left == *earlier && departures.contains(attempt)),
                TransferStatus::Moved { .. } => earlier.starts_with(&head.lineage),
            };
            is_free.ok_or_else(|| to.require_active(&head).err().unwrap_or_else(|| StateFailure::conflict(to, "already holds state")))?;
            let checkpoint = to.save_checkpoint(contents.clone(), &seal).await?;
            let transfer_status = TransferStatus::Arriving { from: self.to_string(), holder: holder.clone() };
            let mut next = Head { transfer_status, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint, vault: vault.clone(), ..head };
            if to.write_head(Some(&version), &mut next).await?.is_some() {
                break;
            }
        }
        while let Some((version, head)) = self.read_head().await?.filter(|(_, head)| head.lineage != lineage) {
            head.is_held(claim_id).ok_or_else(|| self.ended())?;
            let transfer_status = TransferStatus::Moved { to: to.to_string() };
            if self.write_head(Some(&version), &mut Head { transfer_status, lineage: lineage.clone(), departures: Vec::new(), claims: Vec::new(), checkpoint: Uuid::nil(), ..head }).await?.is_some() {
                break;
            }
        }
        Ok(())
    }

    async fn finish_transfer(&self, to: &Self) -> Result<(), StateFailure> {
        while let Some((version, mut head)) = self.read_head().await?.filter(|(_, head)| matches!(head.transfer_status, TransferStatus::Moved { .. })) {
            match to.read_head().await?.filter(|(_, arrived)| arrived.lineage == head.lineage) {
                None => return self.require_active(&head),
                Some((at, mut arriving @ Head { transfer_status: TransferStatus::Arriving { .. }, .. })) => {
                    arriving.transfer_status = TransferStatus::Active;
                    drop(to.write_head(Some(&at), &mut arriving).await?);
                }
                Some(_) => {
                    let listed = self.list_state_records().await?;
                    if self.write_head(Some(&version), &mut head).await?.is_some() {
                        self.remove_records(listed).await;
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}
