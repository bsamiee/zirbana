use core::future::ready;
use core::time::Duration;
#[cfg(feature = "layout")]
use std::fs::File;
use std::io;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use oci_client::client::LayerDescriptor;
use oci_client::errors::{DigestError, OciDistributionError};
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, ImageIndex, MediaType};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::client::PinnedImage;
use crate::credentials::{Host, HostCredential};
use crate::errors::{RegistryError, digest};
use crate::index::{Chunks, Content, Document, Manifest, decode_document};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Repository<'client> {
    pub(crate) reference: Reference,
    pub(crate) credential: Option<HostCredential>,
    client: oci_client::Client,
    auth: RegistryAuth,
    requests: &'client Arc<Semaphore>,
}

impl<'client> Repository<'client> {
    pub(crate) async fn new(client: oci_client::Client, reference: Reference, credential: Option<HostCredential>, requests: &'client Arc<Semaphore>) -> Self {
        let auth = credential.as_ref().map_or(RegistryAuth::Anonymous, |held| (&held.credential).into());
        client.store_auth_if_needed(reference.resolve_registry(), &auth).await;
        Self { reference, credential, client, auth, requests }
    }

    pub(crate) fn pinned(&self, digest: Digest) -> PinnedImage { PinnedImage::new(&self.reference, digest, self.credential.clone()) }

    pub(crate) fn at(&self, id: &Digest) -> Reference { digested(&self.reference, id) }

    pub(crate) fn tagged(&self, tag: &str) -> Reference { tagged(&self.reference, tag) }

    async fn request<T, F: Future<Output = Result<T, OciDistributionError>>>(&self, target: &Reference, send: impl Fn() -> F) -> Result<(T, OwnedSemaphorePermit), RegistryError> {
        const UNTIL_SIGN_IN_OR_MIRROR: Duration = Duration::from_secs(2);
        let attempt = async || {
            let permit = Arc::clone(self.requests).acquire_owned().await.map_err(io::Error::other)?;
            send().await.map(|answer| (answer, permit)).map_err(|source| self.failed(target, source))
        };
        let wait = |failed: &RegistryError, planned: Option<Duration>| planned.filter(|wait| self.credential.is_some() || !failed.is_rate_limited() || *wait < UNTIL_SIGN_IN_OR_MIRROR);
        attempt.retry(ExponentialBuilder::default().with_jitter()).when(RegistryError::is_transient).adjust(wait).await
    }

    fn failed(&self, target: &Reference, source: OciDistributionError) -> RegistryError {
        let failed = RegistryError::Request { reference: target.whole(), source: Box::new(source) };
        if self.credential.is_none() && failed.is_unauthorized() { RegistryError::Unauthorized { reference: target.whole(), host: Host::from(target) } } else { failed }
    }

    // --- [MANIFESTS]

    pub(crate) async fn tags(&self) -> Result<Vec<String>, RegistryError> {
        let (listed, _) = self.request(&self.reference, || self.client.list_tags(&self.reference, &self.auth, None, None)).await?;
        Ok(listed.tags)
    }

    pub(crate) async fn identify(&self, target: &Reference) -> Result<Digest, RegistryError> {
        let (found, _) = self.request(target, || self.client.fetch_manifest_digest(target, &self.auth)).await?;
        digest(&target.whole(), &found)
    }

    pub(crate) async fn holds(&self, id: &Digest) -> Result<bool, RegistryError> {
        match self.identify(&self.at(id)).await {
            Err(absent) if absent.is_missing() => Ok(false),
            found => found.map(|_| true),
        }
    }

