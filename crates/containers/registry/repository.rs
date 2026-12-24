use std::io;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use oci_client::client::LayerDescriptor;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, ImageIndex, MediaType};
use tokio::sync::Semaphore;

use crate::client::PinnedImage;
use crate::credentials::{Host, HostCredential};
use crate::errors::{RegistryError, digest, is_rate_limited};
use crate::index::{Chunks, Content, Document, Manifest, decode};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Repository<'client> {
    pub(crate) client: oci_client::Client,
    pub(crate) reference: Reference,
    pub(crate) credential: Option<HostCredential>,
    auth: RegistryAuth,
    requests: &'client Semaphore,
}

impl<'client> Repository<'client> {
    pub(crate) async fn new(client: oci_client::Client, reference: Reference, credential: Option<HostCredential>, requests: &'client Semaphore) -> Self {
        let auth = credential.as_ref().map_or(RegistryAuth::Anonymous, |held| (&held.credential).into());
        client.store_auth_if_needed(reference.resolve_registry(), &auth).await;
        Self { client, reference, credential, auth, requests }
    }

    pub(crate) fn pinned(&self, digest: Digest) -> PinnedImage { PinnedImage::new(&self.reference, digest, self.credential.clone()) }

    pub(crate) fn failed(&self, target: &Reference, source: OciDistributionError) -> RegistryError {
        let (reference, source) = (target.whole(), Box::new(source));
        let failed = RegistryError::Request { reference, source };
        if self.credential.is_none() && failed.is_unauthorized() { RegistryError::Unauthorized { reference: target.whole(), host: Host::from(target) } } else { failed }
    }

    pub(crate) fn at(&self, id: &Digest) -> Reference {
        let id = id.to_string();
        Reference::with_tag_and_digest(self.reference.registry().to_owned(), self.reference.repository().to_owned(), id.clone(), id)
    }

    pub(crate) fn tagged(&self, tag: String) -> Reference { Reference::with_tag(self.reference.registry().to_owned(), self.reference.repository().to_owned(), tag) }

    pub(crate) async fn tags(&self) -> Result<Vec<String>, RegistryError> {
        Ok(self.client.list_tags(&self.reference, &self.auth, None, None).await.map_err(|source| self.failed(&self.reference, source))?.tags)
    }

    pub(crate) async fn read(&self, target: &Reference) -> Result<Document, RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let _permit = self.requests.acquire().await.map_err(io::Error::other)?;
        let pulling = (|| self.client.pull_manifest_raw(target, &self.auth, MEDIA_TYPES)).retry(ExponentialBuilder::default().with_jitter()).when(is_rate_limited);
        let (bytes, reported) = pulling.await.map_err(|source| self.failed(target, source))?;
        Document::decode(digest(&target.whole(), target.digest().unwrap_or(&reported))?, bytes)
    }

    pub(crate) async fn holds(&self, id: &Digest) -> Result<bool, RegistryError> {
        let target = self.at(id);
        match self.client.fetch_manifest_digest(&target, &self.auth).await.map_err(|source| self.failed(&target, source)) {
            Err(absent) if absent.is_missing() => Ok(false),
            found => found.map(|_| true),
        }
    }

    pub(crate) async fn write(&self, target: &Reference, document: &Document) -> Result<(), RegistryError> {
        let content = document.media_type().as_ref().parse().map_err(io::Error::other)?;
        let written = self.client.push_manifest_raw(target, document.bytes.clone(), content).await.map_err(|source| self.failed(target, source))?;
        let found = digest(&target.whole(), &written.digest)?;
        (found == document.digest).then_some(()).ok_or_else(|| RegistryError::Content { expected: document.digest.clone(), found })
    }

    pub(crate) async fn referrers(&self, subject: &Digest, artifact_type: Option<&str>) -> Result<ImageIndex, RegistryError> {
        let listed = self.client.pull_referrers(&self.at(subject), artifact_type).await.map_err(|source| self.failed(&self.reference, source))?;
        decode(subject.as_ref(), &serde_json::to_vec(&listed).map_err(io::Error::from)?)
    }

    pub(crate) async fn refer(&self, subject: &Digest, artifacts: &[Descriptor]) -> Result<(), RegistryError> {
        let mut index = self.referrers(subject, None).await?;
        let listed = index.manifests().iter().chain(artifacts).unique_by(|entry| entry.digest().as_ref()).cloned().collect::<Vec<_>>();
        if listed.len() == index.manifests().len() {
            return Ok(());
        }
        index.set_media_type(Some(MediaType::ImageIndex)).set_manifests(listed);
        self.write(&self.tagged(subject.to_string().replace(':', "-")), &Document::new(Manifest::Index(Box::new(index)))?).await
    }
}

impl Content for Repository<'_> {
    async fn stored(&self, descriptor: &Descriptor) -> Result<Document, RegistryError> { self.read(&self.at(descriptor.digest())).await }

    async fn stream(&self, descriptor: &Descriptor) -> Result<Chunks, RegistryError> {
        let _permit = self.requests.acquire().await.map_err(io::Error::other)?;
        let layer = LayerDescriptor { digest: descriptor.digest().as_ref(), urls: descriptor.urls() };
        let chunks = self.client.pull_blob_stream(&self.reference, &layer).await.map_err(|source| self.failed(&self.reference, source))?;
        Ok(chunks.map_err(OciDistributionError::from).boxed())
    }
}
