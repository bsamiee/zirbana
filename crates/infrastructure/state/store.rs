use core::any::Any;
use core::fmt::{Debug, Display};
use std::collections::BTreeSet;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use http::StatusCode;
use jiff::Timestamp;
use object_store::{Error, GetOptions, ObjectStore, ObjectStoreExt, PutMode, Result, RetryError, UpdateVersion, path::Path};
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

#[derive(Debug, Clone)]
pub enum Since {
    Unchanged,
    Changed(Option<Stored>),
}

impl Since {
    #[must_use]
    pub fn new(known: Option<&UpdateVersion>, current: Option<Stored>) -> Self { if current.as_ref().map(|stored| &stored.version) == known { Self::Unchanged } else { Self::Changed(current) } }
}

#[async_trait]
pub trait Store: Debug + Display + Send + Sync {
    async fn read(&self, key: &Path) -> Result<Option<Stored>>;

    async fn read_since(&self, key: &Path, known: Option<&UpdateVersion>) -> Result<Since> { Ok(Since::new(known, self.read(key).await?)) }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>>;

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>>;

    async fn folders(&self, prefix: &Path) -> Result<BTreeSet<Path>> {
        let folder = |key: &Path| {
            let mut names = key.prefix_match(prefix)?;
            let name = names.next()?;
            names.next().map(|_| prefix.clone().join(name))
        };
        Ok(self.list(prefix).await?.iter().filter_map(folder).collect())
    }

    async fn remove(&self, key: &Path) -> Result<()>;

    async fn watch(&self, _prefix: &Path) -> Result<BoxStream<'static, ()>> { Ok(stream::empty().boxed()) }

    async fn time(&self, trial: &Path) -> Result<Timestamp> {
        self.write(trial, None, Bytes::new()).await?;
        let (written, removed) = (self.read(trial).await, self.remove(trial).await);
        let time = written?.map(|stored| stored.modified).ok_or_else(|| failed("object", "the record that dates it was removed"))?;
        removed.map(|()| time)
    }

    fn locks(&self) -> Option<&dyn Locks> { None }
}

#[async_trait]
pub trait Locks: Send + Sync {
    async fn lock(&self, key: &Path) -> Result<Box<dyn Any + Send + Sync>>;

    async fn is_locked(&self, key: &Path) -> Result<bool>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl<T: ObjectStore> Store for T {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { fetch(self, key, GetOptions::new()).await }

    async fn read_since(&self, key: &Path, known: Option<&UpdateVersion>) -> Result<Since> {
        match fetch(self, key, GetOptions::new().with_if_none_match(known.and_then(|version| version.e_tag.as_deref()))).await {
            Err(Error::NotModified { .. }) => Ok(Since::Unchanged),
            current => Ok(Since::new(known, current?)),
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

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { ObjectStore::list(self, Some(prefix)).map_ok(|object| object.location).try_collect().await }

    async fn folders(&self, prefix: &Path) -> Result<BTreeSet<Path>> { Ok(self.list_with_delimiter(Some(prefix)).await?.common_prefixes.into_iter().collect()) }

    async fn remove(&self, key: &Path) -> Result<()> {
        match self.delete(key).await {
            Err(Error::NotFound { .. }) => Ok(()),
            removed => removed,
        }
    }
}

async fn fetch(store: &impl ObjectStore, key: &Path, options: GetOptions) -> Result<Option<Stored>> {
    match store.get_opts(key, options).await {
        Ok(object) => {
            let version = UpdateVersion { e_tag: object.meta.e_tag.clone(), version: object.meta.version.clone() };
            let modified = Timestamp::from_millisecond(object.meta.last_modified.timestamp_millis()).map_err(|source| failed("object", source))?;
            Ok(Some(Stored { version, modified, bytes: object.bytes().await? }))
        }
        Err(Error::NotFound { source, .. }) if !source.downcast_ref().is_some_and(missing_container) => Ok(None),
        Err(source) => Err(source),
    }
}

pub async fn write_confirmed(store: &dyn Store, key: &Path, at: Option<&UpdateVersion>, bytes: &Bytes) -> Result<Option<UpdateVersion>> {
    let refused = match store.write(key, at, bytes.clone()).await {
        Ok(Some(version)) => return Ok(Some(version)),
        Ok(None) => None,
        Err(source) => Some(source),
    };
    match store.read(key).await {
        Ok(Some(stored)) if Some(&stored.version) != at => Ok((stored.bytes == *bytes).then_some(stored.version)),
        Ok(None) if at.is_some() && refused.is_none() => Ok(None),
        unchanged => Err(refused.or(unchanged.err()).unwrap_or_else(|| {
            let source = "the store refused this write, and nobody else changed the record. Look for a lock, a lease or a retention rule on it".into();
            Error::Precondition { path: key.to_string(), source }
        })),
    }
}

pub(crate) async fn require_conditional_writes(store: &dyn Store, key: &Path, at: &UpdateVersion, [first, second]: [Bytes; 2]) -> Result<(), StateFailure> {
    let recreated = match write_confirmed(store, key, None, &first).await? {
        Some(_) => write_confirmed(store, key, None, &second).await?,
        None => None,
    };
    write_confirmed(store, key, Some(at), &first).await?;
    let stale = write_confirmed(store, key, Some(at), &second).await?;
    recreated.or(stale).map_or(Ok(()), |_| Err(StateFailure::Unconditional { store: store.to_string() }))
}

pub(crate) fn decode<T: DeserializeOwned>(store: &dyn Store, key: &Path, bytes: &[u8]) -> Result<T, StateFailure> {
    let mut input = serde_json::Deserializer::from_slice(bytes);
    let unread = |source: Box<dyn core::error::Error + Send + Sync>| StateFailure::unread(format_args!("`{key}` of {store}"), source);
    let value = serde_path_to_error::deserialize(&mut input).map_err(|source| unread(source.into()))?;
    input.end().map_err(|source| unread(source.into()))?;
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
