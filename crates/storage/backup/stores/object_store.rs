use core::{iter, num::NonZero};
use std::{fs::File, sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use jiff::Timestamp;
use object_store::{Attribute, Attributes, Error, GetOptions, GetResult, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, path::Path};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};
use zirbana_object_storage::transfers::Uploaded;

use super::{ArchiveUpload, ObjectMetadata, Store};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_PARTS: usize = 4;
const PART_BYTES: u64 = 16 * 1024 * 1024;
const UPLOAD: &str = "upload the archive";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Objects {
    pub store: Arc<dyn ObjectStore>,
    pub provider: Provider,
}

impl Objects {
    fn path(&self, key: &str) -> Result<Path, ProviderError> {
        let path = Path::parse(key).map_err(ProviderError::sdk(self.provider, "address the archive"))?;
        (path.as_ref() == key).then_some(path).ok_or_else(|| self.provider.refuse(key, Refusal::Invalid("its key starts or ends with `/`")))
    }

    async fn head(&self, path: &Path) -> Result<Option<GetResult>, ProviderError> {
        present(self.store.get_opts(path, GetOptions::new().with_head(true)).await.map_err(ProviderError::sdk(self.provider, "read the archive's metadata")))
    }

    async fn create_multipart(&self, path: &Path, file: &std::path::Path, length: u64, attributes: Attributes) -> Result<Uploaded, ProviderError> {
        const MAX_PARTS: u64 = 10_000;
        let capacity = usize::try_from(length.div_ceil(MAX_PARTS).max(PART_BYTES)).map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let parts = stream::try_unfold((file, capacity), next_part);
        let mut upload = self.store.put_multipart_opts(path, attributes.into()).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let created = async {
            parts.map_ok(|contents| upload.put_part(contents)).try_buffer_unordered(CONCURRENT_PARTS).try_collect::<()>().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
            match self.head(path).await? {
                Some(_) => Ok(Uploaded::Held),
                None => upload.complete().await.map(|stored| Uploaded::Stored { version: stored.version }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).unconfirmed()),
            }
        }
        .await;
        OptionFuture::from((!matches!(created, Ok(Uploaded::Stored { .. }))).then(|| upload.abort())).await;
        created
    }

    fn unsupported_retention(&self, key: &str) -> ProviderError { self.provider.refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")) }
}

#[async_trait]
impl Store for Objects {
    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> {
        let directory = self.path(prefix.rsplit_once('/').map_or("", |(directory, _)| directory))?;
        self.store
            .list(Some(&directory))
            .map_err(ProviderError::sdk(self.provider, "list the archives"))
            .try_filter_map(async |object| {
                Ok(object.location.as_ref().starts_with(prefix).then(|| (String::from(object.location), Timestamp::try_from(SystemTime::from(object.last_modified)).unwrap_or(Timestamp::MAX))))
            })
            .try_collect()
            .await
    }

    async fn find(&self, key: &str) -> Result<Option<ObjectMetadata>, ProviderError> {
        Ok(self.head(&self.path(key)?).await?.map(|GetResult { meta, attributes, .. }| {
            let metadata = attributes.iter().filter_map(|(attribute, value)| match attribute {
                Attribute::Metadata(name) => Some((name.to_string(), value.as_ref().to_owned())),
                _ => None,
            });
            ObjectMetadata {
                version: meta.version,
                bytes: meta.size,
                content_type: attributes.get(&Attribute::ContentType).map(|value| value.as_ref().to_owned()),
                metadata: metadata.collect(),
                hold: None,
            }
        }))
    }

    async fn create(&self, key: &str, ArchiveUpload { file, content_type, metadata, retain_until }: ArchiveUpload<'_>) -> Result<Uploaded, ProviderError> {
        retain_until.is_none().ok_or_else(|| self.unsupported_retention(key))?;
        let path = self.path(key)?;
        let length = fs_err::tokio::metadata(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?.len();
        let named = metadata.iter().map(|(name, value)| (Attribute::Metadata((*name).to_owned().into()), value.clone()));
        let attributes = iter::once((Attribute::ContentType, content_type.to_owned())).chain(named).collect::<Attributes>();
        match length {
            ..=PART_BYTES => {
                let contents = fs_err::tokio::read(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                match self.store.put_opts(&path, contents.into(), PutOptions { mode: PutMode::Create, attributes, ..PutOptions::default() }).await {
                    Err(Error::AlreadyExists { .. }) => Ok(Uploaded::Held),
                    answer => answer.map(|stored| Uploaded::Stored { version: stored.version }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).mutation()),
                }
            }
            _ if self.head(&path).await?.is_some() => Ok(Uploaded::Held),
            _ => self.create_multipart(&path, file, length, attributes).await,
        }
    }

    async fn retain_until(&self, key: &str, _: Option<&str>, _: Timestamp) -> Result<(), ProviderError> { Err(self.unsupported_retention(key)) }

    async fn download(&self, key: &str, _: u64, file: File) -> Result<bool, ProviderError> {
        const DOWNLOAD: &str = "download the archive";
        let (path, unwritten) = (self.path(key)?, ProviderError::sdk(self.provider, DOWNLOAD));
        let Some(object) = self.head(&path).await? else { return Ok(false) };
        let bytes = object.meta.size;
        let mut written = tokio::fs::File::from_std(file);
        written.set_len(0).await.map_err(&unwritten)?;
        written.rewind().await.map_err(&unwritten)?;
        let parts = stream::iter(0..bytes.div_ceil(PART_BYTES)).map(async |index| self.store.get_range(&path, index * PART_BYTES..bytes.min((index + 1) * PART_BYTES)).await);
        let filled = parts.buffered(CONCURRENT_PARTS).map_err(ProviderError::sdk(self.provider, DOWNLOAD)).try_fold(written, async |mut target, contents| {
            target.write_all(&contents).await.map_err(&unwritten)?;
            Ok(target)
        });
        let filled = present(filled.await)?;
        OptionFuture::from(filled.map(async |mut target| target.flush().await)).await.transpose().map_err(&unwritten).map(|flushed| flushed.is_some())
    }

    async fn discard_unfinished(&self, _: &str, _: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), _: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        Ok(Vec::new())
    }

    async fn remove(&self, key: &str, _: Option<&str>) -> Result<(), ProviderError> {
        const HELD: [&str; 4] = ["cannot be deleted", "immutable due to", "RetentionPolicyNotMet", "ObjectUnderActiveHold"];
        match self.store.delete(&self.path(key)?).await {
            Ok(()) | Err(Error::NotFound { .. }) => Ok(()),
            Err(source) if HELD.iter().any(|stated| source.to_string().contains(stated)) => Err(self.provider.refuse(key, Refusal::State("a retention policy or hold keeps it"))),
            Err(source) => Err(ProviderError::sdk(self.provider, "delete the archive")(source).mutation()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn next_part((mut file, capacity): (fs_err::tokio::File, usize)) -> Result<Option<(PutPayload, (fs_err::tokio::File, usize))>, Error> {
    let mut contents = Vec::with_capacity(capacity);
    let read = (&mut file).take(capacity as u64).read_to_end(&mut contents).await.map_err(|source| Error::Generic { store: "local file", source: source.into() })?;
    Ok((read > 0).then(|| (contents.into(), (file, capacity))))
}
