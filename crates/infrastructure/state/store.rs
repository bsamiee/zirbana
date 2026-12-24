use core::any::Any;
use core::fmt::{Debug, Display};

use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use http::StatusCode;
use jiff::Timestamp;
use object_store::path::Path;
use object_store::{Error, ObjectStore, ObjectStoreExt, PutMode, Result, RetryError, UpdateVersion};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::errors::StateFailure;

// --- [MODULES] -------------------------------------------------------------------------

mod files;
#[cfg(feature = "postgres")]
mod postgres;

pub use files::Files;
#[cfg(feature = "postgres")]
pub use postgres::Postgres;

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

#[async_trait]
impl<T: ObjectStore> Store for T {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> {
        match self.get(key).await {
            Ok(found) => {
                let version = UpdateVersion { e_tag: found.meta.e_tag.clone(), version: found.meta.version.clone() };
                let modified = Timestamp::from_millisecond(found.meta.last_modified.timestamp_millis()).map_err(|source| failed("object", source))?;
                Ok(Some(Stored { version, modified, bytes: found.bytes().await? }))
            }
            Err(Error::NotFound { .. }) => Ok(None),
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

pub(crate) struct Document<'store, T> {
    store: &'store dyn Store,
    key: Path,
    pub(crate) version: Option<UpdateVersion>,
    pub(crate) value: Option<T>,
}

impl<'store, T: DeserializeOwned + Serialize> Document<'store, T> {
    pub(crate) async fn open(store: &'store dyn Store, key: Path) -> Result<Self, StateFailure> {
        let found = store.read(&key).await?;
        let mut document = Self { store, key, version: None, value: None };
        document.hold(found)?;
        Ok(document)
    }

    pub(crate) async fn replace(&mut self, next: T) -> Result<bool, StateFailure> {
        match put(self.store, &self.key, self.version.as_ref(), &serde_json::to_vec(&next)?.into()).await? {
            Ok(version) => {
                (self.version, self.value) = (Some(version), Some(next));
                Ok(true)
            }
            Err(found) => self.hold(found).map(|()| false),
        }
    }

    fn hold(&mut self, found: Option<Stored>) -> Result<(), StateFailure> {
        self.value = found.as_ref().map(|found| decode(self.store, &self.key, &found.bytes)).transpose()?;
        self.version = found.map(|found| found.version);
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn put(store: &dyn Store, key: &Path, at: Option<&UpdateVersion>, bytes: &Bytes) -> Result<Result<UpdateVersion, Option<Stored>>> {
    match store.write(key, at, bytes.clone()).await {
        Ok(Some(version)) => Ok(Ok(version)),
        refused => match (store.read(key).await, refused.err()) {
            (Ok(Some(found)), _) if found.bytes == *bytes => Ok(Ok(found.version)),
            (Ok(found), Some(source)) if found.as_ref().map(|found| &found.version) == at => Err(source),
            (Ok(found), _) => Ok(Err(found)),
            (Err(_), Some(source)) | (Err(source), None) => Err(source),
        },
    }
}

pub(crate) fn decode<T: DeserializeOwned>(store: &dyn Store, key: &Path, bytes: &[u8]) -> Result<T, StateFailure> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| StateFailure::unread(store, key, source))
}

fn failed(store: &'static str, source: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> Error { Error::Generic { store, source: source.into() } }
