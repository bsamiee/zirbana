use core::iter;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt, future};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, MediaType};
use tokio::sync::{OnceCell, Semaphore};

use crate::errors::{RegistryError, digest};
use crate::index::{Content, Manifest, Root};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Transfer<'copy, S> {
    source: &'copy S,
    origin: Option<&'copy Reference>,
    client: &'copy oci_client::Client,
    auth: &'copy RegistryAuth,
    target: &'copy Reference,
    held: Mutex<HashMap<Digest, Arc<OnceCell<()>>>>,
    uploads: Semaphore,
}

impl<'copy, S: Content> Transfer<'copy, S> {
    pub(crate) async fn new(source: &'copy S, origin: Option<&'copy Reference>, client: &'copy oci_client::Client, auth: &'copy RegistryAuth, target: &'copy Reference) -> Self {
        const UPLOADS: usize = 4;
        client.store_auth_if_needed(target.resolve_registry(), auth).await;
        Self { source, origin, client, auth, target, held: Mutex::default(), uploads: Semaphore::new(UPLOADS) }
    }

    pub(crate) async fn publish(&self, Root { digest: root, bytes, manifest }: Root) -> Result<Digest, RegistryError> {
        if let Some(expected) = self.target.digest().filter(|expected| *expected != root.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&self.target.whole(), expected)?, found: root });
        }
        if !self.holds(&root).await? {
            self.children(&manifest).await?;
        }
        let target = match (self.target.tag(), self.target.digest()) {
            (Some(tag), Some(_)) => Reference::with_tag(self.target.registry().to_owned(), self.target.repository().to_owned(), tag.to_owned()),
            (None, Some(_)) => by_digest(self.target, &root),
            _ => self.target.clone(),
        };
        self.put(&target, &manifest.media_type(), bytes).await
    }

    pub(crate) fn manifest<'part>(&'part self, descriptor: &'part Descriptor) -> BoxFuture<'part, Result<(), RegistryError>> {
        async move {
            let id = descriptor.digest();
            if self.holds(id).await? {
                return Ok(());
            }
            let (bytes, manifest) = self.source.manifest(descriptor).await?;
            self.children(&manifest).await?;
            let found = self.put(&by_digest(self.target, id), descriptor.media_type(), bytes).await?;
            (*id == found).then_some(()).ok_or_else(|| RegistryError::Content { expected: id.clone(), found })
        }
        .boxed()
    }

    async fn children(&self, manifest: &Manifest) -> Result<(), RegistryError> {
        match manifest {
            Manifest::Image(image) => future::join_all(iter::chain([image.config()], image.layers()).map(|part| self.blob(part))).await,
            Manifest::Index(index) => future::join_all(index.manifests.iter().map(|entry| self.manifest(&entry.descriptor))).await,
        }
        .into_iter()
        .collect()
    }

    async fn holds(&self, id: &Digest) -> Result<bool, RegistryError> {
        let target = by_digest(self.target, id);
        match self.client.fetch_manifest_digest(&target, self.auth).await.map_err(|source| RegistryError::request(&target, source)) {
            Err(absent) if absent.is_missing() => Ok(false),
            found => found.map(|_| true),
        }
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
        let id = descriptor.digest().as_ref();
        let failed = |source| RegistryError::request(self.target, source);
        if self.client.blob_exists(self.target, id).await.map_err(failed)? {
            return Ok(());
        }
        if let Some(origin) = self.origin
            && self.client.mount_blob(self.target, origin, id).await.is_ok()
        {
            return Ok(());
        }
        match self.source.blob(descriptor).await {
            Err(_) if descriptor.urls().as_ref().is_some_and(|urls| !urls.is_empty()) => Ok(()),
            chunks => self.client.push_blob_stream(self.target, chunks?, id, Some(descriptor.size())).await.map(drop).map_err(failed),
        }
    }

    async fn put(&self, reference: &Reference, media_type: &MediaType, bytes: Bytes) -> Result<Digest, RegistryError> {
        let content = media_type.as_ref().parse().map_err(io::Error::other)?;
        let accepted = self.client.push_manifest_raw(reference, bytes, content).await.map_err(|source| RegistryError::request(reference, source))?;
        digest(&reference.whole(), &accepted.digest)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn by_digest(repository: &Reference, digest: &Digest) -> Reference {
    let digest = digest.to_string();
    Reference::with_tag_and_digest(repository.registry().to_owned(), repository.repository().to_owned(), digest.clone(), digest)
}
