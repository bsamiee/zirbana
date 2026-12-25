use core::iter;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::BoxFuture;
use futures::{FutureExt, future};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};
use tokio::sync::{OnceCell, Semaphore};

use crate::client::PinnedImage;
use crate::errors::{RegistryError, digest};
use crate::index::{Content, Document, Manifest, all, is_index};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Transfer<'copy, S> {
    source: &'copy S,
    origin: Option<&'copy Reference>,
    target: &'copy Repository<'copy>,
    uploads: &'copy Semaphore,
    placed: Mutex<HashMap<Digest, Arc<OnceCell<()>>>>,
}

impl<'copy, S: Content> Transfer<'copy, S> {
    pub(crate) fn new(source: &'copy S, origin: Option<&'copy Reference>, target: &'copy Repository<'copy>, uploads: &'copy Semaphore) -> Self {
        Self { source, origin, target, uploads, placed: Mutex::default() }
    }

    pub(crate) async fn publish(&self, document: &Document) -> Result<PinnedImage, RegistryError> {
        let reference = &self.target.reference;
        if let Some(expected) = reference.digest().filter(|expected| *expected != document.digest.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&reference.whole(), expected)?, found: document.digest.clone() });
        }
        match self.origin {
            Some(from) if from.repository() == reference.repository() => {}
            _ => {
                let (parts, referrers) = future::join(self.parts(document), self.referrers(&document.digest)).await;
                parts.and(referrers)?;
            }
        }
        self.target.write(reference.tag(), document).await?;
        Ok(self.target.pinned(document.digest.clone()))
    }

    fn manifest<'part>(&'part self, descriptor: &'part Descriptor) -> BoxFuture<'part, Result<(), RegistryError>> {
        let placing = async {
            if !is_index(descriptor.media_type()) && self.target.holds(descriptor.digest()).await? {
                return Ok(());
            }
            let document = self.source.manifest(descriptor).await?;
            self.parts(&document).await?;
            self.target.write(None, &document).await
        };
        future::join(placing, self.referrers(descriptor.digest())).map(|(placed, referred)| placed.and(referred)).boxed()
    }

    async fn parts(&self, document: &Document) -> Result<(), RegistryError> {
        match &document.manifest {
            Manifest::Image(image) => all(iter::chain([image.config()], image.layers()).map(|part| self.blob(part))).await,
            Manifest::Index(index) => all(index.manifests().iter().map(|child| self.manifest(child))).await,
        }
        .map(drop)
    }

    async fn referrers(&self, subject: &Digest) -> Result<(), RegistryError> {
        let artifacts = self.source.referrers(subject, None).await?;
        all(artifacts.iter().map(|artifact| self.manifest(artifact))).await?;
        match artifacts.as_slice() {
            [] => Ok(()),
            listed => self.target.refer(subject, listed).await,
        }
    }

    async fn blob(&self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        let shared = Arc::clone(self.placed.lock().entry(id.clone()).or_default());
        let placing = shared.get_or_try_init(async || {
            if self.target.holds_blob(self.origin, id).await? {
                return Ok(());
            }
            let _upload = self.uploads.acquire().await.map_err(io::Error::other)?;
            self.target.upload(descriptor, self.source).await
        });
        placing.await.copied()
    }
}
