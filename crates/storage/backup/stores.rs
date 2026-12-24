use core::error::Error;
use core::fmt::Debug;
use core::iter;
use core::num::NonZero;
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::MultipartUpload;
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use jiff::Timestamp;
use object_store::buffered::BufWriter;
use object_store::{Attribute, Attributes, GetOptions, ObjectMeta, ObjectStore, ObjectStoreExt, RetryError};
use tokio::io::AsyncWriteExt;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::objects::ObjectVersion;
use zirbana_object_storage::transfers::{DownloadedObject, Upload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub key: String,
    pub stored: Timestamp,
    pub bytes: u64,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Contents<'archive> {
    pub file: &'archive Path,
    pub content_type: &'archive str,
    pub metadata: &'archive [(&'archive str, String)],
    pub retain_until: Option<Timestamp>,
}

#[async_trait]
pub trait Store: Debug + Send + Sync {
    async fn list(&self, prefix: &str) -> Result<Vec<Object>, ProviderError>;

    async fn find(&self, key: &str) -> Result<Option<(Object, DownloadedObject)>, ProviderError>;

    async fn create(&self, key: &str, contents: Contents<'_>) -> Result<(), ProviderError>;

    async fn download(&self, key: &str, file: File) -> Result<Option<DownloadedObject>, ProviderError>;

    async fn discard_unfinished(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync)) -> Result<(), ProviderError>;

    async fn remove(&self, objects: &[ObjectVersion], concurrency: NonZero<usize>) -> Result<(), ProviderError>;
}

// --- [S3]

#[derive(Debug, Clone)]
pub struct S3 {
    pub storage: ObjectStorage,
    pub bucket: String,
}

impl S3 {
    fn object(&self, key: &str, modified: Option<&DateTime>, length: Option<i64>, version: Option<String>) -> Result<Object, ProviderError> {
        let read = modified.and_then(timestamp).zip(length.and_then(|length| u64::try_from(length).ok()));
        read.map(|(stored, bytes)| Object { key: key.to_owned(), stored, bytes, version }).ok_or_else(|| ProviderError::incomplete(self.storage.provider(), key))
    }
}

#[async_trait]
impl Store for S3 {
    async fn list(&self, prefix: &str) -> Result<Vec<Object>, ProviderError> {
        let listed = self.storage.list_objects(&self.bucket, prefix).await?;
        listed.iter().filter_map(|object| Some(self.object(object.key()?, object.last_modified(), object.size(), None))).collect()
    }

    async fn find(&self, key: &str) -> Result<Option<(Object, DownloadedObject)>, ProviderError> {
        let Some(found) = self.storage.head_object(&self.bucket, key).await? else { return Ok(None) };
        let object = self.object(key, found.last_modified.as_ref(), found.content_length, found.version_id)?;
        Ok(Some((object, DownloadedObject { content_type: found.content_type, metadata: found.metadata.unwrap_or_default() })))
    }

    async fn create(&self, key: &str, Contents { file, content_type, metadata, retain_until }: Contents<'_>) -> Result<(), ProviderError> {
        let retain_until = retain_until.map(|at| DateTime::from_nanos(at.as_nanosecond()).unwrap_or_else(|_| DateTime::from_secs(at.as_second())));
        self.storage.upload(&self.bucket, key, file, Upload { content_type, metadata, create_only: true, retain_until }).await
    }

    async fn download(&self, key: &str, file: File) -> Result<Option<DownloadedObject>, ProviderError> { self.storage.download(&self.bucket, key, file).await }

    async fn discard_unfinished(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync)) -> Result<(), ProviderError> {
        let is_selected = |upload: &MultipartUpload| upload.key().zip(upload.initiated().and_then(timestamp)).is_some_and(|(key, started)| select(key, started));
        self.storage.abort_uploads(&self.bucket, prefix, is_selected).await
    }

    async fn remove(&self, objects: &[ObjectVersion], concurrency: NonZero<usize>) -> Result<(), ProviderError> {
        self.storage.delete_objects(&self.bucket, objects, concurrency).await.into_iter().next().map_or(Ok(()), Err)
    }
}

// --- [OBJECT_STORES]

#[derive(Debug, Clone)]
pub struct Objects {
    pub store: Arc<dyn ObjectStore>,
    pub provider: Provider,
}

impl Objects {
    fn failed(&self, operation: &'static str) -> impl Fn(object_store::Error) -> ProviderError + use<> {
        let provider = self.provider;
        move |source| ProviderError::Sdk { provider, operation, status: status(&source), after: None, source: source.into() }
    }
}

#[async_trait]
impl Store for Objects {
    async fn list(&self, prefix: &str) -> Result<Vec<Object>, ProviderError> {
        let listed = self.store.list(Some(&prefix.into())).map_err(self.failed("list the archives"));
        listed.and_then(async |found| object(self.provider, &found)).try_collect().await
    }

