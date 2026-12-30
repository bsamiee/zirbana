use core::fmt::{self, Debug};
use core::{num::NonZero, pin::pin};
use std::{collections::HashMap, fs::File, path::Path, sync::Arc};

use async_trait::async_trait;
use futures::{Stream, TryStreamExt, future::join};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio_util::task::TaskTracker;
use zirbana_accounts::{Provider, ProviderError};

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
pub struct Store {
    pub(crate) backend: Arc<dyn Backend>,
    pub(crate) uploads: TaskTracker,
}

impl Store {
    fn new(backend: impl Backend + 'static) -> Self { Self { backend: Arc::new(backend), uploads: TaskTracker::new() } }

    pub(crate) async fn finished(&self) {
        self.uploads.close();
        join(self.uploads.wait(), self.backend.finished()).await;
    }
}

#[async_trait]
pub(crate) trait Backend: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn object_lock(&self) -> Option<&dyn ObjectLock> { None }

    fn unfinished_uploads(&self) -> Option<&dyn UnfinishedUploads> { None }

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError>;

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError>;

    async fn create(&self, key: &str, upload: Upload<'_>, uploads: &TaskTracker) -> Result<Creation, ProviderError>;

    async fn create_empty(&self, key: &str, uploads: &TaskTracker) -> Result<(), ProviderError> {
        let file = NamedTempFile::new().map_err(ProviderError::sdk(self.provider(), "stage an empty object"))?;
        let upload = Upload { file: file.path(), content_type: "application/octet-stream", metadata: HashMap::new(), retain_until: None };
        match self.create(key, upload, uploads).await {
            Err(refusal) if is_occupied(&refusal) => Ok(()),
            answer => answer.map(drop),
        }
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError>;

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<Removal, ProviderError>;

    async fn finished(&self) {}
}

#[async_trait]
pub(crate) trait ObjectLock: Send + Sync {
    async fn is_enabled(&self) -> Result<bool, ProviderError>;

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError>;
}

#[async_trait]
pub(crate) trait UnfinishedUploads: Send + Sync {
    async fn discard(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), concurrency: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError>;
}

// --- [OBJECTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Versions {
    Current,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Hold {
    Until(#[schemars(with = "String")] Timestamp),
    Indefinite,
}

impl Hold {
    #[must_use]
    pub fn is_active(self, now: Timestamp) -> bool { self > Self::Until(now) }
}

impl fmt::Display for Hold {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Until(end) => write!(formatter, "until {end}"),
            Self::Indefinite => formatter.write_str("without an end"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ObjectVersion {
    pub(crate) key: String,
    pub(crate) version: Option<String>,
    pub(crate) received: Timestamp,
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
    pub(crate) content_type: &'object str,
    pub(crate) metadata: HashMap<String, String>,
    pub(crate) retain_until: Option<Timestamp>,
}

#[derive(Debug)]
pub(crate) enum Creation {
    Stored { version: Option<String> },
    Exists,
}

#[derive(Debug)]
pub(crate) enum Removal {
    Deleted,
    #[cfg(feature = "azure")]
    Hidden {
        refusal: ProviderError,
    },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
