use core::sync::atomic::{AtomicBool, Ordering};
use core::{future::ready, num::NonZero, time::Duration};

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::operation::head_object::HeadObjectOutput;
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{ChecksumMode, DeleteMarkerEntry, MultipartUpload, Object, ObjectLockEventHold, ObjectLockRetention, ObjectLockRetentionMode, ObjectVersion};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::{Stream, StreamExt, TryFutureExt, TryStreamExt, stream};
use itertools::Either;
use jiff::Timestamp;
use zirbana_accounts::aws_sdk::{read_error, write_error};
use zirbana_accounts::{ProviderError, Refusal, present};

use crate::s3::ObjectStorage;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LISTINGS]

impl ObjectStorage {
    pub fn list_objects<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<Object, ProviderError>> + Send + use<'storage> {
        let request = self.s3.list_objects_v2().bucket(bucket).prefix(prefix);
        self.paginate(move |[token, _]| {
            let answer = request.clone().set_continuation_token(token).send();
            answer.map_ok(|page| {
                let is_whole = page.common_prefixes().is_empty() && page.key_count.is_none_or(|count| usize::try_from(count) == Ok(page.contents().len()));
                (page.contents.unwrap_or_default(), page.is_truncated.filter(|_| is_whole), [page.next_continuation_token, None])
            })
        })
    }

    pub fn list_object_versions<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<Either<ObjectVersion, DeleteMarkerEntry>, ProviderError>> + Send + use<'storage> {
        let request = self.s3.list_object_versions().bucket(bucket).prefix(prefix);
        let versions = self.paginate(move |[key, version]| {
            let answer = request.clone().set_key_marker(key).set_version_id_marker(version).send();
            answer.map_ok(|page| {
                let versions = page.versions.into_iter().flatten().map(Either::Left);
                let markers = page.delete_markers.into_iter().flatten().map(Either::Right);
                (versions.chain(markers).collect(), page.is_truncated, [page.next_key_marker, page.next_version_id_marker])
            })
        });
        let supported = self.require(bucket, self.capabilities.require_versions());
        stream::once(ready(supported.map(|()| versions))).try_flatten()
    }

    pub fn list_uploads<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<MultipartUpload, ProviderError>> + Send + use<'storage> {
        let request = self.s3.list_multipart_uploads().bucket(bucket).prefix(prefix);
        self.paginate(move |[key, upload]| {
            let answer = request.clone().set_key_marker(key).set_upload_id_marker(upload).send();
            answer.map_ok(|page| (page.uploads.unwrap_or_default(), page.is_truncated, [page.next_key_marker, page.next_upload_id_marker]))
        })
    }
}

// --- [UPLOADS]

impl ObjectStorage {
    pub async fn abort_uploads(
        &self,
        bucket: &str,
        prefix: &str,
        select: impl Fn(&str, Timestamp) -> bool,
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(MultipartUpload, ProviderError)>, ProviderError> {
        let uploads = self.list_uploads(bucket, prefix).try_collect::<Vec<_>>().await?;
        let aborted = stream::iter(uploads).map(async |upload| self.abort_upload(bucket, &upload, &select).await.err().map(|error| (upload, error)));
        Ok(aborted.buffer_unordered(concurrency.get()).filter_map(ready).collect().await)
    }

    async fn abort_upload(&self, bucket: &str, upload: &MultipartUpload, select: impl Fn(&str, Timestamp) -> bool) -> Result<(), ProviderError> {
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("the unfinished upload of {bucket}/{}", upload.key().unwrap_or_default()));
        let ((key, id), begun) = upload.key().zip(upload.upload_id()).filter(|(key, id)| !key.is_empty() && !id.is_empty()).zip(upload.initiated()).ok_or_else(incomplete)?;
        let is_selected = |received: DateTime| received.to_jiff().is_ok_and(|received| select(key, received));
        if !is_selected(*begun) {
            return Ok(());
        }
        let request = self.s3.list_parts().bucket(bucket).key(key).upload_id(id);
        let parts = self.paginate(move |[marker, _]| {
            request.clone().set_part_number_marker(marker).send().map_ok(|page| {
                let next = page.next_part_number_marker.filter(|_| page.is_truncated == Some(true));
                (page.parts.unwrap_or_default(), page.is_truncated, [next, None])
            })
        });
        let received = parts.try_fold(*begun, |latest, part| ready(part.last_modified.map(|time| latest.max(time)).ok_or_else(incomplete))).await;
        match present(received.map_err(ProviderError::about(key)))? {
            Some(latest) if is_selected(latest) => {
                let answer = self.write(self.s3.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send()).await;
                present(answer.map_err(ProviderError::about(key))).map(drop)
            }
            Some(_) | None => Ok(()),
        }
    }
}

// --- [OBJECTS]

impl ObjectStorage {
    pub async fn head_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<Option<HeadObjectOutput>, ProviderError> { self.head(bucket, key, version, None).await }

    pub(crate) async fn head(&self, bucket: &str, key: &str, version: Option<&str>, checksums: Option<ChecksumMode>) -> Result<Option<HeadObjectOutput>, ProviderError> {
        let request = self.s3.head_object().bucket(bucket).key(key).set_version_id(self.object_version(key, version)?).set_checksum_mode(checksums);
        let head = match Box::pin(request.send()).await {
            Err(error) if error.code() == Some("NoSuchBucket") => Err(ProviderError::about(bucket)(read_error(self.provider)(error))),
            answer => present(answer.map_err(read_error(self.provider))),
        }?;
        head.map(|mut head| {
            self.require_version(key, version, head.version_id())?;
            head.version_id = head.version_id.or_else(|| version.map(str::to_owned)).filter(|id| self.capabilities.keeps_versions() && !id.is_empty());
            Ok(head)
        })
        .transpose()
    }

