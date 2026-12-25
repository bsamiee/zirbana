use core::future::ready;
use core::num::NonZero;
use core::slice;

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::delete_object::DeleteObjectError;
use aws_sdk_s3::operation::head_object::{HeadObjectError, HeadObjectOutput};
use aws_sdk_s3::types::{self, Delete, Object, ObjectIdentifier, ObjectLockLegalHoldStatus};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Itertools;
use zirbana_accounts::{ProviderError, Refusal};

use crate::client::{ObjectStorage, is_unsupported};

// --- [VALUES] --------------------------------------------------------------------------

const DELETE_LIMIT: usize = 1_000;

const DELETE: &str = "delete the objects";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub fn list_objects<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<Object, ProviderError>> + Send + use<'storage> {
        const LIST: &str = "list the objects of the bucket";
        let paginated = self.s3.list_objects_v2().bucket(bucket).prefix(prefix).into_paginator().send();
        let pages = stream::unfold(paginated, async |mut listed| listed.next().await.map(|page| (page, listed)));
        let objects = pages.map_err(self.read_error(LIST)).map_ok(move |page| {
            let next = page.next_continuation_token.filter(|next| !next.is_empty() && page.continuation_token.as_ref() != Some(next));
            let stopped = self.next(LIST, page.is_truncated, next).err();
            stream::iter(page.contents.unwrap_or_default().into_iter().map(Ok).chain(stopped.map(Err)))
        });
        objects.try_flatten()
    }

    pub async fn head_object(&self, bucket: &str, key: &str) -> Result<Option<HeadObjectOutput>, ProviderError> {
        match self.s3.head_object().bucket(bucket).key(key).send().await {
            Err(error) if error.as_service_error().is_some_and(HeadObjectError::is_not_found) => Ok(None),
            answer => answer.map(Some).map_err(self.read_error("read the object's metadata")),
        }
    }

    pub async fn delete_objects<'object>(&self, bucket: &str, objects: &'object [ObjectIdentifier], concurrency: NonZero<usize>) -> Vec<(&'object [ObjectIdentifier], ProviderError)> {
        let batches = objects.chunks(DELETE_LIMIT).map(|batch| self.delete_batch(bucket, batch)).collect::<Vec<_>>();
        let answered = stream::iter(batches).buffered(concurrency.get()).collect::<Vec<_>>().await;
        let (left, failed): (Vec<_>, Vec<_>) = answered.into_iter().partition_result();
        let single = left.into_iter().flatten().map(async |object| Box::pin(self.delete_object(bucket, object)).await).collect::<Vec<_>>();
        let refused = stream::iter(single).buffered(concurrency.get()).filter_map(ready).collect::<Vec<_>>().await;
        failed.into_iter().chain(refused).collect()
    }

    async fn delete_batch<'object>(&self, bucket: &str, batch: &'object [ObjectIdentifier]) -> Result<Vec<&'object ObjectIdentifier>, (&'object [ObjectIdentifier], ProviderError)> {
        let delete = Delete::builder().set_objects(Some(batch.to_vec())).quiet(true).build().map_err(|source| (batch, ProviderError::sdk(self.provider, DELETE)(source)))?;
        match self.s3.delete_objects().bucket(bucket).delete(delete).send().await.map_err(self.write_error(DELETE)) {
            Ok(answer) => {
                let errors = answer.errors.unwrap_or_default();
                let left = batch.iter().filter(|object| errors.iter().any(|error| names(error, object))).collect::<Vec<_>>();
                Ok(if left.len() < errors.len() { batch.iter().collect() } else { left })
            }
            Err(error) if is_unsupported(&error) || error.status() == Some(StatusCode::BAD_REQUEST) => Ok(batch.iter().collect()),
            Err(error) => Err((batch, error)),
        }
    }

    async fn delete_object<'object>(&self, bucket: &str, object: &'object ObjectIdentifier) -> Option<(&'object [ObjectIdentifier], ProviderError)> {
        let ObjectIdentifier { key, version_id, e_tag, last_modified_time, size, .. } = object;
        let request = self.s3.delete_object().bucket(bucket).key(key).set_version_id(version_id.clone());
        let stated = request.set_if_match(e_tag.clone()).set_if_match_last_modified_time(*last_modified_time).set_if_match_size(*size);
        let failed = stated.send().await.err().filter(|error| !is_gone(error))?;
        let is_held = failed.code() == Some("ObjectLockedByBucketPolicy") || failed.as_service_error().is_some() && self.is_held(bucket, object).await;
        let error = if is_held {
            self.provider.refuse(key, Refusal::State("a retention rule or legal hold keeps it"))
        } else {
            self.write_error(DELETE)(failed.map_service_error(|error| {
                let reason = format!("{key}: {}", error.message().unwrap_or("the store gave no reason"));
                DeleteObjectError::generic(error.meta().clone().into_builder().message(reason).build())
            }))
        };
        Some((slice::from_ref(object), error))
    }

    async fn is_held(&self, bucket: &str, object: &ObjectIdentifier) -> bool {
        let found = self.s3.head_object().bucket(bucket).key(&object.key).set_version_id(object.version_id.clone()).send().await;
        found.is_ok_and(|found| found.object_lock_legal_hold_status == Some(ObjectLockLegalHoldStatus::On) || found.object_lock_retain_until_date > self.now())
    }
}

fn names(error: &types::Error, object: &ObjectIdentifier) -> bool {
    let is_version = |version: &str| version.is_empty() || object.version_id().is_none_or(|held| held == version);
    error.key() == Some(object.key()) && error.version_id().is_none_or(is_version)
}

pub(crate) fn is_gone<E: ProvideErrorMetadata>(error: &SdkError<E>) -> bool { matches!(error.code(), Some("NoSuchKey" | "NoSuchVersion")) }
