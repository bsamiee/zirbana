use core::cmp::Reverse;
use core::marker::PhantomData;
use core::num::NonZero;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek};
use std::path::Path;
use std::sync::Arc;

use aws_lc_rs::digest::{Context, SHA256};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana_object_storage::objects::ObjectVersion;

use crate::archives::{Archive, ArchiveFormat, DIGEST, Subject};
use crate::errors::RepositoryError;
use crate::stores::{Contents, Object, Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Repository<M> {
    store: Arc<dyn Store>,
    prefix: String,
    format: ArchiveFormat,
    metadata: PhantomData<fn() -> M>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<M> Repository<M> {
    #[must_use]
    pub const fn new(store: Arc<dyn Store>, prefix: String, format: ArchiveFormat) -> Self { Self { store, prefix, format, metadata: PhantomData } }

    #[must_use]
    pub fn key(&self, subject: &Subject, id: Uuid) -> String { format!("{}{}{id}", self.prefix, subject.path()) }

    pub async fn list(&self, subject: Option<&Subject>) -> Result<Vec<Archive>, RepositoryError> {
        let prefix = subject.map_or_else(|| self.prefix.clone(), |subject| format!("{}{}", self.prefix, subject.path()));
        let listed = self.store.list(&prefix).await?;
        let mut archives = listed.iter().filter_map(|object| self.source(&object.key).map(|(source, id)| Archive::new(source, id, object))).collect::<Vec<_>>();
        archives.sort_unstable_by_key(|archive| Reverse((archive.stored, archive.id)));
        Ok(archives)
    }

    pub async fn discard_unfinished(&self, subject: &Subject, select: impl Fn(Uuid, Timestamp) -> bool + Sync) -> Result<(), RepositoryError> {
        let prefix = format!("{}{}", self.prefix, subject.path());
        let is_selected = |key: &str, started| self.source(key).is_some_and(|(source, id)| source == *subject && select(id, started));
        Ok(self.store.discard_unfinished(&prefix, &is_selected).await?)
    }

    fn source(&self, key: &str) -> Option<(Subject, Uuid)> { key.strip_prefix(&self.prefix).and_then(Subject::from_key) }
}

impl<M: Serialize + DeserializeOwned + PartialEq> Repository<M> {
    pub async fn find(&self, subject: &Subject, id: Uuid) -> Result<Option<Archive>, RepositoryError> {
        let found = self.read(subject, id).await?;
        found.map(|(object, contents)| contents.map(|_| Archive::new(subject.clone(), id, &object)).ok_or_else(|| missing(subject, id))).transpose()
    }

    pub async fn save(&self, subject: &Subject, id: Uuid, metadata: &M, file: &Path, retain_until: Option<Timestamp>) -> Result<Archive, RepositoryError> {
        let key = self.key(subject, id);
        let archived = fs_err::File::open(file)?.into_parts().0;
        let bytes = archived.metadata()?.len();
        let digest = digest(archived).await?;
        let mut json = serde_json::Serializer::new(Vec::new());
        serde_path_to_error::serialize(metadata, &mut json).map_err(|source| RepositoryError::Metadata { key: key.clone(), source })?;
        let fields = [(self.format.metadata_name, String::from_utf8_lossy(&json.into_inner()).into_owned()), (DIGEST, digest.clone())];
        let uploaded = self.store.create(&key, Contents { file, content_type: self.format.content_type, metadata: &fields, retain_until }).await;
        match (self.read(subject, id).await, uploaded) {
            (Ok(Some((object, Some((held, stored))))), _) if object.bytes == bytes && held == *metadata && stored == digest => {
                let archive = Archive::new(subject.clone(), id, &object);
                let version = ObjectVersion { key: object.key, version: object.version };
                OptionFuture::from(retain_until.map(|until| self.store.retain_until(&version, until))).await.transpose()?;
                Ok(archive)
            }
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
        let object = self.store.download(&key, file).await?.ok_or_else(|| missing(subject, id))?;
        let (metadata, stored) = self.format.decode(&key, &object)?.ok_or_else(|| missing(subject, id))?;
        (digest(written).await? == stored).then_some(metadata).ok_or_else(|| RepositoryError::Conflict { subject: subject.clone(), id })
    }

    pub async fn retain(&self, subject: &Subject, keep: NonZero<usize>, concurrency: NonZero<usize>) -> Result<(), RepositoryError> {
        let archives = self.list(Some(subject)).await?;
        let complete = stream::iter(archives)
            .map(async |Archive { id, .. }| {
                let found = self.read(subject, id).await?;
                Ok::<_, RepositoryError>(found.and_then(|(Object { key, version, .. }, contents)| contents.map(|_| ObjectVersion { key, version })))
            })
            .buffered(concurrency.get())
            .try_collect::<Vec<_>>()
            .await?;
        let expired = complete.into_iter().flatten().skip(keep.get()).collect::<Vec<_>>();
        Ok(self.store.remove(&expired, concurrency).await?)
    }

    async fn read(&self, subject: &Subject, id: Uuid) -> Result<Option<(Object, Option<(M, String)>)>, RepositoryError> {
        let key = self.key(subject, id);
        let Some((object, description)) = self.store.find(&key).await? else { return Ok(None) };
        let contents = self.format.decode(&key, &description)?;
        Ok(Some((object, contents)))
    }
}

fn missing(subject: &Subject, id: Uuid) -> RepositoryError { RepositoryError::Missing { subject: subject.clone(), id } }

async fn digest(mut file: File) -> io::Result<String> {
    let hashed = spawn_blocking(move || {
        let mut hash = Context::new(&SHA256);
        file.rewind()?;
        let mut contents = BufReader::with_capacity(1024 * 1024, file);
        while let read @ [_, ..] = contents.fill_buf()? {
            hash.update(read);
            let count = read.len();
            contents.consume(count);
        }
        Ok(hex::encode(hash.finish()))
    });
    hashed.await.map_err(io::Error::other)?
}