    pub async fn signed_address(&self, bucket: &str, key: &str, valid: Duration) -> Result<(String, Vec<(String, String)>), ProviderError> {
        let validity = PresigningConfig::expires_in(valid.max(Duration::from_secs(1))).map_err(ProviderError::sdk(self.provider, "sign the address of the object"))?;
        let request = self.s3.get_object().bucket(bucket).key(key).presigned(validity).await.map_err(read_error(self.provider))?;
        Ok((request.uri().to_owned(), request.headers().map(|(header, value)| (header.to_owned(), value.to_owned())).collect()))
    }

    pub async fn delete_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<(), ProviderError> { self.remove_object(bucket, key, version, None, false).await }

    pub(crate) async fn remove_object(&self, bucket: &str, key: &str, version: Option<&str>, etag: Option<String>, bypasses_governance: bool) -> Result<(), ProviderError> {
        let request = self
            .s3
            .delete_object()
            .bucket(bucket)
            .key(key)
            .set_version_id(self.object_version(key, version)?)
            .set_if_match(etag)
            .set_bypass_governance_retention(self.capabilities.longest_retention_days.filter(|_| bypasses_governance).map(|_| true));
        match request.send().await {
            Ok(deleted) => match self.require_version(key, version, deleted.version_id()) {
                Err(_) if deleted.version_id().is_none() => {
                    let remaining = self.head_object(bucket, key, version).await;
                    remaining.and_then(|object| object.is_none().ok_or_else(|| ProviderError::incomplete(self.provider, key))).map_err(ProviderError::unconfirmed)
                }
                answer => answer.map_err(ProviderError::unconfirmed),
            },
            Err(error) if is_missing_object(error.code()) => Ok(()),
            Err(error) if error.code() == Some("ObjectLockedByBucketPolicy") => Err(self.provider.refuse(key, Refusal::State("a lock rule of the bucket keeps it"))),
            Err(error) => Err(ProviderError::about(key)(write_error(self.provider)(error))),
        }
    }

    pub(crate) fn object_version(&self, key: &str, version: Option<&str>) -> Result<Option<String>, ProviderError> {
        let selected = version.map(|version| {
            self.capabilities.require_versions()?;
            (!version.is_empty()).then(|| version.to_owned()).ok_or(Refusal::Invalid("its version is empty"))
        });
        self.require(key, selected.transpose())
    }

    pub(crate) fn require_version(&self, key: &str, requested: Option<&str>, received: Option<&str>) -> Result<(), ProviderError> {
        match requested {
            Some(version) if unique_version(requested) != unique_version(received) => Err(ProviderError::incomplete(self.provider, format_args!("{key}@{version} returned version {received:?}"))),
            _ => Ok(()),
        }
    }
}

pub(crate) fn comparable_etag(etag: Option<String>) -> Option<String> { etag.filter(|etag| !matches!(etag.as_str(), "" | "*")) }

pub(crate) fn unique_version(id: Option<&str>) -> Option<&str> { id.filter(|id| !matches!(*id, "" | "null")) }

pub(crate) fn is_missing_object(code: Option<&str>) -> bool { matches!(code, Some("NoSuchKey" | "NoSuchVersion")) }

// --- [HOLDS]

impl ObjectStorage {
    pub async fn retain_until(&self, bucket: &str, key: &str, version: &str, until: Timestamp, mode: &ObjectLockRetentionMode) -> Result<(), ProviderError> {
        self.require(bucket, self.capabilities.require_retention())?;
        let selected = self.object_version(key, Some(version))?;
        if until <= Timestamp::now() {
            return Ok(());
        }
        let (subject, until) = (format!("{bucket}/{key}@{version}"), DateTime::from_jiff(until));
        let answer = self.read(self.s3.get_object_retention().bucket(bucket).key(key).set_version_id(selected).send()).await;
        let current = answer.map_err(ProviderError::unread(&subject))?.and_then(|answer| answer.retention);
        let is_retained = |current: &ObjectLockRetention| {
            let has_mode = [Some(&ObjectLockRetentionMode::Compliance), Some(mode)].contains(&current.mode());
            has_mode && current.retain_until_date >= Some(until)
        };
        if current.as_ref().is_some_and(is_retained) {
            return Ok(());
        }
        let mut extended = current.unwrap_or_else(|| ObjectLockRetention::builder().build());
        let fixed = extended.retain_until_date.filter(|_| extended.event_hold != Some(ObjectLockEventHold::On));
        extended.mode = extended.mode.filter(|current| *current == ObjectLockRetentionMode::Compliance).or_else(|| Some(mode.clone()));
        extended.retain_until_date = fixed.max(Some(until));
        match self.s3.put_object_retention().bucket(bucket).key(key).version_id(version).retention(extended).send().await {
            Err(error) if is_missing_object(error.code()) => Err(self.provider.refuse(subject, Refusal::Absent)),
            answer => answer.map(drop).map_err(write_error(self.provider)).map_err(ProviderError::about(subject)),
        }
    }
}

// --- [CONCURRENCY]

pub(crate) async fn write_objects<T, E>(writes: impl Iterator<Item = impl Future<Output = Result<T, E>>>, concurrency: NonZero<usize>) -> Result<Vec<T>, E> {
    let has_failed = AtomicBool::new(false);
    let started = stream::iter(writes).take_while(|_| ready(!has_failed.load(Ordering::Relaxed)));
    let outcomes = started.buffer_unordered(concurrency.get()).inspect(|outcome| _ = has_failed.fetch_or(outcome.is_err(), Ordering::Relaxed));
    outcomes.collect::<Vec<_>>().await.into_iter().collect()
}
