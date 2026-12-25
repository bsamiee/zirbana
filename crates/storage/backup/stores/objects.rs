use core::num::NonZero;
use core::{error, iter};
use std::fs::File;
use std::path::Path as FilePath;
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use jiff::Timestamp;
use object_store::client::{HttpError, HttpErrorKind};
use object_store::path::Path;
use object_store::{Attribute, Attributes, Error, GetOptions, GetResult, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, RetryError};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};
use zirbana_object_storage::transfers::Uploaded;

use super::{Contents, Object, Store};

// --- [VALUES] --------------------------------------------------------------------------

const UPLOAD: &str = "upload the archive";

const PART: u64 = 16 * 1024 * 1024;

const CONCURRENT_PARTS: u8 = 4;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Objects {
    pub store: Arc<dyn ObjectStore>,
    pub provider: Provider,
}

#[async_trait]
impl Store for Objects {
    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> {
        let directory = self.path(prefix.rsplit_once('/').map_or("", |(directory, _)| directory))?;
        let listed = self.store.list(Some(&directory)).map_err(self.read_error("list the archives")).try_filter_map(async |found| {
            let saved = Timestamp::try_from(SystemTime::from(found.last_modified)).unwrap_or(Timestamp::MAX);
            Ok(Some((String::from(found.location), saved)).filter(|(key, _)| key.starts_with(prefix)))
        });
        listed.try_collect().await
    }

    async fn find(&self, key: &str) -> Result<Option<Object>, ProviderError> {
        let found = self.head(&self.path(key)?).await?;
        Ok(found.map(|GetResult { meta, attributes, .. }| {
            let metadata = attributes.iter().filter_map(|(attribute, value)| match attribute {
                Attribute::Metadata(name) => Some((name.to_string(), value.as_ref().to_owned())),
                _ => None,
            });
            Object { version: meta.version, bytes: meta.size, content_type: attributes.get(&Attribute::ContentType).map(|stated| stated.as_ref().to_owned()), metadata: metadata.collect(), hold: None }
        }))
    }

