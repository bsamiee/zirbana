use core::{fmt, iter};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Seek},
    path::Path,
};

use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{ChecksumMode, ChecksumType, ObjectIdentifier, ObjectLockEventHold, ObjectLockLegalHoldStatus, ObjectLockMode};
use base64::{Engine, prelude::BASE64_STANDARD};
use crc_fast::CrcAlgorithm;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Either;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, Entry, Header};
use zirbana_accounts::{ProviderError, Status, aws_sdk::read_error, http::parse};

use crate::capabilities::ObjectProperty;
use crate::objects::{Object, comparable, unique_version};
use crate::s3::ObjectStorage;
use crate::transfers::{ObjectMetadata, Properties};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "servers")]
mod rehearsal;
mod restoration;

// --- [VALUES] --------------------------------------------------------------------------

const OBJECT: &str = "object";

const DESCRIPTION: &str = "comment";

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
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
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
struct ArchivedObject {
    key: String,
    version: Option<String>,
    bytes: u64,
    checksum: String,
    properties: Properties,
}

// --- [SNAPSHOTS]

#[derive(Debug)]
pub struct BucketSnapshot {
    storage: ObjectStorage,
    bucket: String,
    objects: BTreeMap<String, ObjectIdentifier>,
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
    fn create(mut destination: File) -> io::Result<Self> {
        destination.rewind()?;
        destination.set_len(0)?;
        Ok(Self { archive: Builder::new(destination), contents: BucketArchive { objects: 0, bytes: 0 } })
    }

    fn write(mut self, object: &ArchivedObject, contents: File) -> io::Result<Self> {
        self.archive.append_pax_extensions([(DESCRIPTION, serde_json::to_vec(object)?.as_slice())])?;
        self.append(OBJECT, object.bytes, contents)?;
        Ok(Self { contents: BucketArchive { objects: self.contents.objects + 1, bytes: self.contents.bytes.saturating_add(object.bytes) }, ..self })
    }

    fn append(&mut self, name: &str, bytes: u64, contents: impl io::Read) -> io::Result<()> {
        let mut header = Header::new_gnu();
        header.set_size(bytes);
        header.set_mode(0o600);
        self.archive.append_data(&mut header, name, contents)
    }

    fn finish(mut self) -> io::Result<BucketArchive> {
        self.append(&end(self.contents.objects), 0, io::empty())?;
        self.archive.finish()?;
        Ok(self.contents)
    }
}

struct Member {
    object: ArchivedObject,
    offset: u64,
}

impl Member {
    fn read(mut entry: Entry<'_, impl io::Read>) -> Result<(String, Self), BucketError> {
        let records = entry.pax_extensions()?.into_iter().flatten().collect::<Result<Vec<_>, _>>()?;
        let description = records.iter().find(|record| record.key_bytes() == DESCRIPTION.as_bytes()).ok_or_else(|| BucketError::Entry("an object without a description".to_owned()))?;
        let object = parse::<ArchivedObject>(description.value_bytes())?;
        let (offset, bytes) = (entry.raw_file_position(), entry.size());
        (checksum(entry)? == object.checksum && bytes == object.bytes).ok_or_else(|| BucketError::Entry(format!("object `{}`", object.key)))?;
        Ok((object.key.clone(), Self { object, offset }))
    }
}

struct Index {
    fingerprint: [u8; 32],
    members: BTreeMap<String, Member>,
}

impl Index {
    fn read(path: &Path) -> Result<Self, BucketError> {
        let mut archive = Archive::new(io::BufReader::new(fs_err::File::open(path)?));
        let (mut entries, mut last) = (archive.entries()?, None);
        let members = iter::from_fn(|| match entries.next()? {
            Ok(entry) if *entry.path_bytes() != *OBJECT.as_bytes() => {
                last = Some(entry.path_bytes().into_owned());
                None
            }
            entry => Some(entry.map_err(BucketError::from).and_then(Member::read)),
        });
        let members = members.collect::<Result<BTreeMap<_, _>, _>>()?;
        let is_whole = last == Some(end(members.len()).into_bytes()) && entries.next().transpose()?.is_none();
        is_whole.ok_or_else(|| BucketError::Entry("its object count".to_owned()))?;
        let fingerprint = members.values().try_fold(Sha256::new(), |hash, member| Ok::<_, io::Error>(hash.chain_update(serde_json::to_vec(&member.object)?)))?;
        Ok(Self { fingerprint: fingerprint.finalize().into(), members })
    }

