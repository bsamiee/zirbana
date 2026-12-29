use std::collections::BTreeSet;

use object_store::{Error, path::Path};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::records::{Address, Value};
use crate::store::write_confirmed;
use crate::{claim::Claim, encryption::DataKey, environment::Environment, errors::StateFailure};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    writer: Uuid,
    key: DataKey,
}

impl Blob {
    fn path(&self, environment: &Environment) -> Path { environment.attachments().join(format!("{}-{}", self.writer, self.key.fingerprint())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<A: Address, V: Value> Claim<A, V> {
    pub async fn save(&self, contents: Vec<u8>) -> Result<Blob, StateFailure> {
        self.require_current().await?;
        let (writer, seal) = (self.id(), self.seal.clone());
        let sealing = spawn_blocking(move || {
            let key = seal.derive(&contents);
            key.seal(&[], contents).map(|sealed| (Blob { writer, key }, sealed))
        });
        let (blob, sealed) = sealing.await.map_err(Error::from)??;
        write_confirmed(&*self.environment.store, &blob.path(&self.environment), None, &sealed.into()).await?;
        Ok(blob)
    }

    pub async fn retain(&self, blobs: &BTreeSet<Blob>) -> Result<(), StateFailure> {
        self.require_whole()?;
        let environment = &self.environment;
        let (folder, kept) = (environment.attachments(), blobs.iter().map(|blob| blob.path(environment)).collect::<BTreeSet<_>>());
        let unused = environment.list_attachments().await?.into_iter().filter(|key| key.parent().as_ref() == Some(&folder) && !kept.contains(key));
        let unused = unused.collect();
        self.require_current().await?;
        environment.remove_records(unused).await
    }
}

impl Environment {
    pub async fn open(&self, blob: &Blob) -> Result<Vec<u8>, StateFailure> {
        let path = blob.path(self);
        let altered = || StateFailure::altered(format_args!("`{path}` of {}", self.store));
        let stored = self.store.read(&path).await?.ok_or_else(altered)?;
        let key = blob.key.clone();
        spawn_blocking(move || key.open(&[], &stored.bytes)).await.map_err(Error::from)?.ok_or_else(altered)
    }
}
