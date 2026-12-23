use core::num::NonZero;

use aws_sdk_s3::operation::head_object::{HeadObjectError, HeadObjectOutput};
use aws_sdk_s3::types::{Delete, Object, ObjectIdentifier};
use futures::{StreamExt, stream};

use crate::client::ObjectStorage;
use crate::errors::{Request, StorageError, input_error, read_error, write_error};

// --- [VALUES] --------------------------------------------------------------------------

const DELETE_LIMIT: usize = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectVersion {
    pub key: String,
    pub version: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("the store refused to delete {key:?}: {code:?} {message:?}")]
struct Refused {
    key: Option<String>,
    code: Option<String>,
    message: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn list_objects(&self, bucket: &str, prefix: &str) -> Result<Vec<Object>, StorageError> {
        const OPERATION: &str = "ListObjectsV2";
        let mut pages = self.s3.list_objects_v2().bucket(bucket).prefix(prefix).into_paginator().send();
        let mut objects = Vec::new();
        let mut previous = None;
        while let Some(page) = pages.try_next().await.map_err(read_error(OPERATION, prefix))? {
            if page.is_truncated() == Some(true) {
                let next = page.next_continuation_token().filter(|token| !token.is_empty());
                let advances = next.is_some() && next != previous.as_deref();
                advances.then_some(()).ok_or_else(|| StorageError::Incomplete { request: Request::new(OPERATION, prefix), field: "advancing NextContinuationToken" })?;
                previous = next.map(str::to_owned);
            }
            objects.extend(page.contents.into_iter().flatten());
        }
        Ok(objects)
    }

    pub async fn head_object(&self, bucket: &str, key: &str) -> Result<Option<HeadObjectOutput>, StorageError> {
        match self.s3.head_object().bucket(bucket).key(key).send().await {
            Ok(output) => Ok(Some(output)),
            Err(error) if error.as_service_error().is_some_and(HeadObjectError::is_not_found) => Ok(None),
            Err(error) => Err(read_error("HeadObject", key)(error)),
        }
    }

    pub async fn delete_objects(&self, bucket: &str, objects: &[ObjectVersion], concurrency: NonZero<usize>) -> Vec<StorageError> {
        if self.capabilities().batch_delete.is_supported() {
            let batches = stream::iter(objects.chunks(DELETE_LIMIT)).map(async |batch| self.delete_batch(bucket, batch).await.unwrap_or_else(|error| vec![error]));
            batches.buffered(concurrency.get()).flat_map(stream::iter).collect().await
        } else {
            let deletions = stream::iter(objects).map(async |ObjectVersion { key, version }| {
                self.s3.delete_object().bucket(bucket).key(key).set_version_id(version.clone()).send().await.map_err(write_error("DeleteObject", key)).err()
            });
            deletions.buffered(concurrency.get()).filter_map(core::future::ready).collect().await
        }
    }

    async fn delete_batch(&self, bucket: &str, objects: &[ObjectVersion]) -> Result<Vec<StorageError>, StorageError> {
        const OPERATION: &str = "DeleteObjects";
        let identifiers = objects
            .iter()
            .map(|ObjectVersion { key, version }| ObjectIdentifier::builder().key(key).set_version_id(version.clone()).build().map_err(input_error(OPERATION, key)))
            .collect::<Result<Vec<_>, _>>()?;
        let delete = Delete::builder().set_objects(Some(identifiers)).quiet(true).build().map_err(input_error(OPERATION, bucket))?;
        let answer = self.s3.delete_objects().bucket(bucket).delete(delete).send().await.map_err(write_error(OPERATION, bucket))?;
        Ok(answer
            .errors
            .into_iter()
            .flatten()
            .map(|error| StorageError::Rejected {
                request: Request::new(OPERATION, error.key().unwrap_or(bucket)),
                status: None,
                code: error.code().map(str::to_owned),
                source: Box::new(Refused { key: error.key, code: error.code, message: error.message }),
            })
            .collect())
    }
}
