use core::iter;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::BoxFuture;
use futures::{FutureExt, future};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};
use tokio::sync::OnceCell;

use crate::client::PinnedImage;
use crate::credentials::Host;
use crate::errors::{RegistryError, digest};
use crate::index::{Content, Document, Manifest, all};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Transfer<'copy, S> {
    source: &'copy S,
    origin: Option<&'copy Reference>,
    target: &'copy Repository<'copy>,
    placed: Mutex<HashMap<Digest, Arc<OnceCell<()>>>>,
}

impl<'copy, S: Content> Transfer<'copy, S> {
    pub(crate) async fn publish(source: &'copy S, target: &'copy Repository<'copy>, document: &Document) -> Result<PinnedImage, RegistryError> {
        let reference = &target.reference;
        if let Some(expected) = reference.digest().filter(|expected| *expected != document.digest.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&reference.whole(), expected)?, found: document.digest.clone() });
        }
        let origin = source.reference().filter(|from| Host::from(*from) == Host::from(reference));
        if origin.is_none_or(|from| from.repository() != reference.repository()) {
            let transfer = Self { source, origin, target, placed: Mutex::default() };
            let (parts, referrers) = future::join(transfer.parts(document), transfer.referrers(&document.digest)).await;
            parts.and(referrers)?;
        }
        target.write(reference.tag(), document).await?;
        Ok(target.pinned(document.digest.clone()))
    }

    fn manifest<'part>(&'part self, id: &'part Digest) -> BoxFuture<'part, Result<(), RegistryError>> {
        let placing = async {
            let document = self.source.manifest(id).await?;
            self.parts(&document).await?;
            let is_placed = matches!(document.manifest, Manifest::Image(_)) && self.target.identify(&self.target.at(id)).await?.is_some();
            if is_placed { Ok(()) } else { self.target.write(None, &document).await }
        };
        future::join(placing, self.referrers(id)).map(|(placed, referred)| placed.and(referred)).boxed()
    }

    async fn parts(&self, document: &Document) -> Result<(), RegistryError> {
        match &document.manifest {
            Manifest::Image(image) => all(iter::chain([image.config()], image.layers()).map(|part| self.blob(part))).await,
            Manifest::Index(index) => all(index.manifests().iter().map(|child| self.manifest(child.digest()))).await,
        }
        .map(drop)
    }

    async fn referrers(&self, subject: &Digest) -> Result<(), RegistryError> {
        let artifacts = self.source.referrers(subject, None).await?;
        all(artifacts.iter().map(|artifact| self.manifest(artifact.digest()))).await?;
        match artifacts.as_slice() {
            [] => Ok(()),
            listed => self.target.refer(subject, listed).await,
        }
    }

    async fn blob(&self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let shared = Arc::clone(self.placed.lock().entry(descriptor.digest().clone()).or_default());
        shared.get_or_try_init(|| self.target.place(descriptor, self.source, self.origin)).await.copied()
    }
}
