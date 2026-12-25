use core::future::ready;
use core::num::NonZero;

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::head_object::HeadObjectOutput;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{MultipartUpload, Object, Part};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use zirbana_accounts::http::pages;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use crate::client::{ObjectStorage, named};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub fn list_objects<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<Object, ProviderError>> + Send + use<'storage> {
        const LIST: &str = "list the objects of the bucket";
        let request = self.s3.list_objects_v2().bucket(bucket).prefix(prefix);
        let listed = pages(self.provider, None::<String>, move |token| {
            let answer = request.clone().set_continuation_token(token).send();
            async move {
                let page = answer.await.map_err(self.read_error(LIST))?;
                let next = page.next_continuation_token.filter(|next| !next.is_empty()).map(Some);
                Ok((page.contents.unwrap_or_default(), self.next(LIST, page.is_truncated, next)))
            }
        });
        listed.map_ok(|objects| stream::iter(objects.into_iter().map(Ok))).try_flatten()
    }

    pub fn list_uploads<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<MultipartUpload, ProviderError>> + Send + use<'storage> {
        const LIST: &str = "list the unfinished uploads of the bucket";
        let request = self.s3.list_multipart_uploads().bucket(bucket).prefix(prefix);
        let listed = pages(self.provider, (None::<String>, None::<String>), move |(key, upload)| {
            let answer = request.clone().set_key_marker(key).set_upload_id_marker(upload).send();
            async move {
                let page = answer.await.map_err(self.read_error(LIST))?;
                let next = page.next_key_marker.filter(|marker| !marker.is_empty()).map(|marker| (Some(marker), page.next_upload_id_marker));
                Ok((page.uploads.unwrap_or_default(), self.next(LIST, page.is_truncated, next)))
            }
        });
        listed.map_ok(|uploads| stream::iter(uploads.into_iter().map(Ok))).try_flatten()
    }

    pub async fn abort_uploads(
        &self,
        bucket: &str,
        prefix: &str,
        select: impl Fn(&str, DateTime) -> bool,
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(MultipartUpload, ProviderError)>, ProviderError> {
        let listed = self.list_uploads(bucket, prefix).try_collect::<Vec<_>>().await?;
        let ended = stream::iter(listed).map(async |upload| {
            let ended = self.abort_upload(bucket, &upload, &select).await;
            ended.err().map(|error| (upload, error))
        });
        Ok(ended.buffer_unordered(concurrency.get()).filter_map(ready).collect().await)
    }

    async fn abort_upload(&self, bucket: &str, upload: &MultipartUpload, select: impl Fn(&str, DateTime) -> bool) -> Result<(), ProviderError> {
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("the unfinished upload of {bucket}/{}", upload.key().unwrap_or_default()));
        let ((key, id), begun) = upload.key().zip(upload.upload_id()).zip(upload.initiated()).ok_or_else(incomplete)?;
        if !select(key, *begun) {
            return Ok(());
        }
        let parts = self.s3.list_parts().bucket(bucket).key(key).upload_id(id).into_paginator().items().send().try_collect().await;
        let parts = parts.map_err(|error| self.read_error("list the parts of the unfinished upload")(named(key, error)));
        let received = present(parts)?.map(|parts| parts.iter().map(Part::last_modified).max().unwrap_or(Some(begun)).copied().ok_or_else(incomplete));
        match received.transpose()? {
            Some(received) if select(key, received) => {
                let answer = self.s3.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send().await;
                present(answer.map_err(|error| self.write_error("abort the unfinished upload")(named(key, error)))).map(drop)
            }
            _ => Ok(()),
        }
    }

    pub async fn head_object(&self, bucket: &str, key: &str) -> Result<Option<HeadObjectOutput>, ProviderError> {
        present(self.s3.head_object().bucket(bucket).key(key).send().await.map_err(self.read_error("read the object's metadata")))
    }

    pub async fn delete_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let version = version.filter(|_| self.provider != Provider::Cloudflare).map(str::to_owned);
        match self.s3.delete_object().bucket(bucket).key(key).set_version_id(version).send().await {
            Err(error) if is_gone(&error) => Ok(()),
            Err(error) if error.code() == Some("ObjectLockedByBucketPolicy") => Err(self.provider.refuse(key, Refusal::State("a lock rule of the bucket keeps it"))),
            answer => answer.map(drop).map_err(|error| self.write_error("delete the object")(named(key, error))),
        }
    }
}

pub(crate) fn is_gone<E: ProvideErrorMetadata>(error: &SdkError<E>) -> bool { matches!(error.code(), Some("NoSuchKey" | "NoSuchVersion")) }
