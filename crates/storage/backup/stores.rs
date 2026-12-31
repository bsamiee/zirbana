use core::{fmt::Debug, num::NonZero, pin::pin};
use std::{collections::HashMap, fs::File, path::Path, sync::Arc};

use async_trait::async_trait;
use futures::{Stream, TryStreamExt};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use zirbana_accounts::object_store::{Bucket, Service};
use zirbana_accounts::{Answer, Provider, ProviderError, Refusal};
use zirbana_object_storage::ObjectStorage;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "azure")]
mod azure;
mod folder;
#[cfg(feature = "google")]
mod google;
pub(super) mod objects;
mod s3;

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_PARTS: NonZero<usize> = NonZero::new(4).unwrap();
const DELETE: &str = "delete the archive";
const DOWNLOAD: &str = "download the archive";
const LIST: &str = "list the archives";
const READ: &str = "read the archive's metadata";
const UPLOAD: &str = "upload the archive";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Store(pub(crate) Arc<dyn Backend>);

impl Store {
    fn new(backend: impl Backend + 'static) -> Self { Self(Arc::new(backend)) }

    pub async fn open(bucket: &Bucket) -> Result<Self, ProviderError> {
        match &bucket.service {
            Service::S3 { config, .. } => Ok(Self::s3(ObjectStorage::open(bucket.provider, config), bucket.name.clone())),
            #[cfg(feature = "azure")]
            Service::Azure { client, .. } => Self::azure(&bucket.endpoint, &bucket.name, client.credential()),
            #[cfg(feature = "google")]
            Service::Google(client) => {
                let opening = crate::Storage::builder().with_credentials(client.credentials()).build();
                let storage = opening.await.map_err(ProviderError::sdk(Provider::Google, "open Google Cloud Storage"))?;
                Ok(Self::google(&bucket.name, storage, client.open(crate::StorageControl::builder()).await?))
            }
            _ => Err(bucket.provider.refuse(&bucket.name, Refusal::Unsupported("this program was built without the archive store of its supplier"))),
        }
    }
}

#[async_trait]
pub(crate) trait Backend: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError>;

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError>;

    async fn create(&self, key: &str, upload: Upload<'_>) -> Result<Option<String>, ProviderError>;

    async fn create_empty(&self, key: &str) -> Result<(), ProviderError> {
        let file = NamedTempFile::new().map_err(ProviderError::sdk(self.provider(), "stage an empty object"))?;
        let upload = Upload { file: file.path(), bytes: 0, content_type: "application/octet-stream", metadata: HashMap::new(), retain_until: None };
        match self.create(key, upload).await {
            Err(refusal) if is_occupied(&refusal) => Ok(()),
            answer => answer.map(drop),
        }
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError>;

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError>;

    async fn has_object_lock(&self) -> Result<bool, ProviderError> { Ok(false) }

    async fn retain_until(&self, key: &str, _: Option<&str>, _: Timestamp) -> Result<(), ProviderError> {
        Err(self.provider().refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")))
    }

    async fn finished(&self) {}

    async fn discard(&self, _: &str, _: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), _: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError> { Ok(Vec::new()) }
}

// --- [OBJECTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Versions {
    Current,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Hold {
    #[display("until {_0}")]
    Until(#[schemars(with = "String")] Timestamp),
    #[display("without an end")]
    Indefinite,
}

impl Hold {
    pub fn is_active(self, now: Timestamp) -> bool { self > Self::Until(now) }
}

#[derive(Debug)]
pub(crate) struct ObjectVersion {
    pub(crate) key: String,
    pub(crate) version: Option<String>,
    pub(crate) received: Timestamp,
}

impl ObjectVersion {
    fn new(provider: Provider, prefix: &str, key: Option<String>, version: Option<String>, received: Option<Timestamp>) -> Result<Self, ProviderError> {
        key.zip(received).map(|(key, received)| Self { key, version, received }).ok_or_else(|| ProviderError::incomplete(provider, prefix))
    }
}

#[derive(Debug)]
pub(crate) struct Object {
    pub(crate) version: Option<String>,
    pub(crate) bytes: u64,
    pub(crate) metadata: HashMap<String, String>,
    pub(crate) hold: Option<Hold>,
}

#[derive(Debug)]
pub(crate) struct Upload<'object> {
    pub(crate) file: &'object Path,
    pub(crate) bytes: u64,
    pub(crate) content_type: &'object str,
    pub(crate) metadata: HashMap<String, String>,
    pub(crate) retain_until: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn occupied(provider: Provider) -> ProviderError { Answer { status: Some(StatusCode::PRECONDITION_FAILED), .. }.error(provider, UPLOAD, "its key holds an object already") }

pub(crate) fn is_occupied(refusal: &ProviderError) -> bool { matches!(refusal.status(), Some(StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED)) }

fn part_bytes(length: u64, least: NonZero<u64>, most_parts: NonZero<u64>) -> NonZero<u64> { NonZero::new(length.div_ceil(most_parts.get())).map_or(least, |bytes| bytes.max(least)) }

async fn write_to<Chunk: AsRef<[u8]>>(file: File, contents: impl Stream<Item = Result<Chunk, ProviderError>>, provider: Provider) -> Result<(), ProviderError> {
    let failed = ProviderError::sdk(provider, DOWNLOAD);
    let mut contents = pin!(contents);
    let mut file = tokio::fs::File::from_std(file);
    while let Some(chunk) = contents.try_next().await? {
        file.write_all(chunk.as_ref()).await.map_err(&failed)?;
    }
    file.flush().await.map_err(failed)
}
