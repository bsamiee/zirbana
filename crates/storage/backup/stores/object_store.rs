use core::{fmt, iter, num::NonZero};
use std::{fs::File, sync::Arc, time::SystemTime};

use async_trait::async_trait;
#[cfg(feature = "azure")]
use azure_core::{
    credentials::TokenCredential,
    http::{Body, Url},
};
#[cfg(feature = "azure")]
use azure_storage_blob::{
    BlobContainerClient, BlobServiceClient,
    models::{BlobClientDeleteOptions, BlobClientGetPropertiesOptions, BlobClientGetPropertiesResultHeaders, BlobClientUploadOptions, BlobContainerClientListBlobsOptions, ListBlobsIncludeItem},
    stream::tokio::FileStream,
};
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
#[cfg(feature = "google")]
use google_cloud_storage::client::{Storage, StorageControl};
use http::StatusCode;
use jiff::Timestamp;
use object_store::{Attribute, Attributes, Error, GetOptions, GetResult, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, path::Path};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};
use zirbana_object_storage::transfers::Uploaded;

#[cfg(any(feature = "azure", feature = "google"))]
use super::Hold;
use super::{ArchiveUpload, ObjectMetadata, Store};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_PARTS: usize = 4;
const PART_BYTES: u64 = 16 * 1024 * 1024;
const UPLOAD: &str = "upload the archive";
const DELETE: &str = "delete the archive";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Objects {
    store: Arc<dyn ObjectStore>,
    provider: Provider,
    client: Client,
}

impl fmt::Debug for Objects {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Objects").field("provider", &self.provider).finish_non_exhaustive() }
}

#[derive(Clone)]
enum Client {
    Generic,
    #[cfg(feature = "azure")]
    Azure(Arc<BlobContainerClient>),
    #[cfg(feature = "google")]
    Google {
        client: zirbana_accounts::google::Client,
        bucket: String,
    },
}

impl Objects {
    #[must_use]
    pub const fn new(store: Arc<dyn ObjectStore>, provider: Provider) -> Self { Self { store, provider, client: Client::Generic } }

    #[cfg(feature = "azure")]
    pub fn azure(store: Arc<dyn ObjectStore>, endpoint: &str, container: &str, credential: Arc<dyn TokenCredential>) -> Result<Self, ProviderError> {
        let provider = Provider::Azure;
        let endpoint = Url::parse(endpoint).map_err(ProviderError::sdk(provider, "address the archive container"))?;
        let blobs = BlobServiceClient::new(endpoint, Some(credential), None).map_err(ProviderError::sdk(provider, "open the archive container"))?;
        Ok(Self { store, provider, client: Client::Azure(Arc::new(blobs.blob_container_client(container))) })
    }

    #[cfg(feature = "google")]
    #[must_use]
    pub fn google(store: Arc<dyn ObjectStore>, bucket: &str, client: zirbana_accounts::google::Client) -> Self {
        Self { store, provider: Provider::Google, client: Client::Google { client, bucket: format!("projects/_/buckets/{bucket}") } }
    }

    fn path(&self, key: &str) -> Result<Path, ProviderError> {
        let path = Path::parse(key).map_err(ProviderError::sdk(self.provider, "address the archive"))?;
        (path.as_ref() == key).then_some(path).ok_or_else(|| self.provider.refuse(key, Refusal::Invalid("its key starts or ends with `/`")))
    }

    async fn head(&self, path: &Path, version: Option<&str>) -> Result<Option<GetResult>, ProviderError> {
        let options = GetOptions::new().with_head(true).with_version(version);
        let found = present(self.store.get_opts(path, options).await.map_err(ProviderError::sdk(self.provider, "read the archive's metadata")))?;
        match found {
            Some(object) if version.is_some() && object.meta.version.as_deref() != version => Err(ProviderError::incomplete(self.provider, path)),
            object => Ok(object),
        }
    }

    async fn read_part(file: &mut fs_err::tokio::File, length: u64) -> Result<PutPayload, Error> {
        let mut contents = vec![0; usize::try_from(length).map_err(|source| Error::Generic { store: "local file", source: source.into() })?];
        file.read_exact(&mut contents).await.map_err(|source| Error::Generic { store: "local file", source: source.into() })?;
        Ok(contents.into())
    }

