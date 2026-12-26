use core::{future::ready, num::NonZero};

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::types::{DeleteMarkerEntry, MultipartUpload, Object, ObjectVersion};
use aws_sdk_s3::{operation::head_object::HeadObjectOutput, primitives::DateTime};
use futures::{
    Stream, StreamExt, TryFutureExt, TryStreamExt,
    future::{OptionFuture, join_all},
    stream,
};
use itertools::Either;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use crate::s3::{ObjectStorage, with_subject};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Capability {
    Versions,
    ObjectLock,
    ConditionalWrite,
    ConditionalDelete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    #[must_use]
    pub fn supports(&self, capability: Capability) -> bool {
        match capability {
            Capability::Versions => self.provider != Provider::Cloudflare,
            Capability::ObjectLock => !matches!(self.provider, Provider::Cloudflare | Provider::Digitalocean),
            Capability::ConditionalWrite => self.provider != Provider::Backblaze,
            Capability::ConditionalDelete => !matches!(self.provider, Provider::Backblaze | Provider::Cloudflare),
        }
    }

    pub fn list_objects<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<Object, ProviderError>> + Send + use<'storage> {
        let request = self.s3.list_objects_v2().bucket(bucket).prefix(prefix);
        self.paginate("list the objects of the bucket", move |[token, _]| {
            let answer = request.clone().set_continuation_token(token).send();
            answer.map_ok(|page| {
                let complete = page.common_prefixes().is_empty() && page.key_count.is_none_or(|count| usize::try_from(count) == Ok(page.contents().len()));
                (page.contents.unwrap_or_default(), page.is_truncated.filter(|_| complete), [page.next_continuation_token, None])
            })
        })
    }

    pub fn list_object_versions<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<Either<ObjectVersion, DeleteMarkerEntry>, ProviderError>> + Send + use<'storage> {
        let request = self.s3.list_object_versions().bucket(bucket).prefix(prefix);
        let versions = self.paginate("list the bucket's object versions", move |[key, version]| {
            let answer = request.clone().set_key_marker(key).set_version_id_marker(version).send();
            answer.map_ok(|page| {
                let listed = page.versions.into_iter().flatten().map(Either::Left).chain(page.delete_markers.into_iter().flatten().map(Either::Right));
                (listed.collect(), page.is_truncated, [page.next_key_marker, page.next_version_id_marker])
            })
        });
        if self.supports(Capability::Versions) {
            futures::future::Either::Left(versions)
        } else {
            futures::future::Either::Right(stream::once(ready(Err(self.provider.refuse(bucket, Refusal::Unsupported("it keeps no object versions"))))))
        }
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
        let ((key, id), begun) = upload.key().zip(upload.upload_id()).filter(|(key, id)| !key.is_empty() && !id.is_empty()).zip(upload.initiated()).ok_or_else(incomplete)?;
        let selected = select(key, *begun).then(async || {
            let request = self.s3.list_parts().bucket(bucket).key(key).upload_id(id);
            let parts = self.paginate("list the parts of the unfinished upload", move |[marker, _]| {
                request.clone().set_part_number_marker(marker).send().map_err(move |error| with_subject(key, error)).map_ok(|page| {
                    let next = page.next_part_number_marker.filter(|_| page.is_truncated == Some(true));
                    (page.parts.unwrap_or_default(), page.is_truncated, [next, None])
                })
            });
            let received = parts.try_fold(*begun, |latest, part| ready(part.last_modified.map(|time| latest.max(time)).ok_or_else(incomplete))).await;
            let idle = present(received)?.filter(|time| select(key, *time));
            OptionFuture::from(idle.map(async |_| {
                let answer = self.s3.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send().await;
                present(answer.map_err(|error| self.write_error("abort the unfinished upload")(with_subject(key, error)))).map(drop)
            }))
            .await
            .transpose()
            .map(drop)
        });
        OptionFuture::from(selected).await.transpose().map(drop)
    }

    pub async fn head_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<Option<HeadObjectOutput>, ProviderError> {
        let request = self.s3.head_object().bucket(bucket).key(key).set_version_id(self.object_version(key, version)?);
        let head = match Box::pin(request.send()).await {
            Err(error) if error.code() == Some("NoSuchBucket") => Err(self.read_error("read the object's metadata")(with_subject(bucket, error))),
            answer => present(answer.map_err(self.read_error("read the object's metadata"))),
        }?;
        head.map(|mut head| {
            self.require_version(key, version, head.version_id())?;
            head.version_id = head.version_id.or_else(|| version.map(str::to_owned)).filter(|id| self.supports(Capability::Versions) && !id.is_empty());
            Ok(head)
        })
        .transpose()
    }

    pub async fn delete_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<(), ProviderError> { self.remove_object(bucket, key, version, None, false).await }

    pub(crate) async fn remove_object(&self, bucket: &str, key: &str, version: Option<&str>, etag: Option<String>, bypass: bool) -> Result<(), ProviderError> {
        let request = self
            .s3
            .delete_object()
            .bucket(bucket)
            .key(key)
            .set_version_id(self.object_version(key, version)?)
            .set_if_match(etag)
            .set_bypass_governance_retention((bypass && self.supports(Capability::ObjectLock)).then_some(true));
        match request.send().await {
            Ok(deleted) => match self.require_version(key, version, deleted.version_id()) {
                Err(_) if deleted.version_id().is_none() =>
                    self.head_object(bucket, key, version).await.and_then(|held| held.is_none().ok_or_else(|| ProviderError::incomplete(self.provider, key))).map_err(ProviderError::unconfirmed),
                answer => answer.map_err(ProviderError::unconfirmed),
            },
            Err(error) if is_missing_object(&error) => Ok(()),
            Err(error) if error.code() == Some("ObjectLockedByBucketPolicy") => Err(self.provider.refuse(key, Refusal::State("a lock rule of the bucket keeps it"))),
            Err(error) => Err(self.write_error("delete the object")(with_subject(key, error))),
        }
    }

    pub(crate) fn object_version(&self, key: &str, version: Option<&str>) -> Result<Option<String>, ProviderError> {
        match version {
            Some("") => Err(self.provider.refuse(key, Refusal::Invalid("its version is empty"))),
            Some(_) if !self.supports(Capability::Versions) => Err(self.provider.refuse(key, Refusal::Unsupported("it keeps no object versions"))),
            value => Ok(value.map(str::to_owned)),
        }
    }

    pub(crate) fn require_version(&self, key: &str, requested: Option<&str>, received: Option<&str>) -> Result<(), ProviderError> {
        match requested {
            Some(version) if received != Some(version) && !(version == "null" && received.is_none()) =>
                Err(ProviderError::incomplete(self.provider, format_args!("{key}@{version} returned version {received:?}"))),
            _ => Ok(()),
        }
    }
}

pub(crate) fn is_missing_object<E: ProvideErrorMetadata>(error: &SdkError<E>) -> bool { matches!(error.code(), Some("NoSuchKey" | "NoSuchVersion")) }

pub(crate) async fn write_objects<T, E>(writes: impl Iterator<Item = impl Future<Output = Result<T, E>>>, concurrency: NonZero<usize>) -> Result<Vec<T>, E> {
    let bound = writes.size_hint().1.unwrap_or(concurrency.get()).clamp(1, concurrency.get());
    stream::iter(writes).chunks(bound).then(join_all).map(|batch| batch.into_iter().collect::<Result<Vec<_>, _>>()).try_concat().await
}
