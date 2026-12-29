use core::{fmt, iter, num::NonZero};
use std::{fs::File, sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use object_store::{Attribute, Attributes, Error, GetOptions, GetResult, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, path::Path};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};
use zirbana_object_storage::transfers::Uploaded;

use super::{Backend, Object, Store, Upload};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_PARTS: usize = 4;
pub(super) const UPLOAD: &str = "upload the archive";
pub(super) const DELETE: &str = "delete the archive";

// --- [TYPES] ---------------------------------------------------------------------------

pub struct Objects {
    pub client: Arc<dyn ObjectStore>,
    pub provider: Provider,
    pub part_bytes: NonZero<u64> = const { NonZero::new(16 << 20).unwrap() },
}

impl fmt::Debug for Objects {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Objects").field("provider", &self.provider).finish_non_exhaustive() }
}

impl Store {
    #[must_use]
    pub fn objects(objects: Objects) -> Self { Self(Arc::new(objects)) }
}

impl Objects {
    pub(super) fn path(&self, key: &str) -> Result<Path, ProviderError> {
        let path = Path::parse(key).map_err(ProviderError::sdk(self.provider, "address the archive"))?;
        (path.as_ref() == key).then_some(path).ok_or_else(|| self.provider.refuse(key, Refusal::Invalid("its key starts or ends with `/`")))
    }

    async fn head(&self, path: &Path, version: Option<&str>) -> Result<Option<GetResult>, ProviderError> {
        let options = GetOptions::new().with_head(true).with_version(version);
        let answer = present(self.client.get_opts(path, options).await.map_err(ProviderError::sdk(self.provider, "read the archive's metadata")))?;
        match answer {
            Some(object) if version.is_some() && object.meta.version.as_deref() != version => Err(ProviderError::incomplete(self.provider, path)),
            answer => Ok(answer),
        }
    }

    async fn read_part(file: &mut fs_err::tokio::File, length: u64) -> Result<PutPayload, Error> {
        let mut contents = vec![0; usize::try_from(length).map_err(|source| Error::Generic { store: "local file", source: source.into() })?];
        file.read_exact(&mut contents).await.map_err(|source| Error::Generic { store: "local file", source: source.into() })?;
        Ok(contents.into())
    }

    async fn create_multipart(&self, path: &Path, file: fs_err::tokio::File, length: u64, attributes: Attributes) -> Result<Uploaded, ProviderError> {
        const MAX_PARTS: u64 = 10_000;
        let part_bytes = length.div_ceil(MAX_PARTS).max(self.part_bytes.get());
        let parts = stream::try_unfold((file, length, part_bytes), async |(mut reader, remaining, capacity)| match remaining.min(capacity) {
            0 => Ok::<_, Error>(None),
            size => Ok(Some((Self::read_part(&mut reader, size).await?, (reader, remaining - size, capacity)))),
        });
        let mut upload = self.client.put_multipart_opts(path, attributes.into()).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let created = async {
            parts.map_ok(|contents| upload.put_part(contents)).try_buffer_unordered(CONCURRENT_PARTS).try_collect::<()>().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
            match self.head(path, None).await? {
                Some(_) => Ok(Uploaded::Held),
                None => upload.complete().await.map(|stored| Uploaded::Stored { version: stored.version }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).unconfirmed()),
            }
        }
        .await;
        match created {
            Ok(Uploaded::Stored { .. }) => created,
            Ok(Uploaded::Held) => upload.abort().await.map(|()| Uploaded::Held).map_err(ProviderError::sdk(self.provider, "abort the unfinished archive upload")),
            Err(failure) => {
                drop(upload.abort().await);
                Err(failure)
            }
        }
    }
}

#[async_trait]
impl Backend for Objects {
    fn provider(&self) -> Provider { self.provider }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> {
        let folder = prefix.strip_suffix('/').map(|folder| self.path(folder)).transpose()?;
        self.client
            .list(folder.as_ref())
            .map_err(ProviderError::sdk(self.provider, "list the archives"))
            .and_then(async |object| {
                let received = Timestamp::try_from(SystemTime::from(object.last_modified)).map_err(ProviderError::sdk(self.provider, "read the archive's modification time"))?;
                Ok((String::from(object.location), received))
            })
            .try_collect()
            .await
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError> {
        Err(self.provider.refuse(prefix, Refusal::Unsupported("its client cannot list past archive versions")))
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        let object = self.head(&self.path(key)?, version).await?;
        Ok(object.map(|GetResult { meta, attributes, .. }| {
            let metadata = attributes.iter().filter_map(|(attribute, value)| match attribute {
                Attribute::Metadata(name) => Some((name.to_string(), value.as_ref().to_owned())),
                _ => None,
            });
            Object { version: meta.version, bytes: meta.size, metadata: metadata.collect(), hold: None }
        }))
    }

    async fn create(&self, key: &str, Upload { file, content_type, metadata, retain_until }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        self.require_unlocked(key, retain_until)?;
        let path = self.path(key)?;
        let mut contents = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let length = contents.metadata().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?.len();
        let names = metadata.iter().map(|(name, value)| (Attribute::Metadata((*name).to_owned().into()), value.clone()));
        let attributes = iter::once((Attribute::ContentType, content_type.to_owned())).chain(names).collect::<Attributes>();
        match length.div_ceil(self.part_bytes.get()) {
            0 | 1 => {
                let options = PutOptions { mode: PutMode::Create, attributes, ..PutOptions::default() };
                let payload = Self::read_part(&mut contents, length).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                match self.client.put_opts(&path, payload, options).await {
                    Err(Error::AlreadyExists { .. }) => Ok(Uploaded::Held),
                    answer => answer.map(|stored| Uploaded::Stored { version: stored.version }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).mutation()),
                }
            }
            _ => match self.head(&path, None).await? {
                Some(_) => Ok(Uploaded::Held),
                None => self.create_multipart(&path, contents, length, attributes).await,
            },
        }
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        const DOWNLOAD: &str = "download the archive";
        let (path, failed) = (self.path(key)?, ProviderError::sdk(self.provider, DOWNLOAD));
        let Some(object) = self.head(&path, version).await? else { return Ok(false) };
        let (bytes, part_bytes) = (object.meta.size, self.part_bytes.get());
        let options = GetOptions::new().with_version(object.meta.version).with_if_match(object.meta.e_tag);
        let parts = stream::iter(0..bytes.div_ceil(part_bytes)).map(async |index| {
            let start = index * part_bytes;
            let range = start..bytes.min(start.saturating_add(part_bytes));
            let unread = ProviderError::sdk(self.provider, DOWNLOAD);
            let part = self.client.get_opts(&path, options.clone().with_range(Some(range.clone()))).await.map_err(&unread)?;
            (part.meta.version == options.version && part.meta.size == bytes && part.range == range).ok_or_else(|| ProviderError::incomplete(self.provider, &path))?;
            part.bytes().await.map_err(unread)
        });
        let mut written = parts
            .buffered(CONCURRENT_PARTS)
            .try_fold(tokio::fs::File::from_std(file), async |mut target, contents| {
                target.write_all(&contents).await.map_err(&failed)?;
                Ok(target)
            })
            .await?;
        written.flush().await.map_err(failed)?;
        Ok(true)
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        match version {
            None => present(self.client.delete(&self.path(key)?).await.map_err(|source| ProviderError::sdk(self.provider, DELETE)(source).mutation())).map(drop),
            Some(_) => Err(self.provider.refuse(key, Refusal::Unsupported("its client cannot delete a selected version"))),
        }
    }
}
