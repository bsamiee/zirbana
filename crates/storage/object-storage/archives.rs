use core::{fmt, iter, num::NonZero};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Seek},
    path::Path,
};

use aws_s3_transfer::error::Error;
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::types::{ObjectLockEventHold, ObjectLockLegalHoldStatus, ObjectLockMode};
use aws_sdk_s3::{
    operation::head_object::HeadObjectOutput,
    primitives::{DateTime, DateTimeFormat},
};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Either;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, Entry, Header};
use zirbana_accounts::ProviderError;
use zirbana_filesystem::digest;

use crate::objects::{ObjectProperty, is_missing_object};
use crate::s3::{ObjectStorage, is_unsupported, with_subject};

// --- [MODULES] -------------------------------------------------------------------------

mod restoration;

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

impl BucketError {
    fn conflict(key: &str, source: ProviderError) -> Self {
        match source.status() {
            Some(StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED) => Self::Changed(key.to_owned()),
            _ => source.into(),
        }
    }

    fn transfer(key: &str, source: Error, failed: impl FnOnce(Error) -> ProviderError) -> Self {
        match source.code() {
            code if is_missing_object(code) || (code == Some("NotFound") && matches!(source.operation_name(), Some("HeadObject" | "GetObject"))) => Self::Changed(key.to_owned()),
            _ => Self::conflict(key, failed(source)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BucketArchive {
    pub objects: usize,
    pub bytes: u64,
}

// --- [OBJECTS]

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
        self.version.iter().try_for_each(|version| write!(out, " (version {})", version.escape_debug()))
    }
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

#[derive(Debug, Serialize, Deserialize)]
struct Object {
    key: String,
    version: Option<String>,
    digest: [u8; 32],
    properties: Properties,
}

// --- [SNAPSHOTS]

#[derive(Debug)]
struct Listing {
    etag: String,
    version: Option<String>,
}

#[derive(Debug)]
pub struct BucketSnapshot {
    storage: ObjectStorage,
    bucket: String,
    objects: BTreeMap<String, Listing>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketCapture {
    pub archive: BucketArchive,
    pub changed: Vec<String>,
}

impl BucketCapture {
    pub fn complete(self) -> Result<BucketArchive, BucketError> { self.changed.into_iter().next().map_or(Ok(self.archive), |key| Err(BucketError::Changed(key))) }
}

// --- [FILES]

struct Writer {
    archive: Builder<File>,
    contents: BucketArchive,
}

impl Writer {
    fn create(mut destination: File) -> Result<Self, BucketError> {
        destination.rewind()?;
        destination.set_len(0)?;
        Ok(Self { archive: Builder::new(destination), contents: BucketArchive { objects: 0, bytes: 0 } })
    }

    fn write(mut self, object: &Object, contents: File) -> Result<Self, BucketError> {
        let bytes = object.properties.bytes;
        self.append("metadata", &serde_json::to_vec(object)?)?;
        self.archive.append_data(&mut header(bytes), "object", contents)?;
        Ok(Self { contents: BucketArchive { objects: self.contents.objects + 1, bytes: self.contents.bytes.saturating_add(bytes) }, ..self })
    }

    fn append(&mut self, name: &str, contents: &[u8]) -> io::Result<()> { self.archive.append_data(&mut header(contents.len() as u64), name, contents) }

    fn finish(mut self) -> Result<BucketArchive, BucketError> {
        self.append("count", &serde_json::to_vec(&self.contents.objects)?)?;
        self.archive.finish()?;
        Ok(self.contents)
    }
}

struct Member {
    object: Object,
    offset: u64,
}

impl Member {
    fn read(object: Object, contents: Option<io::Result<Entry<'_, impl io::Read>>>) -> Result<Self, BucketError> {
        let invalid = || BucketError::Entry(object.key.clone());
        let contents = contents.transpose()?.ok_or_else(invalid)?;
        let offset = contents.raw_file_position();
        let is_object = is_file(&contents, "object") && contents.size() == object.properties.bytes;
        (is_object && digest(contents)? == object.digest).ok_or_else(invalid)?;
        Ok(Self { object, offset })
    }
}

struct Index {
    fingerprint: [u8; 32],
    members: BTreeMap<String, Member>,
}

impl Index {
    fn read(path: &Path) -> Result<Self, BucketError> {
        let mut archive = Archive::new(io::BufReader::new(fs_err::File::open(path)?));
        let mut entries = archive.entries()?;
        let mut count = None;
        let members = iter::from_fn(|| match entries.next()? {
            Ok(end) if is_file(&end, "count") => {
                count = Some(decode::<usize>(end));
                None
            }
            Ok(metadata) if is_file(&metadata, "metadata") => {
                let member = decode::<Object>(metadata).and_then(|object| Member::read(object, entries.next()));
                Some(member.map(|member| (member.object.key.clone(), member)))
            }
            Ok(_) => Some(Err(BucketError::Entry("neither metadata nor count".to_owned()))),
            Err(source) => Some(Err(source.into())),
        });
        let members = members.collect::<Result<BTreeMap<_, _>, _>>()?;
        let is_whole = count.transpose()? == Some(members.len()) && entries.next().transpose()?.is_none();
        is_whole.ok_or_else(|| BucketError::Entry("object count".to_owned()))?;
        let fingerprint = members.values().try_fold(Sha256::new(), |hash, member| Ok::<_, BucketError>(hash.chain_update(serde_json::to_vec(&member.object)?)))?;
        Ok(Self { fingerprint: fingerprint.finalize().into(), members })
    }

    fn contents(&self) -> BucketArchive { BucketArchive { objects: self.members.len(), bytes: self.members.values().map(|member| member.object.properties.bytes).fold(0, u64::saturating_add) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn header(bytes: u64) -> Header {
    let mut header = Header::new_gnu();
    header.set_size(bytes);
    header.set_mode(0o600);
    header
}

fn is_file(entry: &Entry<'_, impl io::Read>, name: &str) -> bool { entry.path_bytes().as_ref() == name.as_bytes() && entry.header().entry_type().is_file() }

fn decode<T: DeserializeOwned>(entry: Entry<'_, impl io::Read>) -> Result<T, BucketError> {
    let mut decoder = serde_json::Deserializer::from_reader(io::BufReader::new(entry));
    let value = serde_path_to_error::deserialize(&mut decoder)?;
    decoder.end()?;
    Ok(value)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, BucketError> + Send + 'static) -> Result<T, BucketError> { tokio::task::spawn_blocking(work).await? }

// --- [CAPTURE]

impl BucketSnapshot {
    #[must_use]
    pub fn is_versioned(&self) -> bool { self.objects.values().all(|listing| listing.version.as_deref().is_some_and(|version| version != "null")) }

    pub async fn archive(self, destination: File, concurrency: NonZero<usize>) -> Result<BucketCapture, BucketError> {
        let Self { storage, bucket, objects } = self;
        let writer = blocking(move || Writer::create(destination)).await?;
        let captured = stream::iter(objects).map(async |(key, listing)| match storage.capture_object(&bucket, key, listing).await {
            Err(BucketError::Changed(key)) => Ok(Either::Right(key)),
            captured => captured.map(Either::Left),
        });
        let written = captured.buffered(concurrency.get()).try_fold((writer, Vec::new()), async |(writer, mut changed), captured| match captured {
            Either::Left((object, contents)) => Ok((blocking(move || writer.write(&object, contents)).await?, changed)),
            Either::Right(key) => {
                changed.push(key);
                Ok((writer, changed))
            }
        });
        let (writer, changed) = written.await?;
        Ok(BucketCapture { archive: blocking(|| writer.finish()).await?, changed })
    }
}

impl ObjectStorage {
    pub async fn snapshot_bucket(&self, bucket: &str, omits: impl Fn(&[u8]) -> bool) -> Result<BucketSnapshot, BucketError> {
        let versioning = match self.versioning(bucket).await {
            Err(error) if is_unsupported(&error) || error.status() == Some(StatusCode::FORBIDDEN) => None,
            versioning => versioning?.filter(|_| self.capabilities.keeps_versions()),
        };
        let mut objects = match versioning {
            Some(_) => self.current_versions(bucket).await?,
            None => self.etags(bucket).await?.into_iter().map(|(key, etag)| (key, Listing { etag, version: None })).collect(),
        };
        objects.retain(|key, _| !omits(key.as_bytes()));
        Ok(BucketSnapshot { storage: self.clone(), bucket: bucket.to_owned(), objects })
    }

    async fn current_versions(&self, bucket: &str) -> Result<BTreeMap<String, Listing>, BucketError> {
        let versions = self.list_object_versions(bucket, "").try_filter_map(async |entry| Ok(entry.left().filter(|version| version.is_latest == Some(true))));
        let listings = versions.and_then(async |version| {
            let identified = version.key.zip(version.e_tag).zip(version.version_id).filter(|((key, etag), id)| ![key, etag, id].iter().any(|text| text.is_empty()));
            let ((key, etag), id) = identified.ok_or_else(|| ProviderError::incomplete(self.provider, bucket))?;
            Ok((key, Listing { etag, version: Some(id) }))
        });
        Ok(listings.try_collect().await?)
    }

    async fn capture_object(&self, bucket: &str, key: String, Listing { etag, version }: Listing) -> Result<(Object, File), BucketError> {
        let changed = || BucketError::Changed(key.clone());
        let (revision, properties) = self.read_object(bucket, &key, version.as_deref()).await?.filter(|(revision, _)| revision.etag == etag).ok_or_else(changed)?;
        let file = blocking(|| Ok(tempfile::tempfile()?)).await?;
        let failed = self.failed("download the bucket object");
        let request = self.transfer_client().await?.download().bucket(bucket).key(&key).if_match(&etag).set_version_id(revision.version.clone());
        let download = request.write_to_file(file.try_clone()?).map_err(&failed)?;
        let object = download.join().await.map_err(|source| BucketError::transfer(&key, source, failed))?.object_meta;
        let is_unmodified = object.last_modified().is_none_or(|time| revision.modified == Some((time.secs(), time.subsec_nanos())));
        (is_unmodified && self.is_revision(&revision, object.e_tag(), object.version_id())).ok_or_else(changed)?;
        blocking(move || {
            let mut contents = file;
            (properties.bytes == contents.metadata()?.len()).ok_or_else(|| BucketError::Changed(key.clone()))?;
            let digest = digest(&mut contents)?;
            contents.rewind()?;
            Ok((Object { key, version: revision.version, digest, properties }, contents))
        })
        .await
    }

    // --- [OBJECTS]

    async fn etags(&self, bucket: &str) -> Result<BTreeMap<String, String>, BucketError> {
        let objects = self.list_objects(bucket, "").map_err(BucketError::from);
        let inventory = objects.try_fold(BTreeMap::new(), async |mut etags, object| {
            let identified = object.key.zip(object.e_tag).filter(|(key, etag)| !key.is_empty() && !etag.is_empty() && etag != "*");
            let (key, etag) = identified.ok_or_else(|| ProviderError::incomplete(self.provider, bucket))?;
            etags.insert(key, etag).is_none().then_some(etags).ok_or_else(|| BucketError::Concurrent(bucket.to_owned()))
        });
        inventory.await
    }

    async fn read_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<Option<(Revision, Properties)>, BucketError> {
        let Some(head) = self.head_object(bucket, key, version).await? else { return Ok(None) };
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("{bucket}/{key}"));
        let tags = self.object_tags(bucket, key, &head).await?;
        let expires = head.expires_string().map(|expires| DateTime::from_str(expires, DateTimeFormat::HttpDate)).transpose();
        let retention = (
            head.object_lock_mode.as_ref().map(ObjectLockMode::as_str),
            head.object_lock_retain_until_date.map(|time| (time.secs(), time.subsec_nanos())),
            head.object_lock_legal_hold_status.as_ref().map(ObjectLockLegalHoldStatus::as_str),
            head.object_lock_event_hold.as_ref().map(ObjectLockEventHold::as_str),
            head.object_lock_event_hold_duration_days,
            head.object_lock_event_hold_duration_years,
        );
        let properties = Properties {
            bytes: head.content_length.and_then(|bytes| u64::try_from(bytes).ok()).filter(|_| head.missing_meta.unwrap_or_default() == 0).ok_or_else(incomplete)?,
            content_type: head.content_type,
            content_encoding: head.content_encoding,
            content_disposition: head.content_disposition,
            content_language: head.content_language,
            cache_control: head.cache_control,
            website_redirect_location: head.website_redirect_location,
            expires: expires.map_err(ProviderError::sdk(self.provider, "read the bucket object's expiration header"))?.map(|date| date.secs()),
            metadata: head.metadata.into_iter().flatten().collect(),
            tags,
        };
        let revision = Revision {
            etag: head.e_tag.filter(|etag| !etag.is_empty() && etag != "*").ok_or_else(incomplete)?,
            version: head.version_id,
            modified: head.last_modified.map(|time| (time.secs(), time.subsec_nanos())),
            properties: Sha256::digest(serde_json::to_vec(&(&properties, retention))?).into(),
        };
        Ok(Some((revision, properties)))
    }

    async fn object_tags(&self, bucket: &str, key: &str, head: &HeadObjectOutput) -> Result<Option<BTreeMap<String, String>>, BucketError> {
        if !self.capabilities.keeps(ObjectProperty::Tags) {
            return Ok(None);
        }
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("{bucket}/{key}"));
        let answer = self.s3.get_object_tagging().bucket(bucket).key(key).set_version_id(head.version_id.clone()).send().await;
        let tags = match answer.map_err(|source| self.object_read_error(key, "read the bucket object's tags", source)) {
            Ok(tagged) if tagged.version_id.is_some() && tagged.version_id != head.version_id => return Err(incomplete().into()),
            Ok(tagged) => Some(tagged.tag_set.into_iter().map(|tag| (tag.key, tag.value)).collect::<BTreeMap<_, _>>()),
            Err(BucketError::Transfer(source)) if is_unsupported(&source) && head.tag_count.unwrap_or_default() == 0 => None,
            Err(source) => return Err(source),
        };
        let is_counted = head.tag_count.is_none_or(|count| usize::try_from(count) == Ok(tags.as_ref().map_or(0, BTreeMap::len)));
        is_counted.then_some(tags).ok_or_else(|| BucketError::Changed(key.to_owned()))
    }

    fn is_revision(&self, revision: &Revision, etag: Option<&str>, version: Option<&str>) -> bool {
        etag == Some(revision.etag.as_str()) && (!self.capabilities.keeps_versions() || version.unwrap_or("null") == revision.version.as_deref().unwrap_or("null"))
    }

    fn object_read_error<E: ProvideErrorMetadata>(&self, key: &str, operation: &'static str, source: SdkError<E>) -> BucketError {
        match source.code() {
            code if code == Some("NotFound") || is_missing_object(code) => BucketError::Changed(key.to_owned()),
            _ => BucketError::conflict(key, self.read_error(operation)(with_subject(key, source))),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::restoration::{BucketChanges, BucketRestore, RestoreConditions};
