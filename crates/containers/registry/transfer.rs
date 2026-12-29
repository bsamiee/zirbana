use core::iter;
use std::{collections::HashMap, sync::Arc, sync::nonpoison::Mutex};

use futures::{FutureExt, future, future::BoxFuture};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};
use tokio::sync::OnceCell;

use crate::errors::{RegistryError, digest};
use crate::manifest::{ContentSource, Manifest, ManifestDocument, all};
use crate::repository::Repository;
use crate::{client::PinnedImage, credentials::Host};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Transfer<'copy, S> {
    source: &'copy S,
    origin: Option<&'copy Reference>,
    target: &'copy Repository<'copy>,
    copied_blobs: Mutex<HashMap<Digest, Arc<OnceCell<()>>>>,
}

impl<'copy, S: ContentSource> Transfer<'copy, S> {
    pub(crate) async fn publish(source: &'copy S, target: &'copy Repository<'copy>, document: &ManifestDocument) -> Result<PinnedImage, RegistryError> {
        let reference = &target.reference;
        let origin = source.reference().filter(|from| Host::from(*from) == Host::from(reference));
        match (reference.digest(), origin) {
            (Some(expected), _) if expected != document.digest.as_ref() => Err(RegistryError::Content { expected: digest(&reference.whole(), expected)?, found: document.digest.clone() }),
            (_, Some(from)) if from.repository() == reference.repository() => Ok(()),
            (_, origin) => {
                let transfer = Self { source, origin, target, copied_blobs: Mutex::default() };
                let (dependencies, referrers) = future::join(transfer.dependencies(document), transfer.copy_referrers(&document.digest)).await;
                dependencies.and(referrers)
            }
        }?;
        target.write_manifest(reference.tag(), document).await?;
        Ok(target.pin(document.digest.clone()))
    }

    fn copy_manifest<'part>(&'part self, id: &'part Digest) -> BoxFuture<'part, Result<(), RegistryError>> {
        let copying = async {
            let document = self.source.manifest(id).await?;
            self.dependencies(&document).await?;
            match &document.manifest {
                Manifest::Image(_) if self.target.manifest_digest(&self.target.at_digest(id)).await?.is_some() => Ok(()),
                Manifest::Image(_) | Manifest::Index(_) => self.target.write_manifest(None, &document).await,
            }
        };
        future::join(copying, self.copy_referrers(id)).map(|(manifest, referrers)| manifest.and(referrers)).boxed()
    }

    async fn dependencies(&self, document: &ManifestDocument) -> Result<(), RegistryError> {
        match &document.manifest {
            Manifest::Image(image) => all(iter::chain([image.config()], image.layers()).map(|part| self.copy_blob(part))).await,
            Manifest::Index(index) => all(index.manifests().iter().map(|child| self.copy_manifest(child.digest()))).await,
        }
        .map(drop)
    }

    async fn copy_referrers(&self, subject: &Digest) -> Result<(), RegistryError> {
        let artifacts = self.source.referrers(subject, None).await?;
        all(artifacts.iter().map(|artifact| self.copy_manifest(artifact.digest()))).await?;
        match artifacts.as_slice() {
            [] => Ok(()),
            listed => self.target.index_referrers(subject, listed).await,
        }
    }

    async fn copy_blob(&self, descriptor: &Descriptor) -> Result<(), RegistryError> {
        let shared = Arc::clone(self.copied_blobs.lock().entry(descriptor.digest().clone()).or_default());
        shared.get_or_try_init(|| self.target.copy_blob(descriptor, self.source, self.origin)).await.copied()
    }
}
