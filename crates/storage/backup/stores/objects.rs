use core::error::Error;
use core::iter;
use core::num::NonZero;
use std::collections::HashMap;
use std::fs::File;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use jiff::Timestamp;
use object_store::buffered::BufWriter;
use object_store::{Attribute, Attributes, GetOptions, ObjectMeta, ObjectStore, ObjectStoreExt, RetryError};
use tokio::io::AsyncWriteExt;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_object_storage::objects::ObjectVersion;
use zirbana_object_storage::transfers::DownloadedObject;

use super::{Contents, Object, Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Objects {
    pub store: Arc<dyn ObjectStore>,
    pub provider: Provider,
}

impl Objects {
    fn unlockable(&self, key: &str) -> ProviderError { self.provider.refuse(key, Refusal::Unsupported("the store locks no single archive. Set a retention policy on its bucket")) }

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
            return Err(self.unlockable(key));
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

    async fn retain_until(&self, object: &ObjectVersion, _: Timestamp) -> Result<(), ProviderError> { Err(self.unlockable(&object.key)) }

    async fn download(&self, key: &str, file: File) -> Result<Option<DownloadedObject>, ProviderError> {
        const DOWNLOAD: &str = "download the archive";
        let found = match self.store.get(&key.into()).await {
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            found => found.map_err(self.failed(DOWNLOAD))?,
        };
        let description = described(&found.attributes);
        let mut contents = found.into_stream();
        let mut written = tokio::fs::File::from_std(file);
        while let Some(bytes) = contents.try_next().await.map_err(self.failed(DOWNLOAD))? {
            written.write_all(&bytes).await.map_err(ProviderError::sdk(self.provider, DOWNLOAD))?;
        }
        written.flush().await.map_err(ProviderError::sdk(self.provider, DOWNLOAD))?;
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
