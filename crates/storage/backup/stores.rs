use core::fmt::Debug;
use std::{fs::File, path::Path, sync::Arc};

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::object_store::{Bucket, Service};
use zirbana_accounts::{Provider, ProviderError, Refusal, Status};
use zirbana_object_storage::{ObjectStorage, transfers::Uploaded};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "azure")]
mod azure;
mod folder;
#[cfg(feature = "google")]
mod google;
mod s3;
#[cfg(any(feature = "azure", feature = "google"))]
mod streams;

// --- [VALUES] --------------------------------------------------------------------------

const DELETE: &str = "delete the archive";
const DOWNLOAD: &str = "download the archive";
const LIST: &str = "list the archives";
const READ: &str = "read the archive's metadata";
const RECORD: &str = "archive";
const UPLOAD: &str = "upload the archive";

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Backend: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError>;
    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError>;
    async fn create(&self, key: &str, upload: Upload<'_>) -> Result<Uploaded, ProviderError>;
    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError>;
    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError>;

    async fn has_object_lock(&self) -> Result<bool, ProviderError> { Ok(false) }
    async fn retain_until(&self, key: &str, _: Option<&str>, _: Timestamp) -> Result<(), ProviderError> { Err(unlockable(self.provider(), key)) }

    async fn finished(&self) {}
    async fn discard(&self, _: &str, _: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync)) -> Result<Vec<ProviderError>, ProviderError> { Ok(Vec::new()) }
}

impl dyn Backend + '_ {
    pub(crate) async fn create_once(&self, key: &str, upload: Upload<'_>) -> Result<Uploaded, ProviderError> {
        if upload.retain_until.is_some() && !self.has_object_lock().await? {
            return Err(unlockable(self.provider(), key));
        }
        match self.create(key, upload).await {
            Err(refusal) if matches!(refusal.status(), Status::Conflict | Status::Changed) => Ok(Uploaded::PreconditionFailed),
            created => created,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store(pub(crate) Arc<dyn Backend>);

impl Store {
    pub fn new(backend: impl Backend + 'static) -> Self { Self(Arc::new(backend)) }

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
pub struct ObjectVersion {
    pub key: String,
    pub version: Option<String>,
    pub received: Timestamp,
}

impl ObjectVersion {
    fn new(provider: Provider, prefix: &str, key: Option<String>, version: Option<String>, received: Option<Timestamp>) -> Result<Self, ProviderError> {
        key.zip(received).map(|(key, received)| Self { key, version, received }).ok_or_else(|| ProviderError::incomplete(provider, prefix))
    }
}

#[derive(Debug)]
pub struct Object {
    pub version: Option<String>,
    pub bytes: u64,
    pub record: Option<String>,
    pub hold: Option<Hold>,
}

#[derive(Debug)]
pub struct Upload<'object> {
    pub file: &'object Path,
    pub content_type: &'object str = "application/octet-stream",
    pub record: Option<String> = None,
    pub retain_until: Option<Timestamp> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unlockable(provider: Provider, key: &str) -> ProviderError { provider.refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")) }