    async fn put(&self, path: &Path, mut file: fs_err::tokio::File, attributes: Attributes) -> Result<Uploaded, ProviderError> {
        let length = file.metadata().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?.len();
        match length {
            ..=PART_BYTES => {
                let options = PutOptions { mode: PutMode::Create, attributes, ..PutOptions::default() };
                let contents = Self::read_part(&mut file, length).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                match self.store.put_opts(path, contents, options).await {
                    Err(Error::AlreadyExists { .. }) => Ok(Uploaded::Held),
                    answer => answer.map(|stored| Uploaded::Stored { version: stored.version }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).mutation()),
                }
            }
            _ if self.head(path, None).await?.is_some() => Ok(Uploaded::Held),
            _ => self.create_multipart(path, file, length, attributes).await,
        }
    }

    async fn create_multipart(&self, path: &Path, file: fs_err::tokio::File, length: u64, attributes: Attributes) -> Result<Uploaded, ProviderError> {
        const MAX_PARTS: u64 = 10_000;
        let part_bytes = length.div_ceil(MAX_PARTS).max(PART_BYTES);
        let parts = stream::try_unfold((file, length, part_bytes), async |(mut reader, remaining, capacity)| match remaining.min(capacity) {
            0 => Ok::<_, Error>(None),
            size => Ok(Some((Self::read_part(&mut reader, size).await?, (reader, remaining - size, capacity)))),
        });
        let mut upload = self.store.put_multipart_opts(path, attributes.into()).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let created = async {
            parts.map_ok(|contents| upload.put_part(contents)).try_buffer_unordered(CONCURRENT_PARTS).try_collect::<()>().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
            match self.head(path, None).await? {
                Some(_) => Ok(Uploaded::Held),
                None => upload.complete().await.map(|stored| Uploaded::Stored { version: stored.version }).map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).unconfirmed()),
            }
        }
        .await;
        let aborted = OptionFuture::from((!matches!(created, Ok(Uploaded::Stored { .. }))).then(|| upload.abort())).await.transpose();
        created.and_then(|outcome| aborted.map(|_| outcome).map_err(ProviderError::sdk(self.provider, "abort the unfinished archive upload")))
    }

    fn unsupported_retention(&self, key: &str) -> ProviderError { self.provider.refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")) }
}

