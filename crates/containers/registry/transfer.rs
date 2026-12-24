use core::iter;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use backon::{ExponentialBuilder, Retryable};
use futures::FutureExt;
use futures::future::BoxFuture;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};
use tokio::sync::{OnceCell, Semaphore};

use crate::client::PinnedImage;
use crate::errors::{RegistryError, digest};
use crate::index::{Content, Document, Manifest, all};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Transfer<'copy, S> {
    source: &'copy S,
    origin: Option<&'copy Reference>,
    target: &'copy Repository<'copy>,
    uploads: &'copy Semaphore,
    held: Mutex<HashMap<Digest, Arc<OnceCell<()>>>>,
}

impl<'copy, S: Content> Transfer<'copy, S> {
    pub(crate) fn new(source: &'copy S, origin: Option<&'copy Reference>, target: &'copy Repository<'copy>, uploads: &'copy Semaphore) -> Self {
        Self { source, origin, target, uploads, held: Mutex::default() }
    }

    pub(crate) async fn publish(&self, document: &Document) -> Result<PinnedImage, RegistryError> {
        let Repository { reference, credential, .. } = self.target;
        if let Some(expected) = reference.digest().filter(|expected| *expected != document.digest.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&reference.whole(), expected)?, found: document.digest.clone() });
        }
        if !self.target.holds(&document.digest).await? {
            self.children(&document.manifest).await?;
        }
        self.target.write(&reference.tag().map_or_else(|| self.target.at(&document.digest), |tag| self.target.tagged(tag.to_owned())), document).await?;
        Ok(PinnedImage::new(reference, document.digest.clone(), credential.clone()))
    }

    pub(crate) fn manifest<'part>(&'part self, descriptor: &'part Descriptor) -> BoxFuture<'part, Result<(), RegistryError>> {
        async move {
            let id = descriptor.digest();
            if self.target.holds(id).await? {
                return Ok(());
            }
            let document = self.source.manifest(descriptor).await?;
            self.children(&document.manifest).await?;
            self.target.write(&self.target.at(id), &document).await
        }
        .boxed()
    }

    async fn children(&self, manifest: &Manifest) -> Result<(), RegistryError> {
        match manifest {
            Manifest::Image(image) => all(iter::chain([image.config()], image.layers()).map(|part| self.blob(part))).await,
            Manifest::Index(index) => all(index.manifests().iter().map(|child| self.manifest(child))).await,
        }
        .map(drop)
    }

    async fn blob(&self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let held = Arc::clone(self.held.lock().entry(descriptor.digest().clone()).or_default());
        let policy = ExponentialBuilder::default().with_jitter().with_min_delay(Duration::from_millis(500));
        held.get_or_try_init(async || {
            let _upload = self.uploads.acquire().await.map_err(io::Error::other)?;
            (|| self.upload(descriptor)).retry(policy).when(RegistryError::is_transient).await
        })
        .await
        .copied()
    }

    async fn upload(&self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let (Repository { client, reference, .. }, id) = (self.target, descriptor.digest().as_ref());
        if client.blob_exists(reference, id).await.map_err(|source| self.target.failed(reference, source))? {
            return Ok(());
        }
        if let Some(origin) = self.origin
            && client.mount_blob(reference, origin, id).await.is_ok()
        {
            return Ok(());
        }
        match self.source.blob(descriptor).await {
            Err(_) if descriptor.urls().as_ref().is_some_and(|urls| !urls.is_empty()) => Ok(()),
            chunks => client.push_blob_stream(reference, chunks?, id, Some(descriptor.size())).await.map(drop).map_err(|source| self.target.failed(reference, source)),
        }
    }
}
