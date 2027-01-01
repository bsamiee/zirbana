use core::{fmt, iter, num::NonZero};
use std::{fs::File, sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use jiff::Timestamp;
use object_store::{Attribute, Attributes, Error, GetOptions, GetResult, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, path::Path};
use tokio::io::AsyncReadExt;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use super::{Backend, CONCURRENT_PARTS, DELETE, DOWNLOAD, LIST, Object, ObjectVersion, READ, RECORD, Store, UPLOAD, Upload, Versions, occupied, part_bytes, write_to};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
struct Objects {
    client: Arc<dyn ObjectStore>,
    provider: Provider,
    part_bytes: NonZero<u64>,
    uploads: TaskTracker,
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

    async fn create_multipart(self, path: Path, file: fs_err::tokio::File, length: u64, attributes: Attributes, cancellation: CancellationToken) -> Result<(), ProviderError> {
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
            existing.is_none().ok_or_else(|| occupied(self.provider))?;
            upload.complete().await.map(drop).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).unconfirmed())
        }
        .await;
        if created.is_err() {
            drop(upload.abort().await);
        }
        created
    }
}

impl fmt::Debug for Objects {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Objects").field("provider", &self.provider).finish_non_exhaustive() }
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
            let record = attributes.get(&Attribute::Metadata(RECORD.into())).map(|record| record.as_ref().to_owned());
            Object { version: None, bytes: meta.size, record, hold: None }
        }))
    }

    async fn create(&self, key: &str, Upload { file, bytes, content_type, record, retain_until }: Upload<'_>) -> Result<Option<String>, ProviderError> {
        OptionFuture::from(retain_until.map(|until| self.retain_until(key, None, until))).await.transpose()?;
        let path = self.path(key, None)?;
        let mut contents = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let attributes = iter::once((Attribute::ContentType, content_type.to_owned())).chain(record.map(|record| (Attribute::Metadata(RECORD.into()), record))).collect::<Attributes>();
        match bytes.div_ceil(self.part_bytes.get()) {
            0 | 1 => {
                let options = PutOptions { mode: PutMode::Create, attributes, ..PutOptions::default() };
                let payload = Self::read_part(&mut contents, bytes).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                self.client.put_opts(&path, payload, options).await.map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).mutation())?;
            }
            _ => {
                self.head(&path).await?.is_none().ok_or_else(|| occupied(self.provider))?;
                let cancellation = CancellationToken::new();
                let _caller = cancellation.clone().drop_guard();
                let uploading = self.uploads.spawn(self.clone().create_multipart(path, contents, bytes, attributes, cancellation));
                uploading.await.unwrap_or_else(|stopped| Err(ProviderError::sdk(self.provider, UPLOAD)(stopped).unconfirmed()))?;
            }
        }
        Ok(None)
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        let path = self.path(key, version)?;
        let Some(object) = self.head(&path).await? else { return Ok(false) };
        let (bytes, part_bytes) = (object.meta.size, self.part_bytes.get());
        let parts = stream::iter(0..bytes.div_ceil(part_bytes)).map(async |part| self.client.get_range(&path, part * part_bytes..bytes.min((part + 1).saturating_mul(part_bytes))).await);
        write_to(file, parts.buffered(CONCURRENT_PARTS.get()).map_err(ProviderError::sdk(self.provider, DOWNLOAD)), self.provider).await
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let answer = self.client.delete(&self.path(key, version)?).await;
        present(answer.map_err(|source| ProviderError::about(key)(ProviderError::sdk(self.provider, DELETE)(source).mutation()))).map(drop)
    }

    async fn finished(&self) {
        self.uploads.close();
        self.uploads.wait().await;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Store {
    pub fn objects(client: Arc<dyn ObjectStore>, provider: Provider, part_bytes: Option<NonZero<u64>>) -> Self {
        const PART_BYTES: NonZero<u64> = NonZero::new(16 << 20).unwrap();
        Self::new(Objects { client, provider, part_bytes: part_bytes.unwrap_or(PART_BYTES), uploads: TaskTracker::new() })
    }
}
