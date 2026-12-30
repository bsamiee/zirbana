use core::{fmt, iter, num::NonZero};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Seek},
    path::Path,
};

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::head_object::HeadObjectOutput;
use aws_sdk_s3::types::{ChecksumMode, ChecksumType, ObjectLockEventHold, ObjectLockLegalHoldStatus, ObjectLockMode};
use aws_smithy_checksums::{ChecksumAlgorithm, http::HttpChecksum};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Either;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, Entry, Header};
use zirbana_accounts::ProviderError;
use zirbana_filesystem::digest;

use crate::capabilities::ObjectProperty;
use crate::objects::{is_missing_object, unique_version};
use crate::s3::{ObjectStorage, is_unsupported, with_subject};
use crate::transfers::Properties;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "servers")]
mod rehearsal;
mod restoration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BucketError {
    #[error("bucket object `{0}` changed since it was read. Pause its writers, then capture the bucket again or review a new plan")]
    Changed(String),
    #[error("the bucket, archive or store differs from the reviewed plan. Review a new plan")]
    Plan,
    #[error("the store cannot refuse a change that another writer made first, so nothing was written. Restore into an empty bucket\n{0}")]
    Unsupported(Box<BucketRestore>),
    #[error("bucket `{0}` changed during the restore. Pause its writers and review a new plan")]
    Concurrent(String),
    #[error("the bucket archive is damaged at {0}. Restore another one")]
    Entry(String),
    #[error("bucket `{bucket}` of a rehearsal is left behind{}", fmt::from_fn(|line| .failure.iter().try_for_each(|failure| write!(line, ", and its restore failed: {failure}"))))]
    LeftBehind { bucket: String, failure: Option<Box<Self>>, source: Box<ProviderError> },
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
    fn rejected(key: &str, code: Option<&str>, source: ProviderError) -> Self {
        let is_missing = is_missing_object(code) || code == Some("NotFound");
        let is_changed = is_missing || matches!(source.status(), Some(StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED));
        if is_changed { Self::Changed(key.to_owned()) } else { source.into() }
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

struct Observed {
    revision: Revision,
    bytes: u64,
    checksum: Option<String>,
    properties: Properties,
}

#[derive(Debug, Serialize, Deserialize)]
struct Object {
    key: String,
    version: Option<String>,
    bytes: u64,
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
        let bytes = object.bytes;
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

struct ChecksumReader<R> {
    contents: R,
    checksum: Box<dyn HttpChecksum>,
}

impl<R: io::Read> io::Read for ChecksumReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.contents.read(buffer)?;
        self.checksum.update(buffer.get(..count).unwrap_or_default());
        Ok(count)
    }
}

struct Member {
    object: Object,
    checksum: String,
    offset: u64,
}

impl Member {
    fn read(object: Object, contents: Option<io::Result<Entry<'_, impl io::Read>>>) -> Result<Self, BucketError> {
        let invalid = || BucketError::Entry(format!("object `{}`", object.key));
        let contents = contents.transpose()?.filter(|contents| is_file(contents, "object") && contents.size() == object.bytes).ok_or_else(invalid)?;
        let offset = contents.raw_file_position();
        let mut reader = ChecksumReader { contents, checksum: ChecksumAlgorithm::Crc64Nvme.into_impl() };
        (digest(&mut reader)? == object.digest).ok_or_else(invalid)?;
        let checksum = String::from_utf8_lossy(reader.checksum.header_value().as_bytes()).into_owned();
        Ok(Self { object, checksum, offset })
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
            Ok(_) => Some(Err(BucketError::Entry("an entry that is neither metadata nor count".to_owned()))),
            Err(source) => Some(Err(source.into())),
        });
        let members = members.collect::<Result<BTreeMap<_, _>, _>>()?;
        let is_whole = count.transpose()? == Some(members.len()) && entries.next().transpose()?.is_none();
        is_whole.ok_or_else(|| BucketError::Entry("its object count".to_owned()))?;
        let fingerprint = members.values().try_fold(Sha256::new(), |hash, member| Ok::<_, BucketError>(hash.chain_update(serde_json::to_vec(&member.object)?)))?;
        Ok(Self { fingerprint: fingerprint.finalize().into(), members })
    }

    fn contents(&self) -> BucketArchive { BucketArchive { objects: self.members.len(), bytes: self.members.values().map(|member| member.object.bytes).fold(0, u64::saturating_add) } }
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
    pub fn is_versioned(&self) -> bool { self.objects.values().all(|listing| unique_version(listing.version.as_deref()).is_some()) }

    pub async fn capture(self, destination: File, concurrency: NonZero<usize>) -> Result<BucketCapture, BucketError> {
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
        let observed = self.read_object(bucket, &key, version.as_deref()).await?;
        let Observed { revision, bytes, properties, .. } = observed.filter(|observed| observed.revision.etag == etag).ok_or_else(changed)?;
        let file = blocking(|| Ok(tempfile::tempfile()?)).await?;
        let failed = self.failed("download the bucket object");
        let request = self.transfer_client().await?.download().bucket(bucket).key(&key).if_match(&etag).set_version_id(revision.version.clone()).set_checksum_mode(self.checksum_mode());
        let download = request.write_to_file(file.try_clone()?).map_err(&failed)?;
        let downloaded = download.join().await.map_err(|source| {
            let code = source.code().map(str::to_owned);
            BucketError::rejected(&key, code.as_deref(), failed(source))
        });
        let object = downloaded?.object_meta;
        let is_unmodified = object.last_modified().is_none_or(|time| revision.modified == Some((time.secs(), time.subsec_nanos())));
        (is_unmodified && self.is_revision(&revision, object.e_tag(), object.version_id())).ok_or_else(changed)?;
        blocking(move || {
            let mut contents = file;
            (bytes == contents.metadata()?.len()).ok_or_else(|| BucketError::Changed(key.clone()))?;
            let digest = digest(&mut contents)?;
            contents.rewind()?;
            Ok((Object { key, version: revision.version, bytes, digest, properties }, contents))
        })
        .await
    }

    async fn etags(&self, bucket: &str) -> Result<BTreeMap<String, String>, BucketError> {
        let objects = self.list_objects(bucket, "").map_err(BucketError::from);
        let inventory = objects.try_fold(BTreeMap::new(), async |mut etags, object| {
            let identified = object.key.zip(object.e_tag).filter(|(key, etag)| !key.is_empty() && !etag.is_empty() && etag != "*");
            let (key, etag) = identified.ok_or_else(|| ProviderError::incomplete(self.provider, bucket))?;
            etags.insert(key, etag).is_none().then_some(etags).ok_or_else(|| BucketError::Concurrent(bucket.to_owned()))
        });
        inventory.await
    }

    async fn read_object(&self, bucket: &str, key: &str, version: Option<&str>) -> Result<Option<Observed>, BucketError> {
        let Some(mut head) = self.head(bucket, key, version, self.capabilities.checksums.then_some(ChecksumMode::Enabled)).await? else { return Ok(None) };
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("{bucket}/{key}"));
        let tags = self.object_tags(bucket, key, &head).await?;
        let bytes = head.content_length.and_then(|bytes| u64::try_from(bytes).ok()).filter(|_| head.missing_meta.unwrap_or_default() == 0).ok_or_else(incomplete)?;
        let checksum = head.checksum_crc64_nvme.take().filter(|_| head.checksum_type == Some(ChecksumType::FullObject));
        let etag = head.e_tag.take().filter(|etag| !etag.is_empty() && etag != "*").ok_or_else(incomplete)?;
        let modified = head.last_modified.map(|time| (time.secs(), time.subsec_nanos()));
        let version = head.version_id.take();
        let retained_until = head.object_lock_retain_until_date.filter(|_| head.object_lock_event_hold != Some(ObjectLockEventHold::On));
        let holds = json!({
            "mode": head.object_lock_mode.as_ref().map(ObjectLockMode::as_str),
            "until": retained_until.map(|time| (time.secs(), time.subsec_nanos())),
            "legalHold": head.object_lock_legal_hold_status.as_ref().map(ObjectLockLegalHoldStatus::as_str),
            "eventHold": head.object_lock_event_hold.as_ref().map(ObjectLockEventHold::as_str),
            "eventHoldDays": head.object_lock_event_hold_duration_days,
            "eventHoldYears": head.object_lock_event_hold_duration_years,
        });
        let headers = Properties::of(head).map_err(ProviderError::sdk(self.provider, "read the headers of the bucket object"))?;
        let properties = Properties { tags, ..headers };
        let fingerprint = Sha256::digest(serde_json::to_vec(&(&properties, bytes, holds))?).into();
        Ok(Some(Observed { revision: Revision { etag, version, modified, properties: fingerprint }, bytes, checksum, properties }))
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
        etag == Some(revision.etag.as_str()) && (!self.capabilities.keeps_versions() || unique_version(version) == unique_version(revision.version.as_deref()))
    }

    fn object_read_error<E: ProvideErrorMetadata>(&self, key: &str, operation: &'static str, source: SdkError<E>) -> BucketError {
        let code = source.code().map(str::to_owned);
        BucketError::rejected(key, code.as_deref(), self.read_error(operation)(with_subject(key, source)))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::restoration::{BucketChanges, BucketRestore, RestoreConditions};
