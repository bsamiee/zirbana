use core::time::Duration;

use aws_sdk_s3::presigning::{PresignedRequest, PresigningConfig};

use crate::client::ObjectStorage;
use crate::errors::{StorageError, input_error, read_error};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn presign_download(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, StorageError> {
        let config = PresigningConfig::expires_in(expires).map_err(input_error("GetObject", key))?;
        self.s3.get_object().bucket(bucket).key(key).presigned(config).await.map_err(read_error("GetObject", key))
    }

    pub async fn presign_upload(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, StorageError> {
        let config = PresigningConfig::expires_in(expires).map_err(input_error("PutObject", key))?;
        self.s3.put_object().bucket(bucket).key(key).presigned(config).await.map_err(read_error("PutObject", key))
    }
}