    fn contents(&self) -> BucketArchive { BucketArchive { objects: self.members.len(), bytes: self.members.values().map(|member| member.object.bytes).fold(0, u64::saturating_add) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn end(objects: usize) -> String { format!("end-of-{objects}-objects") }

fn checksum(contents: impl io::Read) -> io::Result<String> {
    let mut checksum = crc_fast::Digest::new(CrcAlgorithm::Crc64Nvme);
    io::copy(&mut io::BufReader::with_capacity(1 << 18, contents), &mut checksum)?;
    Ok(BASE64_STANDARD.encode(checksum.finalize().to_be_bytes()))
}

async fn blocking<T: Send + 'static, E: Into<BucketError> + Send + 'static>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, BucketError> {
    tokio::task::spawn_blocking(work).await.map_err(io::Error::from)?.map_err(Into::into)
}

// --- [CAPTURE]

impl BucketSnapshot {
    pub fn is_versioned(&self) -> bool { self.objects.values().all(|object| unique_version(object.version_id()).is_some()) }

    pub async fn capture(self, destination: File) -> Result<BucketCapture, BucketError> {
        let Self { storage, bucket, objects } = self;
        let writer = blocking(move || Writer::create(destination)).await?;
        let captured = stream::iter(objects.into_values()).map(async |listed| {
            let object = Object { version: listed.version_id(), ..storage.object(&bucket, listed.key()) };
            match object.capture(listed.e_tag()).await {
                Err(BucketError::Changed(key)) => Ok(Either::Right(key)),
                captured => captured.map(Either::Left),
            }
        });
        let written = captured.buffered(storage.limits.concurrency.get()).try_fold((writer, Vec::new()), async |(writer, mut changed), captured| match captured {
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
        let is_versioned = match self.versioning(bucket).await {
            Err(error) if matches!(error.status(), Status::Unsupported | Status::Forbidden) => false,
            versioning => versioning?.is_some() && self.capabilities.keeps_versions(),
        };
        let mut objects = self.visible_objects(bucket, is_versioned).await?;
        objects.retain(|key, _| !omits(key.as_bytes()));
        Ok(BucketSnapshot { storage: self.clone(), bucket: bucket.to_owned(), objects })
    }

    async fn visible_objects(&self, bucket: &str, is_versioned: bool) -> Result<BTreeMap<String, ObjectIdentifier>, BucketError> {
        let visible = self.list_entries(bucket, is_versioned).try_filter_map(async |(object, is_latest)| Ok(is_latest.then_some(object))).map_err(BucketError::from);
        let unique = visible
            .try_fold(BTreeMap::new(), async |mut objects, object| objects.insert(object.key.clone(), object).is_none().then_some(objects).ok_or_else(|| BucketError::Concurrent(bucket.to_owned())));
        unique.await
    }
}

impl Object<'_> {
    async fn capture(self, etag: Option<&str>) -> Result<(ArchivedObject, File), BucketError> {
        let (metadata, contents, checksum) = self.fetch(etag).await?;
        let (version, properties) = self.properties(metadata).await?;
        Ok((ArchivedObject { key: self.key.to_owned(), version, bytes: contents.metadata()?.len(), checksum, properties }, contents))
    }

    async fn fetch(self, etag: Option<&str>) -> Result<(ObjectMetadata, File, String), BucketError> {
        let file = blocking(tempfile::tempfile).await?;
        let written = self.download(file.try_clone()?).await.map_err(|source| self.rejected(source))?;
        let metadata = written.map(|written| written.object_meta).filter(|metadata| metadata.e_tag() == etag).ok_or_else(|| self.changed())?;
        let (contents, checksum) = blocking(move || {
            let mut contents = file;
            let checksum = checksum(&mut contents)?;
            contents.rewind().map(|()| (contents, checksum))
        })
        .await?;
        Ok((metadata, contents, checksum))
    }

    async fn properties(self, metadata: ObjectMetadata) -> Result<(Option<String>, Properties), BucketError> {
        let Self { storage, bucket, key, .. } = self;
        let (version, tag_count) = (self.identified(metadata.version_id.clone()), metadata.tag_count);
        let headers = Properties::of(metadata).map_err(ProviderError::sdk(storage.provider, "read the headers of the bucket object"))?;
        if !storage.capabilities.keeps(ObjectProperty::Tags) {
            return Ok((version, headers));
        }
        let answer = storage.s3.get_object_tagging().bucket(bucket).key(key).set_version_id(version.clone()).send().await;
        let tags = match answer.map_err(self.refusal(read_error(storage.provider))) {
            Ok(tagged) if tagged.version_id.is_some() && tagged.version_id != version => return Err(ProviderError::incomplete(storage.provider, self).into()),
            Ok(tagged) => Some(tagged.tag_set.into_iter().map(|tag| (tag.key, tag.value)).collect::<BTreeMap<_, _>>()),
            Err(source) if source.status() == Status::Unsupported && tag_count.unwrap_or_default() == 0 => None,
            Err(source) => return Err(self.rejected(source)),
        };
        let is_counted = tag_count.is_none_or(|count| usize::try_from(count) == Ok(tags.as_ref().map_or(0, BTreeMap::len)));
        is_counted.then_some((version, Properties { tags, ..headers })).ok_or_else(|| self.changed())
    }

    async fn observe_listed(self, etag: Option<&str>) -> Result<Observed, BucketError> {
        self.observe().await?.filter(|observed| Some(observed.revision.etag.as_str()) == etag).ok_or_else(|| self.changed())
    }

    async fn observe(self) -> Result<Option<Observed>, BucketError> {
        let Self { storage: ObjectStorage { provider, capabilities, .. }, .. } = self;
        let Some(head) = self.head_with(capabilities.checksums.then_some(ChecksumMode::Enabled)).await? else { return Ok(None) };
        let identified = comparable(head.e_tag.clone()).zip(head.content_length.and_then(|bytes| u64::try_from(bytes).ok()));
        let (etag, bytes) = identified.ok_or_else(|| ProviderError::incomplete(*provider, self))?;
        let instant = |time: DateTime| (time.secs(), time.subsec_nanos());
        let retained_until = head.object_lock_retain_until_date.filter(|_| head.object_lock_event_hold != Some(ObjectLockEventHold::On));
        let holds = json!([
            head.object_lock_mode.as_ref().map(ObjectLockMode::as_str),
            retained_until.map(instant),
            head.object_lock_legal_hold_status.as_ref().map(ObjectLockLegalHoldStatus::as_str),
            head.object_lock_event_hold.as_ref().map(ObjectLockEventHold::as_str),
            [head.object_lock_event_hold_duration_days, head.object_lock_event_hold_duration_years],
        ]);
        let checksum = head.checksum_crc64_nvme.clone().filter(|_| head.checksum_type == Some(ChecksumType::FullObject));
        let modified = head.last_modified.map(instant);
        let (version, properties) = self.properties(head.into()).await?;
        let fingerprint = Sha256::digest(json!([properties, bytes, holds]).to_string()).into();
        Ok(Some(Observed { revision: Revision { etag, version, modified, properties: fingerprint }, bytes, checksum, properties }))
    }

    fn changed(self) -> BucketError { BucketError::Changed(self.key.to_owned()) }

    fn rejected(self, source: ProviderError) -> BucketError {
        let is_changed = source.refusal().is_none() && matches!(source.status(), Status::Absent | Status::Conflict | Status::Changed);
        if is_changed { self.changed() } else { source.into() }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::restoration::{BucketChanges, BucketRestore, RestoreConditions};
