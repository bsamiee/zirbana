use core::{fmt, iter, num::NonZero};
use std::{fs::File, sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use object_store::{Attribute, Attributes, Error, GetOptions, GetResult, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, path::Path};
use tokio::io::AsyncReadExt;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use super::{Backend, CONCURRENT_PARTS, Creation, DELETE, DOWNLOAD, LIST, Object, ObjectVersion, READ, Removal, Store, UPLOAD, Upload, Versions, part_bytes, write_to};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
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
    pub fn objects(objects: Objects) -> Self { Self::new(objects) }
}

impl Objects {
    fn path(&self, key: &str, version: Option<&str>) -> Result<Path, ProviderError> {
        version.is_none().ok_or_else(|| self.provider.refuse(key, Refusal::Unsupported("its client selects no versions")))?;
        let path = Path::parse(key).map_err(ProviderError::sdk(self.provider, "address the archive"))?;
        (path.as_ref() == key).then_some(path).ok_or_else(|| self.provider.refuse(key, Refusal::Invalid("its key starts or ends with `/`")))
    }

    async fn head(&self, path: &Path) -> Result<Option<GetResult>, ProviderError> {
        present(self.client.get_opts(path, GetOptions::new().with_head(true)).await.map_err(ProviderError::sdk(self.provider, READ)))
    }

    async fn read_part(file: &mut fs_err::tokio::File, length: u64) -> Result<PutPayload, Error> {
        let mut contents = vec![0; usize::try_from(length).map_err(|source| Error::Generic { store: "local file", source: source.into() })?];
        file.read_exact(&mut contents).await.map_err(|source| Error::Generic { store: "local file", source: source.into() })?;
        Ok(contents.into())
    }

    async fn create_multipart(self, path: Path, file: fs_err::tokio::File, length: u64, attributes: Attributes, cancellation: CancellationToken) -> Result<Creation, ProviderError> {
        const MAX_PARTS: NonZero<u64> = NonZero::new(10_000).unwrap();
        let parts = stream::try_unfold((file, length, part_bytes(length, self.part_bytes, MAX_PARTS).get()), async |(mut reader, remaining, capacity)| match remaining.min(capacity) {
            0 => Ok::<_, Error>(None),
            size => Ok(Some((Self::read_part(&mut reader, size).await?, (reader, remaining - size, capacity)))),
        });
        let mut upload = self.client.put_multipart_opts(&path, attributes.into()).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let created = async {
            let sending = async {
                parts.map_ok(|contents| upload.put_part(contents)).try_buffer_unordered(CONCURRENT_PARTS.get()).try_collect::<()>().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                self.head(&path).await
            };
            let existing = cancellation.run_until_cancelled(sending).await.unwrap_or_else(|| Err(ProviderError::sdk(self.provider, UPLOAD)("its caller stopped waiting")))?;
            match existing {
                Some(_) => Ok(Creation::Exists),
                None => upload.complete().await.map(|_| Creation::Stored { version: None }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).unconfirmed()),
            }
        }
        .await;
        match created {
            Ok(Creation::Stored { .. }) => created,
            Ok(Creation::Exists) => upload.abort().await.map(|()| Creation::Exists).map_err(ProviderError::sdk(self.provider, "abort the unfinished archive upload")),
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

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        (versions == Versions::Current).ok_or_else(|| self.provider.refuse(prefix, Refusal::Unsupported("its client cannot list past archive versions")))?;
        let folder = prefix.strip_suffix('/').map(|folder| self.path(folder, None)).transpose()?;
        self.client
            .list(folder.as_ref())
            .map_err(ProviderError::sdk(self.provider, LIST))
            .and_then(async |object| {
                let received = Timestamp::try_from(SystemTime::from(object.last_modified)).map_err(ProviderError::sdk(self.provider, "read the archive's modification time"))?;
                Ok(ObjectVersion { key: String::from(object.location), version: None, received })
            })
            .try_collect()
            .await
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        let object = self.head(&self.path(key, version)?).await?;
        Ok(object.map(|GetResult { meta, attributes, .. }| {
            let metadata = attributes.iter().filter_map(|(attribute, value)| match attribute {
                Attribute::Metadata(name) => Some((name.to_string(), value.as_ref().to_owned())),
                _ => None,
            });
            Object { version: None, bytes: meta.size, metadata: metadata.collect(), hold: None }
        }))
    }

    async fn create(&self, key: &str, Upload { file, content_type, metadata, .. }: Upload<'_>, uploads: &TaskTracker) -> Result<Creation, ProviderError> {
        let path = self.path(key, None)?;
        let mut contents = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let length = contents.metadata().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?.len();
        let names = metadata.into_iter().map(|(name, value)| (Attribute::Metadata(name.into()), value));
        let attributes = iter::once((Attribute::ContentType, content_type.to_owned())).chain(names).collect::<Attributes>();
        match length.div_ceil(self.part_bytes.get()) {
            0 | 1 => {
                let options = PutOptions { mode: PutMode::Create, attributes, ..PutOptions::default() };
                let payload = Self::read_part(&mut contents, length).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                let answer = self.client.put_opts(&path, payload, options).await;
                answer.map(|_| Creation::Stored { version: None }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).mutation())
            }
            _ => match self.head(&path).await? {
                Some(_) => Ok(Creation::Exists),
                None => {
                    let cancellation = CancellationToken::new();
                    let _caller = cancellation.clone().drop_guard();
                    let uploading = uploads.spawn(self.clone().create_multipart(path, contents, length, attributes, cancellation));
                    uploading.await.unwrap_or_else(|stopped| Err(ProviderError::sdk(self.provider, UPLOAD)(stopped).unconfirmed()))
                }
            },
        }
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        let path = self.path(key, version)?;
        let Some(object) = self.head(&path).await? else { return Ok(false) };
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
        write_to(file, parts.buffered(CONCURRENT_PARTS.get()), self.provider).await.map(|()| true)
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<Removal, ProviderError> {
        present(self.client.delete(&self.path(key, version)?).await.map_err(|source| ProviderError::sdk(self.provider, DELETE)(source).mutation())).map(|_| Removal::Deleted)
    }
}
