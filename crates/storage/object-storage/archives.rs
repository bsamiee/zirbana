use core::{fmt, num::NonZero};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Seek},
    path::{Path, PathBuf},
};

use aws_s3_transfer::{error::Error, io::InputStream};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::types::{ObjectLockEventHold, ObjectLockLegalHoldStatus, ObjectLockMode};
use aws_sdk_s3::{
    operation::head_object::HeadObjectOutput,
    primitives::{DateTime, DateTimeFormat},
};
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use http::StatusCode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, Header};
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_filesystem::digest;

use crate::{
    ObjectStorage, RestoreConditions,
    objects::{is_missing_object, write_objects},
    s3::{is_unsupported, with_subject},
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BucketError {
    #[error("bucket object `{0}` changed since it was read")]
    Changed(String),
    #[error("the bucket, archive or restore conditions differ from the reviewed plan")]
    Plan,
    #[error("the store cannot enforce all required bucket conditions\n{0}")]
    Unsupported(Box<BucketRestore>),
    #[error("bucket `{0}` changed during restore")]
    Concurrent(String),
    #[error("the bucket archive contains an invalid entry: {0}")]
    Entry(String),
    #[error(transparent)]
    Transfer(#[from] ProviderError),
    #[error(transparent)]
    File(#[from] io::Error),
    #[error(transparent)]
    Metadata(#[from] serde_json::Error),
    #[error(transparent)]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BucketArchive {
    pub objects: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BucketChanges {
    pub added: usize,
    pub replaced: usize,
    pub removed: usize,
}

impl BucketChanges {
    fn count(operations: &BTreeMap<String, Operation>) -> Self {
        operations.values().fold(Self::default(), |changes, operation| match operation {
            Operation::Add { .. } => Self { added: changes.added + 1, ..changes },
            Operation::Replace { .. } => Self { replaced: changes.replaced + 1, ..changes },
            Operation::Remove(_) => Self { removed: changes.removed + 1, ..changes },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BucketRestore {
    bucket: String,
    archive: [u8; 32],
    conditions: RestoreConditions,
    operations: BTreeMap<String, Operation>,
}

impl BucketRestore {
    #[must_use]
    pub fn changes(&self) -> BucketChanges { BucketChanges::count(&self.operations) }

    #[must_use]
    pub const fn conditions(&self) -> &RestoreConditions { &self.conditions }

    pub fn covers(&self, remaining: &Self) -> Result<(), BucketError> {
        (self.bucket == remaining.bucket && self.archive == remaining.archive && self.conditions.store == remaining.conditions.store).then_some(()).ok_or(BucketError::Plan)?;
        remaining.operations.iter().try_for_each(|(key, operation)| (self.operations.get(key) == Some(operation)).then_some(()).ok_or_else(|| BucketError::Changed(key.clone())))?;
        self.conditions.covers(&remaining.conditions).then_some(()).ok_or(BucketError::Plan)
    }
}

impl fmt::Display for BucketRestore {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let BucketChanges { added, replaced, removed } = self.changes();
        writeln!(out, "Bucket {} has {added} missing keys, {replaced} changed keys and {removed} keys absent from the archive", self.bucket.escape_debug())?;
        writeln!(out, "{}", self.conditions)?;
        self.operations.iter().try_for_each(|(key, operation)| match operation {
            Operation::Add { version } => writeln!(out, "  Add {} from {}", key.escape_debug(), version.as_deref().unwrap_or("an unversioned object")),
            Operation::Replace { version, current } => writeln!(out, "  Replace {} at {current} from {}", key.escape_debug(), version.as_deref().unwrap_or("an unversioned object")),
            Operation::Remove(current) => writeln!(out, "  Remove {} at {current}", key.escape_debug()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
enum Operation {
    Add { version: Option<String> },
    Replace { version: Option<String>, current: Revision },
    Remove(Revision),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Revision {
    etag: String,
    version: Option<String>,
    modified: Option<(i64, u32)>,
    properties: [u8; 32],
}

impl fmt::Display for Revision {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "ETag {}", self.etag)?;
        self.version.as_deref().map_or(Ok(()), |version| write!(out, " (version {})", version.escape_debug()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Object {
    key: String,
    version: Option<String>,
    digest: [u8; 32],
    properties: Properties,
}

struct Index {
    fingerprint: [u8; 32],
    objects: BTreeMap<String, (Object, u64)>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Properties {
    bytes: u64,
    content_type: Option<String>,
    content_encoding: Option<String>,
    content_disposition: Option<String>,
    content_language: Option<String>,
    cache_control: Option<String>,
    website_redirect_location: Option<String>,
    expires: Option<i64>,
    metadata: BTreeMap<String, String>,
    tags: Option<BTreeMap<String, String>>,
}

impl Properties {
    fn matches(&self, held: Self) -> bool {
        match (&self.tags, &held.tags) {
            (None, _) => *self == Self { tags: None, ..held },
            (Some(tags), None) if tags.is_empty() => *self == Self { tags: Some(BTreeMap::new()), ..held },
            _ => *self == held,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn archive_bucket(&self, bucket: &str, mut destination: File, concurrency: NonZero<usize>) -> Result<BucketArchive, BucketError> {
        let listed = self.bucket_inventory(bucket).await?;
        let objects = listed.len();
        let writer = tokio::task::spawn_blocking(move || {
            destination.rewind()?;
            destination.set_len(0)?;
            let mut archive = Builder::new(destination);
            let count = serde_json::to_vec(&objects)?;
            append(&mut archive, "count", count.len() as u64, count.as_slice())?;
            Ok::<_, BucketError>(archive)
        })
        .await??;
        let reading = stream::iter(listed).map(async |(key, etag)| self.capture_object(bucket, key, &etag).await);
        let (mut archive, bytes) = reading
            .buffered(concurrency.get())
            .try_fold((writer, 0_u64), async |(mut archive, bytes), (key, revision, properties, mut file)| {
                tokio::task::spawn_blocking(move || {
                    (properties.bytes == file.metadata()?.len()).then_some(()).ok_or_else(|| BucketError::Changed(key.clone()))?;
                    let object = Object { key, version: revision.version, digest: digest(&mut file)?, properties };
                    let metadata = serde_json::to_vec(&object)?;
                    append(&mut archive, "metadata", metadata.len() as u64, metadata.as_slice())?;
                    file.rewind()?;
                    append(&mut archive, "object", object.properties.bytes, file)?;
                    Ok::<_, BucketError>((archive, bytes.saturating_add(object.properties.bytes)))
                })
                .await?
            })
            .await?;
        tokio::task::spawn_blocking(move || archive.finish()).await??;
        Ok(BucketArchive { objects, bytes })
    }

    pub async fn plan_bucket_restore(&self, bucket: &str, archive: &Path, concurrency: NonZero<usize>) -> Result<BucketRestore, BucketError> {
        self.review(bucket, archive, concurrency).await.map(|(plan, ..)| plan)
    }

    async fn review(&self, bucket: &str, archive: &Path, concurrency: NonZero<usize>) -> Result<(BucketRestore, Index, BTreeMap<String, String>), BucketError> {
        let (listed, index) = futures::join!(self.bucket_inventory(bucket), members(archive.to_owned()));
        let (listed, index) = (listed?, index?);
        let tagged = index.objects.values().any(|(object, _)| object.properties.tags.as_ref().is_some_and(|tags| !tags.is_empty()));
        let unsupported = |reason| self.provider.refuse(bucket, Refusal::Unsupported(reason));
        let require_tags = |supported| (!tagged || supported).then_some(()).ok_or_else(|| unsupported("the bucket archive contains object tags unsupported by the store"));
        require_tags(self.provider != Provider::Cloudflare)?;
        (self.provider != Provider::Cloudflare || index.objects.values().all(|(object, _)| object.properties.website_redirect_location.is_none()))
            .ok_or_else(|| unsupported("R2 cannot restore object website redirects"))?;
        let observed = stream::iter(&listed).map(async |(key, etag)| {
            let (current, properties) = self.read_object(bucket, key).await?.filter(|(revision, _)| revision.etag == *etag).ok_or_else(|| BucketError::Changed(key.clone()))?;
            require_tags(properties.tags.is_some())?;
            let operation = match index.objects.get(key) {
                None => Some(Operation::Remove(current)),
                Some((object, _)) if self.matches_object(bucket, object, &current, properties).await? => None,
                Some((object, _)) => Some(Operation::Replace { version: object.version.clone(), current }),
            };
            Ok::<_, BucketError>(operation.map(|operation| (key.clone(), operation)))
        });
        let additions = index.objects.iter().filter(|(key, _)| !listed.contains_key(*key)).map(|(key, (object, _))| Ok((key.clone(), Operation::Add { version: object.version.clone() })));
        let operations = observed.buffer_unordered(concurrency.get()).try_filter_map(async |entry| Ok(entry)).chain(stream::iter(additions)).try_collect().await?;
        let conditions = self.restore_conditions(BucketChanges::count(&operations));
        let plan = BucketRestore { bucket: bucket.to_owned(), archive: index.fingerprint, conditions, operations };
        match plan {
            blocked if blocked.conditions.blocked() => Err(BucketError::Unsupported(Box::new(blocked))),
            supported => Ok((supported, index, listed)),
        }
    }

    pub async fn restore_bucket(&self, bucket: &str, archive: &Path, plan: &BucketRestore, concurrency: NonZero<usize>) -> Result<BucketArchive, BucketError> {
        let (remaining, Index { objects, .. }, mut expected) = self.review(bucket, archive, concurrency).await?;
        plan.covers(&remaining)?;
        let uploads = objects.values().filter_map(|(object, offset)| {
            let upload = |reviewed| self.restore_object(bucket, archive, object, *offset, reviewed);
            match remaining.operations.get(&object.key)? {
                Operation::Add { .. } => Some(upload(None)),
                Operation::Replace { current, .. } => Some(upload(Some(current))),
                Operation::Remove(_) => None,
            }
        });
        expected.extend(write_objects(uploads, concurrency).await?);
        let removals = remaining.operations.iter().filter_map(|(key, operation)| match operation {
            Operation::Remove(reviewed) => Some((key, reviewed)),
            Operation::Add { .. } | Operation::Replace { .. } => None,
        });
        let removing = removals.map(async |(key, reviewed)| match self.read_object(bucket, key).await? {
            None => Ok(()),
            Some((revision, _)) if revision == *reviewed => self.remove_object(bucket, key, None, Some(revision.etag), false).await.map_err(|error| conflict(key, error)),
            Some(_) => Err(BucketError::Changed(key.clone())),
        });
        write_objects(removing, concurrency).await?;
        expected.retain(|key, _| objects.contains_key(key));
        (self.bucket_inventory(bucket).await? == expected).then_some(()).ok_or_else(|| BucketError::Concurrent(bucket.to_owned()))?;
        Ok(BucketArchive { objects: objects.len(), bytes: objects.values().map(|(object, _)| object.properties.bytes).fold(0_u64, u64::saturating_add) })
    }

    async fn bucket_inventory(&self, bucket: &str) -> Result<BTreeMap<String, String>, BucketError> {
        self.list_objects(bucket, "")
            .map_err(BucketError::from)
            .try_fold(BTreeMap::new(), async |mut listed, object| {
                let (key, etag) =
                    object.key.zip(object.e_tag).filter(|(key, etag)| !key.is_empty() && !etag.is_empty() && etag != "*").ok_or_else(|| ProviderError::incomplete(self.provider, bucket))?;
                listed.insert(key, etag).is_none().then_some(listed).ok_or_else(|| BucketError::Concurrent(bucket.to_owned()))
            })
            .await
    }

    async fn read_object(&self, bucket: &str, key: &str) -> Result<Option<(Revision, Properties)>, BucketError> {
        OptionFuture::from(self.head_object(bucket, key, None).await?.map(async |head| {
            let incomplete = || ProviderError::incomplete(self.provider, format_args!("{bucket}/{key}"));
            let bytes = head.content_length.and_then(|bytes| u64::try_from(bytes).ok()).filter(|_| head.missing_meta.unwrap_or_default() == 0).ok_or_else(incomplete)?;
            let HeadObjectOutput {
                e_tag,
                version_id,
                last_modified,
                content_type,
                content_encoding,
                content_disposition,
                content_language,
                cache_control,
                website_redirect_location,
                expires_string,
                metadata,
                tag_count,
                ..
            } = head;
            let etag = e_tag.filter(|etag| !etag.is_empty() && etag != "*").ok_or_else(incomplete)?;
            let tagged = OptionFuture::from((self.provider != Provider::Cloudflare).then(|| self.s3.get_object_tagging().bucket(bucket).key(key).set_version_id(version_id.clone()).send())).await;
            let tags = match tagged.transpose().map_err(|source| self.object_read_error(key, "read the bucket object's tags", source)) {
                Ok(Some(tagged)) if tagged.version_id.is_some() && tagged.version_id != version_id => Err(incomplete().into()),
                Ok(tagged) => Ok(tagged.map(|tagged| tagged.tag_set.into_iter().map(|tag| (tag.key, tag.value)).collect::<BTreeMap<_, _>>())),
                Err(BucketError::Transfer(source)) if is_unsupported(&source) && tag_count.unwrap_or_default() == 0 => Ok(None),
                Err(source) => Err(source),
            }?;
            tag_count
                .is_none_or(|count| usize::try_from(count).is_ok_and(|count| count == tags.as_ref().map_or(0, BTreeMap::len)))
                .then_some(())
                .ok_or_else(|| BucketError::Changed(key.to_owned()))?;
            let expires = expires_string
                .as_deref()
                .map(|expires| DateTime::from_str(expires, DateTimeFormat::HttpDate))
                .transpose()
                .map_err(ProviderError::sdk(self.provider, "read the bucket object's expiration header"))?
                .map(|date| date.secs());
            let properties = Properties {
                bytes,
                content_type,
                content_encoding,
                content_disposition,
                content_language,
                cache_control,
                website_redirect_location,
                expires,
                metadata: metadata.into_iter().flatten().collect(),
                tags,
            };
            let retention = (
                head.object_lock_mode.as_ref().map(ObjectLockMode::as_str),
                head.object_lock_retain_until_date.map(|time| (time.secs(), time.subsec_nanos())),
                head.object_lock_legal_hold_status.as_ref().map(ObjectLockLegalHoldStatus::as_str),
                head.object_lock_event_hold.as_ref().map(ObjectLockEventHold::as_str),
                head.object_lock_event_hold_duration_days,
                head.object_lock_event_hold_duration_years,
            );
            let revision = Revision {
                etag,
                version: version_id,
                modified: last_modified.map(|time| (time.secs(), time.subsec_nanos())),
                properties: Sha256::digest(serde_json::to_vec(&(&properties, retention))?).into(),
            };
            Ok((revision, properties))
        }))
        .await
        .transpose()
    }

    fn same_object(&self, revision: &Revision, etag: Option<&str>, version: Option<&str>) -> bool {
        etag == Some(revision.etag.as_str()) && (self.provider == Provider::Cloudflare || version.unwrap_or("null") == revision.version.as_deref().unwrap_or("null"))
    }

    async fn capture_object(&self, bucket: &str, key: String, etag: &str) -> Result<(String, Revision, Properties, File), BucketError> {
        let (revision, properties) = self.read_object(bucket, &key).await?.filter(|(revision, _)| revision.etag == etag).ok_or_else(|| BucketError::Changed(key.clone()))?;
        let file = tokio::task::spawn_blocking(tempfile::tempfile).await??;
        let failed = self.failed("download the bucket object");
        let download = self.transfer_client().await?.download().bucket(bucket).key(&key).if_match(etag).set_version_id(revision.version.clone()).write_to_file(file.try_clone()?).map_err(&failed)?;
        let meta = download.join().await.map_err(|source| transfer_error(&key, source, failed))?.object_meta;
        (self.same_object(&revision, meta.e_tag(), meta.version_id()) && meta.last_modified().is_none_or(|time| revision.modified == Some((time.secs(), time.subsec_nanos()))))
            .then_some(())
            .ok_or_else(|| BucketError::Changed(key.clone()))?;
        Ok((key, revision, properties, file))
    }

    async fn matches_object(&self, bucket: &str, object: &Object, revision: &Revision, properties: Properties) -> Result<bool, BucketError> {
        OptionFuture::from(object.properties.matches(properties).then(async || {
            let answer = self
                .s3
                .get_object()
                .bucket(bucket)
                .key(&object.key)
                .if_match(&revision.etag)
                .set_version_id(revision.version.clone())
                .send()
                .await
                .map_err(|source| self.object_read_error(&object.key, "read the bucket object's contents", source))?;
            self.same_object(revision, answer.e_tag(), answer.version_id()).then_some(()).ok_or_else(|| BucketError::Changed(object.key.clone()))?;
            let object_body = stream::try_unfold(answer.body, async |mut body| body.try_next().await.map(|part| part.map(|part| (part, body))));
            let hash = object_body.try_fold(Sha256::new(), async |hash, part| Ok(hash.chain_update(part))).await.map_err(ProviderError::sdk(self.provider, "read the bucket object's contents"))?;
            let actual: [u8; 32] = hash.finalize().into();
            Ok::<_, BucketError>(actual == object.digest)
        }))
        .await
        .transpose()
        .map(Option::unwrap_or_default)
    }

    async fn restore_object(&self, bucket: &str, archive: &Path, object: &Object, offset: u64, reviewed: Option<&Revision>) -> Result<(String, String), BucketError> {
        let current = OptionFuture::from(reviewed.map(|_| self.read_object(bucket, &object.key))).await.transpose()?.flatten();
        (current.as_ref().map(|(revision, _)| revision) == reviewed).then_some(()).ok_or_else(|| BucketError::Changed(object.key.clone()))?;
        let Properties { bytes, content_type, content_encoding, content_disposition, content_language, cache_control, website_redirect_location, expires, metadata, tags } = &object.properties;
        let failed = self.failed("restore the bucket object");
        let tags = tags
            .as_ref()
            .or_else(|| current.as_ref().and_then(|(_, properties)| properties.tags.as_ref()))
            .filter(|tags| !tags.is_empty())
            .map(|tags| url::form_urlencoded::Serializer::new(String::new()).extend_pairs(tags).finish());
        let body = InputStream::read_from().path(archive).offset(offset).length(*bytes).build().map_err(&failed)?;
        let written = self
            .transfer_client()
            .await?
            .upload()
            .bucket(bucket)
            .key(&object.key)
            .body(body)
            .set_if_match(reviewed.map(|revision| revision.etag.clone()))
            .set_if_none_match(reviewed.is_none().then(|| "*".to_owned()))
            .set_content_type(content_type.clone())
            .set_content_encoding(content_encoding.clone())
            .set_content_disposition(content_disposition.clone())
            .set_content_language(content_language.clone())
            .set_cache_control(cache_control.clone())
            .set_website_redirect_location(website_redirect_location.clone())
            .set_expires(expires.map(DateTime::from_secs))
            .set_metadata(Some(metadata.iter().map(|(name, value)| (name.clone(), value.clone())).collect()))
            .set_tagging(tags)
            .initiate()
            .map_err(&failed)?;
        let uploaded = written.join().await.map_err(|source| transfer_error(&object.key, source, |error| failed(error).mutation()))?;
        let changed = || BucketError::Changed(object.key.clone());
        let (stored, properties) = self.read_object(bucket, &object.key).await?.filter(|(stored, _)| self.same_object(stored, uploaded.e_tag(), uploaded.version_id())).ok_or_else(changed)?;
        self.matches_object(bucket, object, &stored, properties).await?.then(|| (object.key.clone(), stored.etag)).ok_or_else(changed)
    }

    fn object_read_error<E: ProvideErrorMetadata>(&self, key: &str, operation: &'static str, source: SdkError<E>) -> BucketError {
        match source.code() {
            code if code == Some("NotFound") || is_missing_object(code) => BucketError::Changed(key.to_owned()),
            _ => conflict(key, self.read_error(operation)(with_subject(key, source))),
        }
    }
}

fn transfer_error(key: &str, source: Error, failed: impl FnOnce(Error) -> ProviderError) -> BucketError {
    match source.code() {
        code if is_missing_object(code) || (code == Some("NotFound") && matches!(source.operation_name(), Some("HeadObject" | "GetObject"))) => BucketError::Changed(key.to_owned()),
        _ => conflict(key, failed(source)),
    }
}

fn conflict(key: &str, source: ProviderError) -> BucketError {
    match source.status() {
        Some(StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED) => BucketError::Changed(key.to_owned()),
        _ => source.into(),
    }
}

fn append(archive: &mut Builder<File>, name: &str, bytes: u64, content: impl io::Read) -> io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_size(bytes);
    header.set_mode(0o600);
    archive.append_data(&mut header, name, content)
}

fn metadata<T: DeserializeOwned>(entry: Option<io::Result<tar::Entry<'_, impl io::Read>>>, name: &str) -> Result<T, BucketError> {
    let file =
        entry.transpose()?.filter(|entry| entry.path_bytes().as_ref() == name.as_bytes() && entry.header().entry_type().is_file()).ok_or_else(|| BucketError::Entry(format!("expected {name}")))?;
    let mut decoder = serde_json::Deserializer::from_reader(io::BufReader::new(file));
    let value = serde_path_to_error::deserialize(&mut decoder)?;
    decoder.end()?;
    Ok(value)
}

async fn members(path: PathBuf) -> Result<Index, BucketError> {
    tokio::task::spawn_blocking(move || {
        let mut archive = Archive::new(io::BufReader::new(fs_err::File::open(path)?));
        let mut entries = archive.entries()?;
        let count: usize = metadata(entries.next(), "count")?;
        let mut fingerprint = Sha256::new();
        let objects = core::iter::repeat_with(|| {
            let object: Object = metadata(entries.next(), "metadata")?;
            let body = entries.next().transpose()?.ok_or_else(|| BucketError::Entry(object.key.clone()))?;
            let offset = body.raw_file_position();
            let is_object = body.path_bytes().as_ref() == b"object" && body.header().entry_type().is_file() && body.size() == object.properties.bytes;
            (is_object && digest(body)? == object.digest).then_some(()).ok_or_else(|| BucketError::Entry(object.key.clone()))?;
            fingerprint.update(serde_json::to_vec(&object)?);
            Ok::<_, BucketError>((object.key.clone(), (object, offset)))
        })
        .take(count)
        .collect::<Result<BTreeMap<_, _>, _>>()?;
        (objects.len() == count && entries.next().transpose()?.is_none()).then_some(()).ok_or_else(|| BucketError::Entry("object count".to_owned()))?;
        Ok(Index { fingerprint: fingerprint.finalize().into(), objects })
    })
    .await?
}
