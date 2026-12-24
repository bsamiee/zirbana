use core::time::Duration;

use aws_sdk_s3::presigning::{PresignedRequest, PresigningConfig};
use zirbana_accounts::ProviderError;

use crate::client::ObjectStorage;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn presign_download(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, ProviderError> {
        let config = PresigningConfig::expires_in(expires).map_err(|source| ProviderError::sdk(self.provider, "sign the download")(source))?;
        self.s3.get_object().bucket(bucket).key(key).presigned(config).await.map_err(self.read_error("sign the download"))
    }

    pub async fn presign_upload(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, ProviderError> {
        let config = PresigningConfig::expires_in(expires).map_err(|source| ProviderError::sdk(self.provider, "sign the upload")(source))?;
        self.s3.put_object().bucket(bucket).key(key).presigned(config).await.map_err(self.read_error("sign the upload"))
    }
}
