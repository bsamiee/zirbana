use core::cmp::Reverse;
use core::marker::PhantomData;
use core::num::NonZero;
use std::fs::File;
use std::path::Path;

use futures::{StreamExt, TryStreamExt, stream};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::objects::ObjectVersion;
use zirbana_object_storage::transfers::Upload;

use crate::archives::{Archive, ArchiveFormat, Subject};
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

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid) -> bool) -> Result<(), RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.path());
        Ok(self
            .storage
            .abort_uploads(&self.bucket, &prefix, |key| {
                let pending = key.strip_prefix(&self.prefix).and_then(Subject::from_key);
                pending.is_some_and(|(source, id)| source == *subject && select(id))
            })
            .await?)
    }
}

impl<M: Serialize + DeserializeOwned + PartialEq> Repository<M> {
    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> {
        let found = self.read(subject, id).await?;
        found.map(|(archive, metadata, _)| metadata.map(|_| archive).ok_or_else(|| missing(subject, id))).transpose()
    }

    pub async fn save(&self, subject: &Subject, id: Uuid, metadata: &M, file: &Path) -> Result<Archive, RepositoryError> {
        let key = self.key(subject, id);
        let bytes = fs_err::metadata(file)?.len();
        let mut json = serde_json::Serializer::new(Vec::new());
        serde_path_to_error::serialize(metadata, &mut json).map_err(|source| RepositoryError::Metadata { key: key.clone(), source })?;
        let fields = [(self.format.metadata_name, String::from_utf8_lossy(&json.into_inner()).into_owned())];
        let upload = Upload { content_type: self.format.content_type, metadata: &fields, create_only: true };
        let written = self.storage.upload(&self.bucket, &key, file, upload).await;
        let stored = self.read(subject, id).await.and_then(|found| {
            let (archive, held, _) = found.ok_or_else(|| missing(subject, id))?;
            (archive.bytes == bytes && held.as_ref() == Some(metadata)).then_some(archive).ok_or_else(|| missing(subject, id))
        });
        stored.map_err(|source| written.err().map_or(source, RepositoryError::from))
    }

    pub async fn open(&self, subject: &Subject, id: Uuid, file: File) -> Result<M, RepositoryError> {
        let key = self.key(subject, id);
        let object = self.storage.download(&self.bucket, &key, file).await?.ok_or_else(|| missing(subject, id))?;
        self.format.decode(&key, object.content_type.as_deref(), Some(&object.metadata))?.ok_or_else(|| missing(subject, id))
    }

    pub async fn retain(&self, subject: &Subject, keep: NonZero<usize>, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let archives = self.list(Some(subject)).await?;
        let complete = stream::iter(archives)
            .map(async |Archive { id, .. }| {
                let found = self.read(subject, id).await?;
                Ok::<_, RepositoryError>(found.and_then(|(_, metadata, version)| metadata.map(|_| ObjectVersion { key: self.key(subject, id), version })))
            })
            .buffered(concurrency.get())
            .try_collect::<Vec<_>>()
            .await?;
        let expired = complete.into_iter().flatten().skip(keep.get()).collect::<Vec<_>>();
        self.storage.delete_objects(&self.bucket, &expired, concurrency).await.into_iter().next().map_or(Ok(()), |failure| Err(failure.into()))
    }

    async fn read(&self, subject: &Subject, id: Uuid) -> Result<Option<(Archive, Option<M>, Option<String>)>, RepositoryError> {
        let key = self.key(subject, id);
        let Some(object) = self.storage.head_object(&self.bucket, &key).await? else { return Ok(None) };
        let metadata = self.format.decode(&key, object.content_type(), object.metadata())?;
        Ok(Some((Archive::new(subject, id, object.last_modified(), object.content_length())?, metadata, object.version_id)))
    }
}

fn missing(subject: &Subject, id: Uuid) -> RepositoryError { RepositoryError::Missing { subject: subject.clone(), id } }
