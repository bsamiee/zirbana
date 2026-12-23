use aws_sdk_s3::types::{BucketVersioningStatus, VersioningConfiguration};

use crate::client::ObjectStorage;
use crate::errors::{StorageError, has_code, read_error, write_error};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub(super) async fn set_versioning(&self, bucket: &str, enabled: bool) -> Result<(), StorageError> {
        let current = self.s3.get_bucket_versioning().bucket(bucket).send().await.map_err(read_error("GetBucketVersioning", bucket))?;
        let desired = if enabled { BucketVersioningStatus::Enabled } else { BucketVersioningStatus::Suspended };
        if current.status() == Some(&desired) || (!enabled && current.status().is_none()) {
            return Ok(());
        }
        let configuration = VersioningConfiguration::builder().status(desired).build();
        match self.s3.put_bucket_versioning().bucket(bucket).versioning_configuration(configuration).send().await {
            Ok(_) => Ok(()),
            Err(error) if has_code(&error, "InvalidBucketState") => Err(read_error("PutBucketVersioning", bucket)(error)),
            Err(error) => Err(write_error("PutBucketVersioning", bucket)(error)),
        }
    }
}
