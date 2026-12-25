use core::iter;
use std::collections::HashMap;
use std::io;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, Weak};

use futures::FutureExt;
use futures::future::BoxFuture;
use oci_spec::distribution::Reference;
use oci_spec::image::Descriptor;
use tokio::sync::{OnceCell, Semaphore};

use crate::client::PinnedImage;
use crate::errors::{RegistryError, digest};
use crate::index::{Content, Document, Manifest, all};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Uploads {
    permits: Semaphore,
    running: Mutex<HashMap<Reference, Weak<OnceCell<()>>>>,
}

impl Uploads {
    pub(crate) fn new(limit: usize) -> Self { Self { permits: Semaphore::new(limit), running: Mutex::default() } }

    fn shared(&self, blob: Reference) -> Arc<OnceCell<()>> {
        let mut running = self.running.lock();
        running.retain(|_, held| held.strong_count() > 0);
        let held = running.entry(blob).or_default();
        held.upgrade().unwrap_or_else(|| {
            let started = Arc::default();
            *held = Arc::downgrade(&started);
            started
        })
    }
}

pub(crate) struct Transfer<'copy, S> {
    source: &'copy S,
    origin: Option<&'copy Reference>,
    target: &'copy Repository<'copy>,
    uploads: &'copy Uploads,
}

impl<'copy, S: Content> Transfer<'copy, S> {
    pub(crate) const fn new(source: &'copy S, origin: Option<&'copy Reference>, target: &'copy Repository<'copy>, uploads: &'copy Uploads) -> Self { Self { source, origin, target, uploads } }

    pub(crate) async fn publish(&self, document: &Document) -> Result<PinnedImage, RegistryError> {
        let reference = &self.target.reference;
        if let Some(expected) = reference.digest().filter(|expected| *expected != document.digest.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&reference.whole(), expected)?, found: document.digest.clone() });
        }
        if !self.target.holds(&document.digest).await? {
            self.children(&document.manifest).await?;
        }
        self.target.write(&reference.tag().map_or_else(|| self.target.at(&document.digest), |tag| self.target.tagged(tag)), document).await?;
        Ok(self.target.pinned(document.digest.clone()))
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
        let id = descriptor.digest();
        let shared = self.uploads.shared(self.target.at(id));
        let placed = shared.get_or_try_init(async || {
            let is_mounted = match self.origin {
                Some(origin) => self.target.mount(origin, id).await?,
                None => false,
            };
            if is_mounted || self.target.holds_blob(id).await? {
                return Ok(());
            }
            let _upload = self.uploads.permits.acquire().await.map_err(io::Error::other)?;
            self.target.upload(descriptor, self.source).await
        });
        placed.await.copied()
    }
}
