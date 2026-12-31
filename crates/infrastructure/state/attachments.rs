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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<A: Address, V: Value> Claim<A, V> {
    pub async fn attach(&self, address: &A, contents: Vec<u8>) -> Result<Blob, StateFailure> {
        self.require_writes(address).await?;
        let (partition, address, writer, seal) = (self.partition(), Subtree::of(address), self.id(), self.seal.clone());
        let sealing = spawn_blocking(move || {
            let key = seal.derive(&contents);
            key.seal(&[], contents).map(|sealed| (Blob { address, writer, key }, sealed))
        });
        let (blob, sealed) = sealing.await.map_err(Error::from)??;
        write_confirmed(&*partition.store, &blob.path(partition), None, &sealed.into()).await?;
        Ok(blob)
    }

    pub async fn retain_attached(&self, address: &A, blobs: &BTreeSet<Blob>) -> Result<(), StateFailure> {
        let partition = self.partition();
        let (folder, retained) = (partition.attached_to(&Subtree::of(address)), blobs.iter().map(|blob| blob.path(partition)).collect::<BTreeSet<_>>());
        let listed = partition.store.list(&folder).await?;
        self.require_writes(address).await?;
        partition.remove_all(listed.into_iter().filter(|key| key.parent().as_ref() == Some(&folder) && !retained.contains(key))).await
    }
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
