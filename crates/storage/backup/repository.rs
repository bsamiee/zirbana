use core::cmp::Reverse;
use core::marker::PhantomData;
use core::num::NonZero;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek};
use std::path::Path;

use aws_lc_rs::digest::{Context, SHA256};
use aws_sdk_s3::primitives::DateTime;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::objects::ObjectVersion;
use zirbana_object_storage::transfers::Upload;

use crate::archives::{Archive, ArchiveFormat, DIGEST, Subject, timestamp};
use crate::errors::RepositoryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Repository<M> {
    storage: ObjectStorage,
    bucket: String,
    prefix: String,
    format: ArchiveFormat,
    metadata: PhantomData<fn() -> M>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<M> Repository<M> {
    #[must_use]
    pub const fn new(storage: ObjectStorage, bucket: String, prefix: String, format: ArchiveFormat) -> Self { Self { storage, bucket, prefix, format, metadata: PhantomData } }

    #[must_use]
    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{}{id}", self.prefix, subject.path()) }

    pub async fn list(&self, subject: Option<&Subject>) -> Result<Vec<Archive>, RepositoryError> {
        let prefix = subject.map_or_else(|| self.prefix.clone(), |subject| format!("{}{}", self.prefix, subject.path()));
        let mut archives = self
            .storage
            .list_objects(&self.bucket, &prefix)
            .await?
            .iter()
            .filter_map(|object| {
                let (source, id) = Subject::from_key(object.key()?.strip_prefix(&self.prefix)?)?;
                Some(Archive::new(&source, id, object.last_modified(), object.size()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        archives.sort_unstable_by(|left, right| (&left.subject, left.id, right.stored).cmp(&(&right.subject, right.id, left.stored)));
        archives.dedup_by(|left, right| left.subject == right.subject && left.id == right.id);
        archives.sort_unstable_by_key(|archive| Reverse((archive.stored, archive.id)));
        Ok(archives)
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool) -> Result<(), RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.path());
        let abandoned = self.storage.abort_uploads(&self.bucket, &prefix, |upload| {
            let source = upload.key().and_then(|key| key.strip_prefix(&self.prefix)).and_then(Subject::from_key);
            source.zip(upload.initiated().and_then(timestamp)).is_some_and(|((source, id), started)| source == *subject && select(id, started))
        });
        Ok(abandoned.await?)
    }
}

impl<M: Serialize + DeserializeOwned + PartialEq> Repository<M> {
    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> {
        let found = self.read(subject, id).await?;
        found.map(|(archive, contents, _)| contents.map(|_| archive).ok_or_else(|| missing(subject, id))).transpose()
    }

    pub async fn save(&self, subject: &Subject, id: Uuid, metadata: &M, file: &Path, retain_until: Option<Timestamp>) -> Result<Archive, RepositoryError> {
        let key = self.key(subject, id);
        let archived = fs_err::File::open(file)?.into_parts().0;
        let bytes = archived.metadata()?.len();
        let digest = digest(archived).await?;
        let mut json = serde_json::Serializer::new(Vec::new());
        serde_path_to_error::serialize(metadata, &mut json).map_err(|source| RepositoryError::Metadata { key: key.clone(), source })?;
        let fields = [(self.format.metadata_name, String::from_utf8_lossy(&json.into_inner()).into_owned()), (DIGEST, digest.clone())];
        let upload = Upload { content_type: self.format.content_type, metadata: &fields, create_only: true, retain_until: retain_until.map(instant) };
        let uploaded = self.storage.upload(&self.bucket, &key, file, upload).await;
        match (self.read(subject, id).await, uploaded) {
            (Ok(Some((archive, Some((held, stored)), _))), _) if archive.bytes == bytes && held == *metadata && stored == digest => Ok(archive),
            (Ok(Some(_)), _) => Err(RepositoryError::Conflict { subject: subject.clone(), id }),
            (Ok(None), Ok(())) => Err(missing(subject, id)),
            (Ok(None), Err(refused)) => Err(refused.into()),
            (Err(_), Err(refused)) => Err(refused.unconfirmed().into()),
            (Err(error), Ok(())) => Err(error),
        }
    }

    pub async fn open(&self, subject: &Subject, id: Uuid, file: File) -> Result<M, RepositoryError> {
        let key = self.key(subject, id);
        let written = file.try_clone()?;
        let object = self.storage.download(&self.bucket, &key, file).await?.ok_or_else(|| missing(subject, id))?;
        let (metadata, stored) = self.format.decode(&key, object.content_type.as_deref(), Some(&object.metadata))?.ok_or_else(|| missing(subject, id))?;
        (digest(written).await? == stored).then_some(metadata).ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id })
    }

    pub async fn retain(&self, subject: &Subject, keep: NonZero<usize>, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let archives = self.list(Some(subject)).await?;
        let complete = stream::iter(archives)
            .map(async |Archive { id, .. }| {
                let found = self.read(subject, id).await?;
                Ok::<_, RepositoryError>(found.and_then(|(_, contents, version)| contents.map(|_| ObjectVersion { key: self.key(subject, id), version })))
            })
            .buffered(concurrency.get())
            .try_collect::<Vec<_>>()
            .await?;
        let expired = complete.into_iter().flatten().skip(keep.get()).collect::<Vec<_>>();
        self.storage.delete_objects(&self.bucket, &expired, concurrency).await.into_iter().next().map_or(Ok(()), |failure| Err(failure.into()))
    }

    async fn read(&self, subject: &Subject, id: Uuid) -> Result<Option<(Archive, Option<(M, String)>, Option<String>)>, RepositoryError> {
        let key = self.key(subject, id);
        let Some(object) = self.storage.head_object(&self.bucket, &key).await? else { return Ok(None) };
        let contents = self.format.decode(&key, object.content_type(), object.metadata())?;
        Ok(Some((Archive::new(subject, id, object.last_modified(), object.content_length())?, contents, object.version_id)))
    }
}

fn missing(subject: &Subject, id: Uuid) -> RepositoryError { RepositoryError::Missing { subject: subject.clone(), id } }

fn instant(at: Timestamp) -> DateTime { DateTime::from_nanos(at.as_nanosecond()).unwrap_or_else(|_| DateTime::from_secs(at.as_second())) }

async fn digest(mut file: File) -> io::Result<String> {
    let hashed = spawn_blocking(move || {
        let mut hash = Context::new(&SHA256);
        file.rewind()?;
        let mut contents = BufReader::with_capacity(1024 * 1024, file);
        loop {
            let read = contents.fill_buf()?;
            if read.is_empty() {
                return Ok(hex::encode(hash.finish()));
            }
            hash.update(read);
            let count = read.len();
            contents.consume(count);
        }
    });
    hashed.await.map_err(io::Error::other)?
}
