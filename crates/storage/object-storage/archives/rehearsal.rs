use core::{num::NonZero, pin::pin};
use std::path::Path;

use futures::future::{Either, select};

use super::{BucketArchive, BucketError};
use crate::s3::ObjectStorage;
use crate::servers::Server;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    pub async fn rehearse(&self, scratch: &str, archive: &Path, concurrency: NonZero<usize>, stopped: impl Future<Output = ()>) -> Result<Option<BucketArchive>, BucketError> {
        let storage = ObjectStorage { transfers: self.storage().transfers.with_own_uploads(), ..self.storage().clone() };
        let restoring = async {
            self.create_bucket(scratch).await?;
            let plan = storage.stage_bucket(scratch, archive, concurrency).await?;
            storage.install_bucket(archive, &plan, concurrency).await
        };
        let restored = match select(pin!(stopped), pin!(restoring)).await {
            Either::Left(((), _)) => Ok(None),
            Either::Right((restored, _)) => restored.map(Some),
        };
        let removing = async {
            drop(storage.finished().await);
            storage.empty(scratch).await?;
            storage.delete_bucket(scratch).await
        };
        match (restored, removing.await) {
            (restored, Ok(())) => restored,
            (restored, Err(source)) => Err(BucketError::LeftBehind { bucket: scratch.to_owned(), failure: restored.err().map(Box::new), source: source.into() }),
        }
    }
}
