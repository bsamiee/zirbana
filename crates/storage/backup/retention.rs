use core::num::NonZero;

use futures::{StreamExt, TryStreamExt, stream};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zirbana_object_storage::objects::ObjectVersion;

use crate::archives::Archive;
use crate::errors::RepositoryError;
use crate::repository::Repository;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<M: Serialize + DeserializeOwned + PartialEq> Repository<M> {
    pub async fn retain(&self, current: &Archive, keep: NonZero<usize>, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let earlier = self.list(Some(&current.subject)).await?.into_iter().filter(|archive| archive.id != current.id);
        let verified = stream::iter(earlier)
            .map(async |archive| {
                let key = self.key(&archive.subject, archive.id);
                let Some(object) = self.storage.head_object(&self.bucket, &key).await? else { return Ok::<_, RepositoryError>(None) };
                let metadata = self.format.decode::<M>(&key, object.content_type(), object.metadata())?;
                Ok(metadata.map(|_| ObjectVersion { key, version: object.version_id }))
            })
            .buffered(concurrency.get())
            .try_collect::<Vec<_>>()
            .await?;
        let expired = verified.into_iter().flatten().skip(keep.get() - 1).collect::<Vec<_>>();
        let failures = self.storage.delete_objects(&self.bucket, &expired, concurrency).await;
        if failures.is_empty() { Ok(()) } else { Err(RepositoryError::Retention(failures)) }
    }
}