    async fn find(&self, key: &str) -> Result<Option<(Object, DownloadedObject)>, ProviderError> {
        match self.store.get_opts(&key.into(), GetOptions::new().with_head(true)).await {
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(source) => Err(self.failed("read the archive's metadata")(source)),
            Ok(found) => Ok(Some((object(self.provider, &found.meta)?, described(&found.attributes)))),
        }
    }

    async fn create(&self, key: &str, Contents { file, content_type, metadata, retain_until }: Contents<'_>) -> Result<(), ProviderError> {
        const UPLOAD: &str = "upload the archive";
        const PARTS: u64 = 10_000;
        const PART: u64 = 16 * 1024 * 1024;
        if retain_until.is_some() {
            return Err(self.provider.refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")));
        }
        if self.find(key).await?.is_some() {
            return Ok(());
        }
        let content_type = iter::once((Attribute::ContentType, content_type.to_owned()));
        let attributes = content_type.chain(metadata.iter().map(|(name, value)| (Attribute::Metadata((*name).to_owned().into()), value.clone())));
        let mut archive = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(self.provider, UPLOAD))?;
        let length = archive.metadata().await.map_err(ProviderError::sdk(self.provider, UPLOAD))?.len();
        let part = usize::try_from(length.div_ceil(PARTS).max(PART)).unwrap_or(usize::MAX);
        let mut upload = BufWriter::with_capacity(Arc::clone(&self.store), key.into(), part).with_attributes(attributes.collect::<Attributes>());
        let sent = async {
            tokio::io::copy(&mut archive, &mut upload).await?;
            upload.shutdown().await
        };
        if let Err(source) = sent.await {
            drop(upload.abort().await);
            let refused = source.downcast::<object_store::Error>().map_or_else(ProviderError::sdk(self.provider, UPLOAD), self.failed(UPLOAD));
            return Err(refused.unconfirmed());
        }
        Ok(())
    }

    async fn download(&self, key: &str, file: File) -> Result<Option<DownloadedObject>, ProviderError> {
        const DOWNLOAD: &str = "download the archive";
        let found = match self.store.get(&key.into()).await {
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            found => found.map_err(self.failed(DOWNLOAD))?,
        };
        let description = described(&found.attributes);
        let mut file = tokio::fs::File::from_std(file);
        let mut contents = found.into_stream();
        while let Some(bytes) = contents.try_next().await.map_err(self.failed(DOWNLOAD))? {
            file.write_all(&bytes).await.map_err(ProviderError::sdk(self.provider, DOWNLOAD))?;
        }
        file.flush().await.map_err(ProviderError::sdk(self.provider, DOWNLOAD))?;
        Ok(Some(description))
    }

    async fn discard_unfinished(&self, _: &str, _: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync)) -> Result<(), ProviderError> { Ok(()) }

    async fn remove(&self, objects: &[ObjectVersion], _: NonZero<usize>) -> Result<(), ProviderError> {
        let keys = objects.iter().map(|object| Ok(object.key.as_str().into())).collect::<Vec<_>>();
        let removed = self.store.delete_stream(stream::iter(keys).boxed()).filter(|removed| core::future::ready(!matches!(removed, Err(object_store::Error::NotFound { .. }))));
        removed.try_for_each(async |_| Ok(())).await.map_err(self.failed("delete the archives"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn timestamp(date: &DateTime) -> Option<Timestamp> { Timestamp::new(date.secs(), date.subsec_nanos().cast_signed()).ok() }

fn object(provider: Provider, found: &ObjectMeta) -> Result<Object, ProviderError> {
    let key = found.location.to_string();
    let stored = Timestamp::from_millisecond(found.last_modified.timestamp_millis()).map_err(|_| ProviderError::incomplete(provider, &key))?;
    Ok(Object { key, stored, bytes: found.size, version: found.version.clone() })
}

fn described(attributes: &Attributes) -> DownloadedObject {
    let named = attributes.iter().filter_map(|(attribute, value)| if let Attribute::Metadata(name) = attribute { Some((name.to_string(), value.as_ref().to_owned())) } else { None });
    DownloadedObject { content_type: attributes.get(&Attribute::ContentType).map(|value| value.as_ref().to_owned()), metadata: named.collect::<HashMap<_, _>>() }
}

fn status(source: &object_store::Error) -> Option<StatusCode> {
    match source {
        object_store::Error::NotFound { .. } => Some(StatusCode::NOT_FOUND),
        object_store::Error::PermissionDenied { .. } => Some(StatusCode::FORBIDDEN),
        object_store::Error::Unauthenticated { .. } => Some(StatusCode::UNAUTHORIZED),
        source => iter::successors(source.source(), |&cause| cause.source()).find_map(|cause| cause.downcast_ref::<RetryError>()?.status()),
    }
}
