use std::collections::BTreeSet;

use object_store::{Error, path::Path};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::encryption::DataKey;
use crate::records::{Address, Value};
use crate::scope::Subtree;
use crate::store::write_confirmed;
use crate::{claim::Claim, errors::StateFailure, partition::Partition};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    address: Subtree,
    writer: Uuid,
    key: DataKey,
}

impl Blob {
    fn path(&self, partition: &Partition) -> Path { partition.attached_to(&self.address).join(format!("{}-{}", self.writer, self.key.fingerprint())) }
}

#[derive(Debug)]
pub struct Attachments<'claim, A, V> {
    claim: &'claim Claim<A, V>,
    address: Subtree,
}

impl<A: Address, V: Value> Attachments<'_, A, V> {
    pub async fn save(&self, contents: Vec<u8>) -> Result<Blob, StateFailure> {
        self.claim.require_writes(&self.address).await?;
        let (partition, address, writer, seal) = (self.claim.partition(), self.address.clone(), self.claim.id(), self.claim.seal.clone());
        let sealing = spawn_blocking(move || {
            let key = seal.derive(&contents);
            key.seal(&[], contents).map(|sealed| (Blob { address, writer, key }, sealed))
        });
        let (blob, sealed) = sealing.await.map_err(Error::from)??;
        write_confirmed(&*partition.store, &blob.path(partition), None, &sealed.into()).await?;
        Ok(blob)
    }

    pub async fn retain(&self, blobs: &BTreeSet<Blob>) -> Result<(), StateFailure> {
        let partition = self.claim.partition();
        let (folder, kept) = (partition.attached_to(&self.address), blobs.iter().map(|blob| blob.path(partition)).collect::<BTreeSet<_>>());
        let listed = partition.store.list(&folder).await?.into_iter();
        let unused = listed.filter(|key| key.parent().as_ref() == Some(&folder) && !kept.contains(key)).collect();
        self.claim.require_writes(&self.address).await?;
        partition.remove_records(unused).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<A: Address, V: Value> Claim<A, V> {
    #[must_use]
    pub fn attachments(&self, address: &A) -> Attachments<'_, A, V> { Attachments { claim: self, address: Subtree::of(address) } }
}

impl Partition {
    pub async fn open(&self, blob: &Blob) -> Result<Vec<u8>, StateFailure> {
        let path = blob.path(self);
        let altered = || StateFailure::altered(format_args!("`{path}` of {}", self.store));
        let stored = self.store.read(&path).await?.ok_or_else(altered)?;
        let key = blob.key.clone();
        spawn_blocking(move || key.open(&[], &stored.bytes)).await.map_err(Error::from)?.ok_or_else(altered)
    }
}