#[async_trait]
impl Store for Objects {
    fn provider(&self) -> Provider { self.provider }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> {
        let directory = self.path(prefix.rsplit_once('/').map_or("", |(directory, _)| directory))?;
        self.store
            .list(Some(&directory))
            .map_err(ProviderError::sdk(self.provider, "list the archives"))
            .try_filter(|object| core::future::ready(object.location.as_ref().starts_with(prefix)))
            .and_then(async |object| {
                let received = Timestamp::try_from(SystemTime::from(object.last_modified)).map_err(ProviderError::sdk(self.provider, "read the archive's modification time"))?;
                Ok((String::from(object.location), received))
            })
            .try_collect()
            .await
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError> {
        match &self.client {
            Client::Generic => Err(self.provider.refuse(prefix, Refusal::Unsupported("its client cannot list past archive versions"))),
            #[cfg(feature = "azure")]
            Client::Azure(container) => {
                let options = BlobContainerClientListBlobsOptions { prefix: Some(prefix.to_owned()), include: Some(vec![ListBlobsIncludeItem::Versions]), ..Default::default() };
                let unread = ProviderError::sdk(self.provider, "list the archive versions");
                container
                    .list_blobs(Some(options))
                    .map_err(&unread)?
                    .map_err(unread)
                    .and_then(async |blob| Ok((blob.name.ok_or_else(|| ProviderError::incomplete(self.provider, prefix))?, blob.version_id)))
                    .try_collect()
                    .await
            }
            #[cfg(feature = "google")]
            Client::Google { client, bucket } => {
                let objects = client.open(StorageControl::builder()).await?.list_objects().set_parent(bucket).set_prefix(prefix).set_versions(true);
                zirbana_accounts::google::items(objects.by_item())
                    .map_ok(|object| (object.name, Some(object.generation.to_string())))
                    .map_err(ProviderError::sdk(self.provider, "list the archive generations"))
                    .try_collect()
                    .await
            }
        }
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<ObjectMetadata>, ProviderError> {
        let path = self.path(key)?;
        match &self.client {
            Client::Generic => Ok(self.head(&path, version).await?.map(|GetResult { meta, attributes, .. }| {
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
            })),
            #[cfg(feature = "azure")]
            Client::Azure(container) => {
                let options = BlobClientGetPropertiesOptions { version_id: version.map(str::to_owned), ..Default::default() };
                let unread = ProviderError::sdk(self.provider, "read the archive's metadata");
                let answer = container.blob_client(path.as_ref()).get_properties(Some(options)).await;
                present(answer.map_err(&unread))?
                    .map(|headers| {
                        let hold = match headers.legal_hold().map_err(&unread)? {
                            Some(true) => Some(Hold::Indefinite),
                            _ => headers.immutability_policy_expires_on().map_err(&unread)?.map(|date| Timestamp::from_nanosecond(date.unix_timestamp_nanos()).map_or(Hold::Indefinite, Hold::Until)),
                        };
                        Ok(ObjectMetadata {
                            version: headers.version_id().map_err(&unread)?,
                            bytes: headers.content_length().map_err(&unread)?.ok_or_else(|| ProviderError::incomplete(self.provider, key))?,
                            content_type: headers.content_type().map_err(&unread)?,
                            metadata: headers.metadata().map_err(unread)?,
                            hold,
                        })
                    })
                    .transpose()
            }
            #[cfg(feature = "google")]
            Client::Google { client, bucket } => {
                let request = client.open(StorageControl::builder()).await?.get_object().set_bucket(bucket).set_object(path.as_ref());
                let found = request.set_generation(version.map(generation).transpose()?.unwrap_or_default()).send().await;
                zirbana_accounts::google::optional(found, "read the archive's metadata")?
                    .map(|object| {
                        let retained = object.retention.and_then(|retention| retention.retain_until_time);
                        let until = object.retention_expire_time.into_iter().chain(retained).map(|date| Timestamp::new(date.seconds(), date.nanos()).map_or(Hold::Indefinite, Hold::Until));
                        let held = object.temporary_hold || object.event_based_hold == Some(true);
                        Ok(ObjectMetadata {
                            version: Some(object.generation.to_string()),
                            bytes: u64::try_from(object.size).map_err(ProviderError::sdk(self.provider, "read the archive's length"))?,
                            content_type: Some(object.content_type),
                            metadata: object.metadata,
                            hold: held.then_some(Hold::Indefinite).or_else(|| until.max()),
                        })
                    })
                    .transpose()
            }
        }
    }

    async fn create(&self, key: &str, ArchiveUpload { file, content_type, metadata, retain_until }: ArchiveUpload<'_>) -> Result<Uploaded, ProviderError> {
        retain_until.is_none().ok_or_else(|| self.unsupported_retention(key))?;
        let path = self.path(key)?;
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let fields = metadata.iter().map(|(name, value)| ((*name).to_owned(), value.clone()));
        let created = match &self.client {
            Client::Generic => {
                let named = fields.map(|(name, value)| (Attribute::Metadata(name.into()), value));
                let attributes = iter::once((Attribute::ContentType, content_type.to_owned())).chain(named).collect();
                self.put(&path, file, attributes).await
            }
            #[cfg(feature = "azure")]
            Client::Azure(container) => {
                let options = BlobClientUploadOptions { blob_content_type: Some(content_type.to_owned()), metadata: Some(fields.collect()), ..Default::default() };
                let body = FileStream::builder(file.into_parts().0).build().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                container
                    .blob_client(path.as_ref())
                    .upload(Body::from(body).into(), Some(options.if_not_exists()))
                    .await
                    .map(|stored| Uploaded::Stored { version: stored.version_id })
                    .map_err(|source| ProviderError::sdk(self.provider, UPLOAD)(source).mutation())
            }
            #[cfg(feature = "google")]
            Client::Google { client, bucket } => {
                let storage = client
                    .cache
                    .get("", async || Storage::builder().with_credentials(client.credentials()).build().await.map_err(ProviderError::sdk(self.provider, "open Google Cloud Storage")))
                    .await?;
                let upload = storage.write_object(bucket, path.as_ref(), file.into_parts().0).set_if_generation_match(0).set_content_type(content_type).set_metadata(fields);
                Box::pin(upload.send_unbuffered()).await.map(|stored| Uploaded::Stored { version: Some(stored.generation.to_string()) }).map_err(zirbana_accounts::google::write_error(UPLOAD))
            }
        };
        match created {
            Err(error) if error.status() == Some(StatusCode::PRECONDITION_FAILED) => Ok(Uploaded::Held),
            answer => answer,
        }
    }

    async fn retain_until(&self, key: &str, _: Option<&str>, _: Timestamp) -> Result<(), ProviderError> { Err(self.unsupported_retention(key)) }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        const DOWNLOAD: &str = "download the archive";
        let (path, unwritten) = (self.path(key)?, ProviderError::sdk(self.provider, DOWNLOAD));
        let Some(object) = self.head(&path, version).await? else { return Ok(false) };
        let bytes = object.meta.size;
        let options = GetOptions::new().with_version(object.meta.version).with_if_match(object.meta.e_tag);
        let mut written = tokio::fs::File::from_std(file);
        written.set_len(0).await.map_err(&unwritten)?;
        written.rewind().await.map_err(&unwritten)?;
        let parts = stream::iter(0..bytes.div_ceil(PART_BYTES)).map(async |index| {
            let start = index * PART_BYTES;
            let range = start..bytes.min(start.saturating_add(PART_BYTES));
            let read = ProviderError::sdk(self.provider, DOWNLOAD);
            let part = self.store.get_opts(&path, options.clone().with_range(Some(range.clone()))).await.map_err(&read)?;
            (part.meta.version == options.version && part.meta.size == bytes && part.range == range).ok_or_else(|| ProviderError::incomplete(self.provider, &path))?;
            part.bytes().await.map_err(read)
        });
        let mut filled = parts
            .buffered(CONCURRENT_PARTS)
            .try_fold(written, async |mut target, contents| {
                target.write_all(&contents).await.map_err(&unwritten)?;
                Ok(target)
            })
            .await?;
        filled.flush().await.map_err(unwritten)?;
        Ok(true)
    }

    async fn discard_unfinished(&self, _: &str, _: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), _: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        Ok(Vec::new())
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        let path = self.path(key)?;
        let deleted = match (&self.client, version) {
            (_, Some("")) => Err(self.provider.refuse(key, Refusal::Invalid("its version is empty"))),
            (_, None) => self.store.delete(&path).await.map_err(|source| ProviderError::sdk(self.provider, DELETE)(source).mutation()),
            (Client::Generic, Some(_)) => Err(self.provider.refuse(key, Refusal::Unsupported("its client cannot delete a selected version"))),
            #[cfg(feature = "azure")]
            (Client::Azure(container), Some(version)) => {
                let options = BlobClientDeleteOptions { version_id: Some(version.to_owned()), ..Default::default() };
                container.blob_client(path.as_ref()).delete(Some(options)).await.map(drop).map_err(|source| ProviderError::sdk(self.provider, DELETE)(source).mutation())
            }
            #[cfg(feature = "google")]
            (Client::Google { client, bucket }, Some(version)) => client
                .open(StorageControl::builder())
                .await?
                .delete_object()
                .set_bucket(bucket)
                .set_object(path.as_ref())
                .set_generation(generation(version)?)
                .send()
                .await
                .map_err(zirbana_accounts::google::write_error(DELETE)),
        };
        match present(deleted) {
            Err(error) if matches!(error.status(), Some(StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED)) => match self.find(key, version).await {
                Ok(Some(held)) if held.hold.is_some_and(|hold| hold.is_active(Timestamp::now())) => Err(self.provider.refuse(key, Refusal::State("a retention policy or hold keeps it"))),
                _ => Err(error),
            },
            answer => answer.map(drop),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "google")]
fn generation(version: &str) -> Result<i64, ProviderError> { version.parse::<NonZero<i64>>().map(NonZero::get).map_err(ProviderError::sdk(Provider::Google, "address the archive generation")) }
