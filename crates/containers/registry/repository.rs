#[cfg(feature = "layout")]
use std::fs::File;
use std::io;

use backon::{ExponentialBuilder, Retryable};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};
use tokio::sync::Semaphore;

use crate::client::PinnedImage;
use crate::credentials::{Credential, Host};
use crate::errors::{RegistryError, digest};
use crate::index::{Chunks, Content, Document, decode_document};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Repository<'client> {
    pub(crate) reference: Reference,
    pub(crate) credential: Option<Credential>,
    client: oci_client::Client,
    auth: RegistryAuth,
    requests: &'client Semaphore,
    pub(crate) waits: bool,
}

impl<'client> Repository<'client> {
    pub(crate) async fn new(client: oci_client::Client, reference: Reference, credential: Option<Credential>, requests: &'client Semaphore, waits: bool) -> Self {
        let auth = credential.as_ref().map_or(RegistryAuth::Anonymous, Into::into);
        client.store_auth_if_needed(reference.resolve_registry(), &auth).await;
        Self { reference, credential, client, auth, requests, waits }
    }

    pub(crate) fn pinned(&self, digest: Digest) -> PinnedImage { PinnedImage::new(&self.reference, digest, self.credential.clone()) }

    pub(crate) fn at(&self, id: &Digest) -> Reference { self.reference.clone_with_digest(id.to_string()) }

    async fn request<T, F: Future<Output = Result<T, OciDistributionError>>>(&self, target: &Reference, send: impl Fn() -> F) -> Result<T, RegistryError> {
        let _held = self.requests.acquire().await.map_err(io::Error::other)?;
        let attempt = async || send().await.map_err(|source| self.failed(target, source));
        attempt.retry(ExponentialBuilder::default().with_jitter()).when(|failed| failed.is_transient() && (self.waits || !failed.is_rate_limited())).await
    }

    fn failed(&self, target: &Reference, source: OciDistributionError) -> RegistryError {
        let failed = RegistryError::Request { reference: target.whole(), source: Box::new(source) };
        if self.credential.is_none() && failed.is_unauthorized() { RegistryError::Unauthorized { reference: target.whole(), host: Host::from(target) } } else { failed }
    }

    // --- [MANIFESTS]

    pub(crate) async fn identify(&self) -> Result<Digest, RegistryError> {
        let found = self.request(&self.reference, || self.client.fetch_manifest_digest(&self.reference, &self.auth)).await?;
        digest(&self.reference.whole(), &found)
    }

    pub(crate) async fn read(&self, target: &Reference) -> Result<Document, RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let (bytes, reported) = self.request(target, || self.client.pull_manifest_raw(target, &self.auth, MEDIA_TYPES)).await?;
        Document::decode(digest(&target.whole(), target.digest().unwrap_or(&reported))?, bytes)
    }

    pub(crate) async fn holds(&self, id: &Digest) -> Result<bool, RegistryError> {
        match self.read(&self.at(id)).await {
            Err(absent) if absent.is_missing() => Ok(false),
            found => found.map(|_| true),
        }
    }

    pub(crate) async fn write(&self, tag: Option<&str>, document: &Document) -> Result<(), RegistryError> {
        let content = document.media_type().as_ref().parse().map_err(io::Error::other)?;
        let target = tagged(&self.reference, tag.unwrap_or(document.digest.as_ref()));
        self.request(&target, || self.client.push_manifest_raw(&target, document.bytes.clone(), Clone::clone(&content))).await.map(drop)
    }

    // --- [REFERRERS]

    pub(crate) async fn refer(&self, subject: &Digest, artifacts: &[Descriptor]) -> Result<(), RegistryError> {
        let held = self.referrers(subject, None).await?;
        let listed = held.iter().chain(artifacts).unique_by(|entry| entry.digest().as_ref()).cloned().collect::<Vec<_>>();
        if listed.len() == held.len() {
            return Ok(());
        }
        self.write(Some(&subject.as_ref().replace(':', "-")), &Document::index(listed)?).await
    }

    // --- [BLOBS]

    pub(crate) async fn holds_blob(&self, origin: Option<&Reference>, id: &Digest) -> Result<bool, RegistryError> {
        let target = self.at(id);
        let mounting = origin.map(|from| self.request(&target, move || self.client.mount_blob(&self.reference, from, id.as_ref())));
        match OptionFuture::from(mounting).await {
            Some(Ok(())) => Ok(true),
            _ => self.request(&target, || self.client.blob_exists(&self.reference, id.as_ref())).await,
        }
    }

    pub(crate) async fn upload(&self, descriptor: &Descriptor, source: &impl Content) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        let send = async || {
            let content = source.blob(descriptor).await.map_err(io::Error::other)?.map_err(|broken| OciDistributionError::TransportError(broken.into()));
            self.client.push_blob_stream(&self.reference, content, id.as_ref(), Some(descriptor.size())).await
        };
        self.request(&self.at(id), send).await.map(drop)
    }

    #[cfg(feature = "layout")]
    pub(crate) async fn fetch(&self, descriptor: &Descriptor) -> Result<File, RegistryError> {
        let save = async || {
            let held = tempfile::tempfile()?;
            let written = tokio::fs::File::from_std(held.try_clone()?);
            self.client.pull_blob(&self.reference, descriptor.digest().as_ref(), written).await.map(|()| held)
        };
        self.request(&self.at(descriptor.digest()), save).await
    }
}

impl Content for Repository<'_> {
    async fn manifest(&self, descriptor: &Descriptor) -> Result<Document, RegistryError> { self.read(&self.at(descriptor.digest())).await }

    async fn blob(&self, descriptor: &Descriptor) -> Result<Chunks, RegistryError> {
        let target = self.at(descriptor.digest());
        let chunks = self.request(&target, || self.client.pull_blob_stream(&self.reference, descriptor.digest().as_ref())).await?;
        let named = move |broken: io::Error| RegistryError::Request { reference: target.whole(), source: Box::new(OciDistributionError::TransportError(broken.into())) };
        Ok(chunks.map_err(named).boxed())
    }

    async fn referrers(&self, subject: &Digest, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        let target = self.at(subject);
        let listed = self.request(&target, || self.client.pull_referrers(&target, artifact_type)).await?;
        decode_document(subject.as_ref(), &serde_json::to_vec(&listed.manifests).map_err(io::Error::from)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn tagged(repository: &Reference, tag: &str) -> Reference { Reference::with_tag(repository.registry().to_owned(), repository.repository().to_owned(), tag.to_owned()) }
