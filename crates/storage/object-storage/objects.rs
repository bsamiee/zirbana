use core::num::NonZero;
use core::time::Duration;

use aws_sdk_s3::operation::head_object::{HeadObjectError, HeadObjectOutput};
use aws_sdk_s3::presigning::{PresignedRequest, PresigningConfig};
use aws_sdk_s3::types::{Delete, Object, ObjectIdentifier};
use futures::{StreamExt, TryStreamExt, stream};
use zirbana_accounts::http::pages;
use zirbana_accounts::{ProviderError, aws_sdk};

use crate::client::{ObjectStorage, is_unsupported};

// --- [VALUES] --------------------------------------------------------------------------

const DELETE_LIMIT: usize = 1_000;

const DELETE: &str = "delete the objects";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectVersion {
    pub key: String,
    pub version: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn list_objects(&self, bucket: &str, prefix: &str) -> Result<Vec<Object>, ProviderError> {
        const LIST: &str = "list the objects of the bucket";
        let listed = pages(self.provider, None::<String>, async |token| {
            let page = self.s3.list_objects_v2().bucket(bucket).prefix(prefix).set_continuation_token(token).send().await.map_err(self.read_error(LIST))?;
            let next = self.next(LIST, page.is_truncated, page.next_continuation_token.filter(|next| !next.is_empty()).map(Some));
            Ok((page.contents.unwrap_or_default(), next))
        });
        listed.map_ok(|objects| stream::iter(objects.into_iter().map(Ok))).try_flatten().try_collect().await
    }

    pub async fn head_object(&self, bucket: &str, key: &str) -> Result<Option<HeadObjectOutput>, ProviderError> {
        match self.s3.head_object().bucket(bucket).key(key).send().await {
            Err(error) if error.as_service_error().is_some_and(HeadObjectError::is_not_found) => Ok(None),
            answer => answer.map(Some).map_err(self.read_error("read the object's metadata")),
        }
    }

    pub async fn presign_download(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, ProviderError> {
        const SIGN: &str = "sign the download";
        let config = PresigningConfig::expires_in(expires).map_err(ProviderError::sdk(self.provider, SIGN))?;
        self.s3.get_object().bucket(bucket).key(key).presigned(config).await.map_err(self.read_error(SIGN))
    }

    pub async fn presign_upload(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, ProviderError> {
        const SIGN: &str = "sign the upload";
        let config = PresigningConfig::expires_in(expires).map_err(ProviderError::sdk(self.provider, SIGN))?;
        self.s3.put_object().bucket(bucket).key(key).presigned(config).await.map_err(self.read_error(SIGN))
    }

    pub async fn delete_objects(&self, bucket: &str, objects: &[ObjectVersion], concurrency: NonZero<usize>) -> Vec<ProviderError> {
        let batches = objects.chunks(DELETE_LIMIT).map(|batch| self.delete_each(bucket, batch)).collect::<Vec<_>>();
        stream::iter(batches).buffered(concurrency.get()).flat_map(stream::iter).collect().await
    }

    async fn delete_each(&self, bucket: &str, objects: &[ObjectVersion]) -> Vec<ProviderError> {
        match self.delete_batch(bucket, objects).await {
            Err(error) if is_unsupported(&error) => {
                let single = objects.iter().map(|object| self.delete_object(bucket, object)).collect::<Vec<_>>();
                stream::iter(single).filter_map(core::convert::identity).collect().await
            }
            outcome => outcome.unwrap_or_else(|error| vec![error]),
        }
    }

    async fn delete_object(&self, bucket: &str, ObjectVersion { key, version }: &ObjectVersion) -> Option<ProviderError> {
        self.s3.delete_object().bucket(bucket).key(key).set_version_id(version.clone()).send().await.map_err(self.write_error(DELETE)).err()
    }

    async fn delete_batch(&self, bucket: &str, objects: &[ObjectVersion]) -> Result<Vec<ProviderError>, ProviderError> {
        let identifiers = objects.iter().map(|ObjectVersion { key, version }| ObjectIdentifier::builder().key(key).set_version_id(version.clone()).build());
        let identifiers = identifiers.collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(self.provider, DELETE))?;
        let delete = Delete::builder().set_objects(Some(identifiers)).quiet(true).build().map_err(ProviderError::sdk(self.provider, DELETE))?;
        let answer = self.s3.delete_objects().bucket(bucket).delete(delete).send().await.map_err(self.write_error(DELETE))?;
        let failed = answer.errors.into_iter().flatten().map(|error| {
            let source = format!("{}: {}", error.key().unwrap_or(bucket), error.message().or(error.code()).unwrap_or("the store gave no reason"));
            ProviderError::Sdk { provider: self.provider, operation: DELETE, status: error.code().and_then(aws_sdk::status), after: None, source: source.into() }
        });
        Ok(failed.collect())
    }
}