    pub(crate) async fn read(&self, target: &Reference) -> Result<Document, RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let ((bytes, reported), _) = self.request(target, || self.client.pull_manifest_raw(target, &self.auth, MEDIA_TYPES)).await?;
        Document::decode(digest(&target.whole(), target.digest().unwrap_or(&reported))?, bytes)
    }

    pub(crate) async fn write(&self, target: &Reference, document: &Document) -> Result<(), RegistryError> {
        let content = document.media_type().as_ref().parse().map_err(io::Error::other)?;
        let address = self.tagged(target.digest().or_else(|| target.tag()).unwrap_or_default());
        self.request(target, || self.client.push_manifest_raw(&address, document.bytes.clone(), Clone::clone(&content))).await.map(drop)
    }

    // --- [REFERRERS]

    pub(crate) async fn referrers(&self, subject: &Digest, artifact_type: Option<&str>) -> Result<ImageIndex, RegistryError> {
        let target = self.at(subject);
        let (listed, _) = self.request(&target, || self.client.pull_referrers(&target, artifact_type)).await?;
        decode_document(subject.as_ref(), &serde_json::to_vec(&listed).map_err(io::Error::from)?)
    }

    pub(crate) async fn refer(&self, subject: &Digest, artifacts: &[Descriptor]) -> Result<(), RegistryError> {
        let mut index = self.referrers(subject, None).await?;
        let listed = index.manifests().iter().chain(artifacts).unique_by(|entry| entry.digest().as_ref()).cloned().collect::<Vec<_>>();
        if listed.len() == index.manifests().len() {
            return Ok(());
        }
        index.set_media_type(Some(MediaType::ImageIndex)).set_manifests(listed);
        self.write(&self.tagged(&subject.to_string().replace(':', "-")), &Document::new(Manifest::Index(Box::new(index)))?).await
    }

    // --- [BLOBS]

    pub(crate) async fn holds_blob(&self, id: &Digest) -> Result<bool, RegistryError> {
        let (is_held, _) = self.request(&self.at(id), || self.client.blob_exists(&self.reference, id.as_ref())).await?;
        Ok(is_held)
    }

    pub(crate) async fn mount(&self, origin: &Reference, id: &Digest) -> Result<bool, RegistryError> {
        match self.request(&self.at(id), || self.client.mount_blob(&self.reference, origin, id.as_ref())).await {
            Err(refused) if !refused.is_transient() => Ok(false),
            answered => answered.map(|_| true),
        }
    }

    pub(crate) async fn upload(&self, descriptor: &Descriptor, source: &impl Content) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        let send = async || match source.blob(descriptor).await {
            Ok(chunks) => {
                let body = chunks.map_err(|broken| OciDistributionError::TransportError(broken.into()));
                self.client.push_blob_stream(&self.reference, body, id.as_ref(), Some(descriptor.size())).await.map(|_| Ok(()))
            }
            Err(_) if descriptor.urls().as_ref().is_some_and(|urls| !urls.is_empty()) => Ok(Ok(())),
            Err(unread) => Ok(Err(unread)),
        };
        self.request(&self.at(id), send).await?.0
    }

    #[cfg(feature = "layout")]
    pub(crate) async fn fetch(&self, descriptor: &Descriptor) -> Result<File, RegistryError> {
        let layer = LayerDescriptor { digest: descriptor.digest().as_ref(), urls: descriptor.urls() };
        let save = async || {
            let held = tempfile::tempfile()?;
            let written = tokio::fs::File::from_std(held.try_clone()?);
            self.client.pull_blob(&self.reference, &layer, written).await.map(|()| held)
        };
        let (held, _) = self.request(&self.at(descriptor.digest()), save).await?;
        Ok(held)
    }
}

impl Content for Repository<'_> {
    async fn stored(&self, descriptor: &Descriptor) -> Result<Document, RegistryError> { self.read(&self.at(descriptor.digest())).await }

    async fn stream(&self, descriptor: &Descriptor) -> Result<Chunks, RegistryError> {
        let (target, layer) = (self.at(descriptor.digest()), LayerDescriptor { digest: descriptor.digest().as_ref(), urls: descriptor.urls() });
        let (chunks, permit) = self.request(&target, || self.client.pull_blob_stream(&self.reference, &layer)).await?;
        let named = move |broken: io::Error| {
            let source = broken.downcast::<DigestError>().map_or_else(|unread| OciDistributionError::TransportError(unread.into()), OciDistributionError::from);
            RegistryError::Request { reference: target.whole(), source: Box::new(source) }
        };
        Ok(chunks.map_err(named).scan(permit, |_, chunk| ready(Some(chunk))).boxed())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn tagged(repository: &Reference, tag: &str) -> Reference { Reference::with_tag(repository.registry().to_owned(), repository.repository().to_owned(), tag.to_owned()) }

#[must_use]
pub fn digested(repository: &Reference, digest: &Digest) -> Reference { repository.clone_with_digest(digest.to_string()) }
