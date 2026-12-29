use core::fmt::{self, Debug};
use core::num::NonZero;
use std::{collections::HashMap, fs::File, path::Path, sync::Arc};

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_object_storage::transfers::Uploaded;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "azure")]
mod azure;
mod folder;
#[cfg(feature = "google")]
mod google;
pub(super) mod objects;
mod s3;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Store(pub(crate) Arc<dyn Backend>);

#[async_trait]
pub(crate) trait Backend: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn metadata_limit(&self) -> usize { 2048 }

    async fn has_object_lock(&self) -> Result<bool, ProviderError> { Ok(false) }

    fn can_discard_unfinished(&self) -> bool { false }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError>;

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError>;

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError>;

    async fn create(&self, key: &str, upload: Upload<'_>) -> Result<Uploaded, ProviderError>;

    async fn create_empty(&self, key: &str) -> Result<(), ProviderError> {
        let file = NamedTempFile::new().map_err(ProviderError::sdk(self.provider(), "stage an empty object"))?;
        let upload = Upload { file: file.path(), content_type: "application/octet-stream", metadata: &[], retain_until: None };
        self.create(key, upload).await.map(drop)
    }

    async fn retain_until(&self, key: &str, _: Option<&str>, until: Timestamp) -> Result<(), ProviderError> { self.require_unlocked(key, Some(until)) }

    fn require_unlocked(&self, key: &str, until: Option<Timestamp>) -> Result<(), ProviderError> {
        until.map_or(Ok(()), |_| Err(self.provider().refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket"))))
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError>;

    async fn discard_unfinished(&self, _: &str, _: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), _: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        Ok(Vec::new())
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError>;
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
pub(crate) struct Object {
    pub(crate) version: Option<String>,
    pub(crate) bytes: u64,
    pub(crate) metadata: HashMap<String, String>,
    pub(crate) hold: Option<Hold>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Upload<'object> {
    pub(crate) file: &'object Path,
    pub(crate) content_type: &'object str,
    pub(crate) metadata: &'object [(&'object str, String)],
    pub(crate) retain_until: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "google"))]
fn created(answer: Result<Uploaded, ProviderError>) -> Result<Uploaded, ProviderError> {
    match answer {
        Err(error) if matches!(error.status(), Some(http::StatusCode::CONFLICT | http::StatusCode::PRECONDITION_FAILED)) => Ok(Uploaded::Held),
        answer => answer,
    }
}