    async fn create(&self, key: &str, Contents { file, content_type, metadata, retain_until }: Contents<'_>) -> Result<Uploaded, ProviderError> {
        retain_until.is_none().ok_or_else(|| self.unlockable(key))?;
        let path = self.path(key)?;
        let length = fs_err::tokio::metadata(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?.len();
        let named = metadata.iter().map(|(name, value)| (Attribute::Metadata((*name).to_owned().into()), value.clone()));
        let attributes = iter::once((Attribute::ContentType, content_type.to_owned())).chain(named).collect::<Attributes>();
        match length {
            ..=PART => {
                let contents = fs_err::tokio::read(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
                match self.store.put_opts(&path, contents.into(), PutOptions { mode: PutMode::Create, attributes, ..PutOptions::default() }).await {
                    Err(Error::AlreadyExists { .. }) => Ok(Uploaded::Held),
                    answer => answer.map(|stored| Uploaded::Stored { version: stored.version }).map_err(self.write_error(UPLOAD)),
                }
            }
            _ if self.head(&path).await?.is_some() => Ok(Uploaded::Held),
            _ => self.create_in_parts(&path, file, length, attributes).await,
        }
    }

    async fn retain_until(&self, key: &str, _: Option<&str>, _: Timestamp) -> Result<(), ProviderError> { Err(self.unlockable(key)) }

    async fn download(&self, key: &str, bytes: u64, file: File) -> Result<bool, ProviderError> {
        const DOWNLOAD: &str = "download the archive";
        let (path, unwritten) = (self.path(key)?, ProviderError::sdk(self.provider, DOWNLOAD));
        let mut written = tokio::fs::File::from_std(file);
        written.set_len(0).await.map_err(&unwritten)?;
        written.rewind().await.map_err(&unwritten)?;
        let parts = stream::iter(0..bytes.div_ceil(PART)).map(async |index| self.store.get_range(&path, index * PART..bytes.min((index + 1) * PART)).await);
        let filled = parts.buffered(CONCURRENT_PARTS.into()).map_err(self.read_error(DOWNLOAD)).try_fold(written, async |mut target, contents| {
            target.write_all(&contents).await.map_err(&unwritten)?;
            Ok(target)
        });
        let filled = present(filled.await)?;
        OptionFuture::from(filled.map(async |mut target| target.flush().await)).await.transpose().map_err(&unwritten).map(|flushed| flushed.is_some())
    }

    async fn discard_unfinished(&self, _: &str, _: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), _: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        Ok(Vec::new())
    }

    async fn remove(&self, key: &str, _: Option<&str>) -> Result<(), ProviderError> {
        const HELD: [&str; 4] = ["cannot be deleted", "immutable due to", "RetentionPolicyNotMet", "ObjectUnderActiveHold"];
        match self.store.delete(&self.path(key)?).await {
            Ok(()) | Err(Error::NotFound { .. }) => Ok(()),
            Err(source) if HELD.iter().any(|stated| source.to_string().contains(stated)) => Err(self.provider.refuse(key, Refusal::State("a retention policy or hold keeps it"))),
            Err(source) => Err(self.write_error("delete the archive")(source)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Objects {
    fn path(&self, key: &str) -> Result<Path, ProviderError> {
        let path = Path::parse(key).map_err(ProviderError::sdk(self.provider, "address the archive"))?;
        (path.as_ref() == key).then_some(path).ok_or_else(|| self.provider.refuse(key, Refusal::Invalid("its key starts or ends with `/`")))
    }

    async fn head(&self, path: &Path) -> Result<Option<GetResult>, ProviderError> {
        present(self.store.get_opts(path, GetOptions::new().with_head(true)).await.map_err(self.read_error("read the archive's metadata")))
    }

    async fn create_in_parts(&self, path: &Path, file: &FilePath, length: u64, attributes: Attributes) -> Result<Uploaded, ProviderError> {
        let most_parts = match self.provider {
            Provider::Azure => 50_000,
            _ => 10_000,
        };
        let part = length.div_ceil(most_parts).max(PART);
        let count = |quantity: u64| usize::try_from(quantity).map_err(ProviderError::sdk(self.provider, UPLOAD));
        let (capacity, concurrency) = (count(part)?, count((u64::from(CONCURRENT_PARTS) * PART / part).max(1))?);
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let mut upload = self.store.put_multipart_opts(path, attributes.into()).await.map_err(self.read_error(UPLOAD))?;
        let created = async {
            let sent = stream::try_unfold((file, capacity), next_part).map_ok(|contents| upload.put_part(contents)).try_buffer_unordered(concurrency).try_collect::<()>();
            sent.await.map_err(self.read_error(UPLOAD))?;
            match self.head(path).await? {
                Some(_) => Ok(Uploaded::Held),
                None => upload.complete().await.map(|stored| Uploaded::Stored { version: stored.version }).map_err(|source| self.read_error(UPLOAD)(source).unconfirmed()),
            }
        }
        .await;
        OptionFuture::from((!matches!(created, Ok(Uploaded::Stored { .. }))).then(|| upload.abort())).await;
        created
    }

    // --- [FAILURES]

    fn unlockable(&self, key: &str) -> ProviderError { self.provider.refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")) }

    fn read_error(&self, operation: &'static str) -> impl Fn(Error) -> ProviderError + use<> {
        let provider = self.provider;
        move |source| {
            let answered = |cause: &(dyn error::Error + 'static)| cause.downcast_ref::<RetryError>().and_then(RetryError::status).or_else(|| cause.downcast_ref::<ProviderError>()?.status());
            let status = match &source {
                Error::NotFound { .. } => Some(StatusCode::NOT_FOUND),
                Error::PermissionDenied { .. } => Some(StatusCode::FORBIDDEN),
                Error::Unauthenticated { .. } => Some(StatusCode::UNAUTHORIZED),
                source => causes(source).find_map(answered),
            };
            ProviderError::Sdk { provider, operation, status, after: None, source: source.into() }
        }
    }

    fn write_error(&self, operation: &'static str) -> impl Fn(Error) -> ProviderError + use<> {
        let failed = self.read_error(operation);
        move |source| {
            let is_unsent = matches!(source, Error::NotImplemented { .. } | Error::NotSupported { .. })
                || causes(&source).any(|cause| cause.is::<ProviderError>() || cause.downcast_ref::<HttpError>().is_some_and(|failure| failure.kind() == HttpErrorKind::InvalidRequest));
            let error = failed(source);
            if is_unsent { error } else { error.mutation() }
        }
    }
}

async fn next_part((mut file, capacity): (fs_err::tokio::File, usize)) -> Result<Option<(PutPayload, (fs_err::tokio::File, usize))>, Error> {
    let mut contents = Vec::with_capacity(capacity);
    let read = (&mut file).take(capacity as u64).read_to_end(&mut contents).await.map_err(|source| Error::Generic { store: "local file", source: source.into() })?;
    Ok((read > 0).then(|| (contents.into(), (file, capacity))))
}

fn causes(source: &Error) -> impl Iterator<Item = &(dyn error::Error + 'static)> { iter::successors(Some(source as &(dyn error::Error + 'static)), |&cause| cause.source()) }
