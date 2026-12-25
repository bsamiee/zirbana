use core::future::ready;
use core::num::NonZero;
use core::slice;

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::head_object::HeadObjectOutput;
use aws_sdk_s3::types::{self, Delete, MultipartUpload, Object, ObjectIdentifier};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Itertools;
use zirbana_accounts::http::pages;
use zirbana_accounts::{Provider, ProviderError, Refusal, aws_sdk, present};

use crate::client::{ObjectStorage, is_unsupported, named};

// --- [VALUES] --------------------------------------------------------------------------

const DELETE_LIMIT: usize = 1_000;

const DELETE: &str = "delete the objects";

const LOCKED: &str = "ObjectLockedByBucketPolicy";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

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

    pub async fn head_object(&self, bucket: &str, key: &str) -> Result<Option<HeadObjectOutput>, ProviderError> {
        present(self.s3.head_object().bucket(bucket).key(key).send().await.map_err(self.read_error("read the object's metadata")))
    }
}

// --- [DELETION]

impl ObjectStorage {
    pub async fn delete_objects<'object>(&self, bucket: &str, objects: &'object [ObjectIdentifier], concurrency: NonZero<usize>) -> Vec<(&'object [ObjectIdentifier], ProviderError)> {
        let batches = objects.chunks(DELETE_LIMIT).map(|batch| self.delete_batch(bucket, batch)).collect::<Vec<_>>();
        let answered = stream::iter(batches).buffered(concurrency.get()).collect::<Vec<_>>().await;
        let (failed, unsent): (Vec<_>, Vec<_>) = answered.into_iter().partition_result();
        let single = unsent.into_iter().flatten().map(async |object| self.delete_object(bucket, object).await.err().map(|error| (slice::from_ref(object), error)));
        let single = single.collect::<Vec<_>>();
        let refused = stream::iter(single).buffered(concurrency.get()).filter_map(ready).collect::<Vec<_>>().await;
        failed.into_iter().flatten().chain(refused).collect()
    }

    async fn delete_batch<'object>(&self, bucket: &str, batch: &'object [ObjectIdentifier]) -> Result<Vec<(&'object [ObjectIdentifier], ProviderError)>, &'object [ObjectIdentifier]> {
        let answer = async {
            let delete = Delete::builder().set_objects(Some(batch.iter().map(|object| self.addressed(object)).collect())).quiet(true).build().map_err(ProviderError::sdk(self.provider, DELETE))?;
            self.s3.delete_objects().bucket(bucket).delete(delete).send().await.map_err(self.write_error(DELETE))
        };
        let refused = |error: &types::Error| {
            let (key, code) = (error.key().unwrap_or(bucket), error.code());
            let failed = match code.and_then(aws_sdk::status) {
                Some(StatusCode::NOT_FOUND) => return None,
                _ if code == Some(LOCKED) => self.locked(key),
                status => {
                    let source = format!("{key}: {}", error.message().or(code).unwrap_or("the store gave no reason")).into();
                    ProviderError::Sdk { provider: self.provider, operation: DELETE, status, after: None, source }.mutation()
                }
            };
            Some((batch.iter().find(|object| names(error, object)).map_or(batch, slice::from_ref), failed))
        };
        match answer.await {
            Ok(answer) => Ok(answer.errors().iter().filter_map(refused).collect()),
            Err(error) if is_unsupported(&error) || error.status() == Some(StatusCode::BAD_REQUEST) => Err(batch),
            Err(error) => Ok(vec![(batch, error)]),
        }
    }

    pub async fn delete_object(&self, bucket: &str, object: &ObjectIdentifier) -> Result<(), ProviderError> {
        let ObjectIdentifier { key, version_id, e_tag, last_modified_time, size, .. } = self.addressed(object);
        let request = self.s3.delete_object().bucket(bucket).key(&key).set_version_id(version_id);
        match request.set_if_match(e_tag).set_if_match_last_modified_time(last_modified_time).set_if_match_size(size).send().await {
            Err(error) if is_gone(&error) => Ok(()),
            Err(error) if error.code() == Some(LOCKED) => Err(self.locked(&key)),
            answer => answer.map(drop).map_err(|error| self.write_error(DELETE)(named(key, error))),
        }
    }

    fn addressed(&self, object: &ObjectIdentifier) -> ObjectIdentifier {
        let mut addressed = object.clone();
        addressed.version_id = addressed.version_id.filter(|_| self.provider != Provider::Cloudflare);
        addressed
    }

    fn locked(&self, key: &str) -> ProviderError { self.provider.refuse(key, Refusal::State("a lock rule of the bucket keeps it")) }
}

fn names(error: &types::Error, object: &ObjectIdentifier) -> bool {
    let is_version = |version: &str| version.is_empty() || object.version_id().is_none_or(|held| held == version);
    error.key() == Some(object.key()) && error.version_id().is_none_or(is_version)
}

pub(crate) fn is_gone<E: ProvideErrorMetadata>(error: &SdkError<E>) -> bool { matches!(error.code(), Some("NoSuchKey" | "NoSuchVersion")) }
