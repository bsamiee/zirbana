use core::sync::atomic::{AtomicBool, Ordering};
use core::{convert::identity, fmt, future::ready, num::NonZero, time::Duration};

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::{delete_object::builders::DeleteObjectFluentBuilder, head_object::HeadObjectOutput};
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{self, ChecksumMode, DeleteMarkerEntry, MultipartUpload, ObjectIdentifier, ObjectLockRetention, ObjectLockRetentionMode, ObjectVersion, Part};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::{Stream, StreamExt, TryFutureExt, TryStreamExt, stream};
use itertools::Either;
use jiff::Timestamp;
use zirbana_accounts::aws_sdk::{read_error, write_error};
use zirbana_accounts::{ProviderError, Refusal, Status, present};

use crate::s3::ObjectStorage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Object<'address> {
    pub storage: &'address ObjectStorage,
    pub bucket: &'address str,
    pub key: &'address str,
    pub version: Option<&'address str> = None,
}

impl fmt::Display for Object<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}/{}", self.bucket, self.key)?;
        self.version.iter().try_for_each(|version| write!(out, "@{version}"))
    }
}

impl Object<'_> {
    // --- [VERSIONS]

    pub(crate) fn selected(self) -> Result<Option<String>, ProviderError> {
        let selected = self.version.map(|version| {
            self.storage.capabilities.require_versions()?;
            (!version.is_empty()).then(|| version.to_owned()).ok_or(Refusal::Invalid("its version is empty"))
        });
        self.storage.require(self, selected.transpose())
    }

    pub(crate) fn identified(self, version: Option<String>) -> Option<String> {
        version.or_else(|| self.version.map(str::to_owned)).filter(|id| self.storage.capabilities.keeps_versions() && !id.is_empty())
    }

    pub(crate) fn confirm(self, received: Option<&str>) -> Result<(), ProviderError> {
        let is_selected = self.version.is_none() || unique_version(self.version) == unique_version(received);
        is_selected.ok_or_else(|| ProviderError::incomplete(self.storage.provider, format_args!("{self}, answered with version {received:?}")))
    }

    // --- [ERRORS]

    pub(crate) fn refusal<E: ProvideErrorMetadata>(self, read: impl Fn(SdkError<E>) -> ProviderError) -> impl Fn(SdkError<E>) -> ProviderError {
        move |source| {
            let code = source.code().map(str::to_owned);
            self.describe(code.as_deref(), read(source))
        }
    }

    pub(crate) fn describe(self, code: Option<&str>, error: ProviderError) -> ProviderError {
        match code {
            Some("NoSuchBucket") => self.storage.provider.refuse(self, Refusal::Invalid("its bucket does not exist")),
            _ => ProviderError::about(self)(error),
        }
    }

    // --- [REQUESTS]

    pub async fn head(self) -> Result<Option<HeadObjectOutput>, ProviderError> { self.head_with(None).await }

    pub(crate) async fn head_with(self, checksums: Option<ChecksumMode>) -> Result<Option<HeadObjectOutput>, ProviderError> {
        let Self { storage, bucket, key, .. } = self;
        let request = storage.s3.head_object().bucket(bucket).key(key).set_version_id(self.selected()?).set_checksum_mode(checksums);
        let answer = Box::pin(request.send()).await.map_err(self.refusal(read_error(storage.provider)));
        let Some(mut head) = present(answer)? else { return Ok(None) };
        self.confirm(head.version_id())?;
        head.version_id = self.identified(head.version_id);
        Ok(Some(head))
    }

    pub async fn signed_address(self, valid: Duration) -> Result<(String, Vec<(String, String)>), ProviderError> {
        let Self { storage, bucket, key, .. } = self;
        let validity = PresigningConfig::expires_in(valid.max(Duration::from_secs(1))).map_err(ProviderError::sdk(storage.provider, "sign the address of the object"))?;
        let request = storage.s3.get_object().bucket(bucket).key(key).set_version_id(self.selected()?).presigned(validity).await.map_err(read_error(storage.provider))?;
        Ok((request.uri().to_owned(), request.headers().map(|(header, value)| (header.to_owned(), value.to_owned())).collect()))
    }

    pub async fn delete(self) -> Result<(), ProviderError> { self.delete_with(identity).await }

    pub(crate) async fn delete_with(self, change: impl FnOnce(DeleteObjectFluentBuilder) -> DeleteObjectFluentBuilder) -> Result<(), ProviderError> {
        let Self { storage, bucket, key, .. } = self;
        let request = change(storage.s3.delete_object().bucket(bucket).key(key).set_version_id(self.selected()?));
        let deleted = match request.send().await {
            Err(error) if error.code() == Some("ObjectLockedByBucketPolicy") => Err(storage.provider.refuse(self, Refusal::State("a lock rule of the bucket keeps it"))),
            answer => present(answer.map_err(self.refusal(write_error(storage.provider)))),
        };
        let Some(deleted) = deleted? else { return Ok(()) };
        let confirmed = match self.confirm(deleted.version_id()) {
            Err(unnamed) if deleted.version_id().is_none() => self.head().await.and_then(|object| object.is_none().ok_or(unnamed)),
            confirmed => confirmed,
        };
        confirmed.map_err(ProviderError::unconfirmed)
    }

    pub async fn retain_until(self, until: Timestamp, mode: ObjectLockRetentionMode) -> Result<(), ProviderError> {
        let Self { storage, bucket, key, .. } = self;
        storage.require(bucket, storage.capabilities.require_retention())?;
        let selected = self.selected()?;
        if until <= Timestamp::now() {
            return Ok(());
        }
        let answer = storage.read(storage.s3.get_object_retention().bucket(bucket).key(key).set_version_id(selected.clone()).send()).await;
        let current = answer.map_err(ProviderError::unread(self))?.and_then(|answer| answer.retention).unwrap_or_else(|| ObjectLockRetention::builder().build());
        let mut extended = current.clone();
        extended.mode = extended.mode.filter(|current| *current == ObjectLockRetentionMode::Compliance).or(Some(mode));
        extended.retain_until_date = extended.retain_until_date.max(Some(DateTime::from_jiff(until)));
        if extended == current {
            return Ok(());
        }
        let request = storage.s3.put_object_retention().bucket(bucket).key(key).set_version_id(selected).retention(extended);
        match request.send().await.map_err(self.refusal(write_error(storage.provider))) {
            Err(error) if error.status() == Status::Absent => Err(storage.provider.refuse(self, Refusal::Absent)),
            answer => answer.map(drop),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LISTINGS]

impl ObjectStorage {
    pub const fn object<'address>(&'address self, bucket: &'address str, key: &'address str) -> Object<'address> { Object { storage: self, bucket, key, .. } }

    pub fn list_objects<'storage>(&'storage self, bucket: &str, prefix: &str) -> impl Stream<Item = Result<types::Object, ProviderError>> + Send + use<'storage> {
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

    pub(crate) fn list_entries(&self, bucket: &str, is_versioned: bool) -> impl Stream<Item = Result<(ObjectIdentifier, bool), ProviderError>> + Send {
        let incomplete = move || ProviderError::incomplete(self.provider, format_args!("an object of {bucket}"));
        let entry = move |key: Option<String>, version, etag, is_latest| {
            let object = ObjectIdentifier::builder().set_key(key.filter(|key| !key.is_empty())).set_version_id(version).set_e_tag(etag).build();
            object.map(|object| (object, is_latest)).map_err(|_| incomplete())
        };
        let given = move |name| comparable(name).map(Some).ok_or_else(incomplete);
        if is_versioned {
            let versions = self.list_object_versions(bucket, "").map(move |listed| match listed? {
                Either::Left(object) => entry(object.key, given(object.version_id)?, given(object.e_tag)?, object.is_latest == Some(true)),
                Either::Right(marker) => entry(marker.key, given(marker.version_id)?, None, false),
            });
            versions.left_stream()
        } else {
            let objects = self.list_objects(bucket, "").map(move |listed| listed.and_then(|object| entry(object.key, None, given(object.e_tag)?, true)));
            objects.right_stream()
        }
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
        let object @ Object { key, .. } = self.object(bucket, upload.key().unwrap_or_default());
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("the unfinished upload of {object}"));
        let (id, begun) = upload.upload_id().filter(|id| !key.is_empty() && !id.is_empty()).zip(upload.initiated()).ok_or_else(incomplete)?;
        let is_selected = |received: &DateTime| received.to_jiff().is_ok_and(|received| select(key, received));
        if !is_selected(begun) {
            return Ok(());
        }
        let listed = self.s3.list_parts().bucket(bucket).key(key).upload_id(id).into_paginator().items().send().try_collect().await;
        let Some(parts) = present(listed.map_err(object.refusal(read_error(self.provider))))? else { return Ok(()) };
        let received = parts.iter().map(Part::last_modified).collect::<Option<Vec<_>>>().ok_or_else(incomplete)?;
        if !received.into_iter().chain([begun]).max().is_some_and(is_selected) {
            return Ok(());
        }
        let answer = self.write(self.s3.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send()).await;
        present(answer.map_err(ProviderError::about(object))).map(drop)
    }
}

// --- [IDENTITIES]

pub(crate) fn comparable(name: Option<String>) -> Option<String> { name.filter(|name| !matches!(name.as_str(), "" | "*")) }

pub(crate) fn unique_version(id: Option<&str>) -> Option<&str> { id.filter(|id| !matches!(*id, "" | "null")) }

// --- [CONCURRENCY]

pub(crate) async fn write_objects<T, E>(writes: impl Iterator<Item = impl Future<Output = Result<T, E>>>, concurrency: NonZero<usize>) -> Result<Vec<T>, E> {
    let has_failed = AtomicBool::new(false);
    let started = stream::iter(writes).take_while(|_| ready(!has_failed.load(Ordering::Relaxed)));
    let outcomes = started.buffer_unordered(concurrency.get()).inspect(|outcome| _ = has_failed.fetch_or(outcome.is_err(), Ordering::Relaxed));
    outcomes.collect::<Vec<_>>().await.into_iter().collect()
}
