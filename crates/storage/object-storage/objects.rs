use core::{future::ready, num::NonZero};

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::types::{MultipartUpload, Object, Part};
use aws_sdk_s3::{operation::head_object::HeadObjectOutput, primitives::DateTime};
use futures::{Stream, StreamExt, TryFutureExt, TryStreamExt, stream};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use crate::s3::{ObjectStorage, with_subject};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub fn list_objects<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<Object, ProviderError>> + Send + use<'storage> {
        let request = self.s3.list_objects_v2().bucket(bucket).prefix(prefix);
        self.paginate("list the objects of the bucket", move |[token, _]| {
            let answer = request.clone().set_continuation_token(token).send();
            answer.map_ok(|page| (page.contents.unwrap_or_default(), page.is_truncated, [page.next_continuation_token, None]))
        })
    }

    pub fn list_uploads<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<MultipartUpload, ProviderError>> + Send + use<'storage> {
        let request = self.s3.list_multipart_uploads().bucket(bucket).prefix(prefix);
        self.paginate("list the unfinished uploads of the bucket", move |[key, upload]| {
            let answer = request.clone().set_key_marker(key).set_upload_id_marker(upload).send();
            answer.map_ok(|page| (page.uploads.unwrap_or_default(), page.is_truncated, [page.next_key_marker, page.next_upload_id_marker]))
        })
    }

    pub async fn abort_uploads(
        &self,
        bucket: &str,
        prefix: &str,
        select: impl Fn(&str, DateTime) -> bool,
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(MultipartUpload, ProviderError)>, ProviderError> {
        let listed = self.list_uploads(bucket, prefix).try_collect::<Vec<_>>().await?;
        let ended = stream::iter(listed).map(async |upload| self.abort_upload(bucket, &upload, &select).await.err().map(|error| (upload, error)));
        Ok(ended.buffer_unordered(concurrency.get()).filter_map(ready).collect().await)
    }

    async fn abort_upload(&self, bucket: &str, upload: &MultipartUpload, select: impl Fn(&str, DateTime) -> bool) -> Result<(), ProviderError> {
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("the unfinished upload of {bucket}/{}", upload.key().unwrap_or_default()));
        let ((key, id), begun) = upload.key().zip(upload.upload_id()).zip(upload.initiated()).ok_or_else(incomplete)?;
        if !select(key, *begun) {
            return Ok(());
        }
        let parts = self.s3.list_parts().bucket(bucket).key(key).upload_id(id).into_paginator().items().send().try_collect().await;
        let parts = parts.map_err(|error| self.read_error("list the parts of the unfinished upload")(with_subject(key, error)));
        let received = present(parts)?.map(|parts| parts.iter().map(Part::last_modified).max().unwrap_or(Some(begun)).copied().ok_or_else(incomplete)).transpose()?;
        if received.is_none_or(|received| !select(key, received)) {
            return Ok(());
        }
        let answer = self.s3.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send().await;
        present(answer.map_err(|error| self.write_error("abort the unfinished upload")(with_subject(key, error)))).map(drop)
    }

    pub async fn head_object(&self, bucket: &str, key: &str) -> Result<Option<HeadObjectOutput>, ProviderError> {
        self.read("read the object's metadata", self.s3.head_object().bucket(bucket).key(key).send()).await
    }

    pub async fn delete_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let version = version.filter(|_| self.provider != Provider::Cloudflare).map(str::to_owned);
        match self.s3.delete_object().bucket(bucket).key(key).set_version_id(version).send().await {
            Err(error) if is_missing_object(&error) => Ok(()),
            Err(error) if error.code() == Some("ObjectLockedByBucketPolicy") => Err(self.provider.refuse(key, Refusal::State("a lock rule of the bucket keeps it"))),
            answer => answer.map(drop).map_err(|error| self.write_error("delete the object")(with_subject(key, error))),
        }
    }
}

pub(crate) fn is_missing_object<E: ProvideErrorMetadata>(error: &SdkError<E>) -> bool { matches!(error.code(), Some("NoSuchKey" | "NoSuchVersion")) }
