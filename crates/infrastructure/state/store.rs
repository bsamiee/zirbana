use core::any::Any;
use core::fmt::{Debug, Display};

use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use http::StatusCode;
use jiff::Timestamp;
use object_store::{Error, ObjectStore, ObjectStoreExt, PutMode, Result, RetryError, UpdateVersion, path::Path};
use serde::de::DeserializeOwned;

use crate::errors::StateFailure;

// --- [MODULES] -------------------------------------------------------------------------

mod files;
#[cfg(feature = "postgres")]
mod postgres;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Stored {
    pub version: UpdateVersion,
    pub modified: Timestamp,
    pub bytes: Bytes,
}

#[async_trait]
pub trait Store: Debug + Display + Send + Sync {
    async fn read(&self, key: &Path) -> Result<Option<Stored>>;

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>>;

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>>;

    async fn remove(&self, key: &Path) -> Result<()>;

    async fn hold(&self, _key: &Path) -> Result<Option<Box<dyn Any + Send + Sync>>> { Ok(None) }

    async fn is_held(&self, _key: &Path) -> Result<Option<bool>> { Ok(None) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl<T: ObjectStore> Store for T {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> {
        match self.get(key).await {
            Ok(found) => {
                let version = UpdateVersion { e_tag: found.meta.e_tag.clone(), version: found.meta.version.clone() };
                let modified = Timestamp::from_millisecond(found.meta.last_modified.timestamp_millis()).map_err(|source| failed("object", source))?;
                Ok(Some(Stored { version, modified, bytes: found.bytes().await? }))
            }
            Err(Error::NotFound { source, .. }) if !source.downcast_ref().is_some_and(missing_container) => Ok(None),
            Err(source) => Err(source),
        }
    }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let mode = at.cloned().map_or(PutMode::Create, PutMode::Update);
        match self.put_opts(key, bytes.into(), mode.into()).await {
            Ok(written) => Ok(Some(written.into())),
            Err(Error::AlreadyExists { .. } | Error::Precondition { .. } | Error::NotModified { .. }) => Ok(None),
            Err(Error::Generic { source, .. }) if source.downcast_ref::<RetryError>().is_some_and(|answer| answer.status() == Some(StatusCode::NOT_IMPLEMENTED)) =>
                Err(Error::NotImplemented { operation: source.to_string(), implementer: self.to_string() }),
            Err(source) => Err(source),
        }
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { ObjectStore::list(self, Some(prefix)).map_ok(|found| found.location).try_collect().await }

    async fn remove(&self, key: &Path) -> Result<()> {
        match self.delete(key).await {
            Err(Error::NotFound { .. }) => Ok(()),
            removed => removed,
        }
    }
}

pub async fn write_confirmed(store: &dyn Store, key: &Path, at: Option<&UpdateVersion>, bytes: &Bytes) -> Result<Option<UpdateVersion>> {
    let refused = match store.write(key, at, bytes.clone()).await {
        Ok(Some(version)) => return Ok(Some(version)),
        Ok(None) => None,
        Err(source) => Some(source),
    };
    match store.read(key).await {
        Ok(Some(found)) if Some(&found.version) != at => Ok((found.bytes == *bytes).then_some(found.version)),
        Ok(None) if at.is_some() && refused.is_none() => Ok(None),
        unchanged => Err(refused.or(unchanged.err()).unwrap_or_else(|| {
            let source = "the store refused this write, and nobody else changed the record. Look for a lock, a lease or a retention rule on it".into();
            Error::Precondition { path: key.to_string(), source }
        })),
    }
}

pub(crate) fn decode<T: DeserializeOwned>(store: &dyn Store, key: &Path, bytes: &[u8]) -> Result<T, StateFailure> {
    let mut input = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut input).map_err(|source| StateFailure::unread(store, key, source))?;
    input.end().map_err(|source| StateFailure::unread(store, key, source))?;
    Ok(value)
}

fn failed(store: &'static str, source: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> Error { Error::Generic { store, source: source.into() } }

fn missing_container(answer: &RetryError) -> bool {
    let body = answer.body().unwrap_or_default();
    ["<Code>NoSuchBucket</Code>", "<Code>ContainerNotFound</Code>"].iter().any(|code| body.contains(code))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use files::Files;
#[cfg(feature = "postgres")]
pub use postgres::Postgres;
