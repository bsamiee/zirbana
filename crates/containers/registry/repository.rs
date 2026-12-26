#[cfg(feature = "layout")]
use std::fs::File;
use std::io;

use backon::{ExponentialBuilder, Retryable};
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
use crate::manifest::{BlobStream, ContentSource, ManifestDocument, decode_document};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Repository<'client> {
    pub(crate) reference: Reference,
    pub(crate) credential: Option<Credential>,
    pub(crate) client: oci_client::Client,
    pub(crate) requests: &'client Semaphore,
    pub(crate) uploads: &'client Semaphore,
    pub(crate) waits: bool,
}

impl Repository<'_> {
    pub(crate) fn pin(&self, digest: Digest) -> PinnedImage { PinnedImage::new(&self.reference, digest, self.credential.clone()) }

    pub(crate) fn at_digest(&self, id: &Digest) -> Reference { self.reference.clone_with_digest(id.to_string()) }

    async fn request<T, F: Future<Output = Result<T, OciDistributionError>>>(&self, target: &Reference, send: impl Fn() -> F) -> Result<T, RegistryError> {
        let _held = self.requests.acquire().await.map_err(io::Error::other)?;
        let attempt = async || {
            send().await.map_err(|source| match (RegistryError::Request { reference: target.whole(), source: Box::new(source) }) {
                refused if self.credential.is_none() && refused.is_unauthorized() => RegistryError::Unauthorized { reference: target.whole(), host: Host::from(target) },
                failed => failed,
            })
        };
        attempt.retry(ExponentialBuilder::default().with_jitter()).when(|failed| failed.is_transient() && (self.waits || !failed.is_rate_limited())).await
    }

    // --- [MANIFESTS]

    pub(crate) async fn manifest_digest(&self, target: &Reference) -> Result<Option<Digest>, RegistryError> {
        match self.request(target, || self.client.fetch_manifest_digest(target, &RegistryAuth::Anonymous)).await {
            Err(error) if error.is_missing_manifest() => Ok(None),
            Ok(reported) => digest(&target.whole(), target.digest().unwrap_or(&reported)).map(Some),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn read_manifest(&self, target: &Reference) -> Result<ManifestDocument, RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let (bytes, reported) = self.request(target, || self.client.pull_manifest_raw(target, &RegistryAuth::Anonymous, MEDIA_TYPES)).await?;
        ManifestDocument::decode(digest(&target.whole(), target.digest().unwrap_or(&reported))?, bytes)
    }

    pub(crate) async fn write_manifest(&self, tag: Option<&str>, document: &ManifestDocument) -> Result<(), RegistryError> {
        let media_type = document.media_type().as_ref().parse().map_err(io::Error::other)?;
        let target = tagged(&self.reference, tag.unwrap_or(document.digest.as_ref()));
        self.request(&target, || self.client.push_manifest_raw(&target, document.bytes.clone(), Clone::clone(&media_type))).await.map(drop)
    }

    // --- [REFERRERS]

    pub(crate) async fn index_referrers(&self, subject: &Digest, artifacts: &[Descriptor]) -> Result<(), RegistryError> {
        let current = self.referrers(subject, None).await?;
        let updated = current.iter().chain(artifacts).unique_by(|entry| entry.digest().as_ref()).cloned().collect::<Vec<_>>();
        if updated.len() == current.len() {
            return Ok(());
        }
        self.write_manifest(Some(&subject.as_ref().replace(':', "-")), &ManifestDocument::index(updated)?).await
    }

    // --- [BLOBS]

    pub(crate) async fn copy_blob(&self, descriptor: &Descriptor, source: &impl ContentSource, origin: Option<&Reference>) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        let target = self.at_digest(id);
        match (self.request(&target, || self.client.blob_exists(&self.reference, id.as_ref())).await?, origin) {
            (true, _) => Ok(()),
            (false, Some(from)) if self.request(&target, || self.client.mount_blob(&self.reference, from, id.as_ref())).await.is_ok() => Ok(()),
            (false, _) => {
                let _upload = self.uploads.acquire().await.map_err(io::Error::other)?;
                let send = async || {
                    let content = source.blob(id).await.map_err(io::Error::other)?.map_err(|broken| OciDistributionError::TransportError(broken.into()));
                    self.client.push_blob_stream(&self.reference, content, id.as_ref(), Some(descriptor.size())).await
                };
                self.request(&target, send).await.map(drop)
            }
        }
    }

    #[cfg(feature = "layout")]
    pub(crate) async fn download_blob(&self, descriptor: &Descriptor) -> Result<File, RegistryError> {
        let save = async || {
            let mut file = tokio::fs::File::from_std(tokio::task::spawn_blocking(tempfile::tempfile).await.map_err(io::Error::from)??);
            self.client.pull_blob(&self.reference, descriptor.digest().as_ref(), &mut file).await?;
            Ok(file.into_std().await)
        };
        self.request(&self.at_digest(descriptor.digest()), save).await
    }
}

impl ContentSource for Repository<'_> {
    fn reference(&self) -> Option<&Reference> { Some(&self.reference) }

    async fn manifest(&self, id: &Digest) -> Result<ManifestDocument, RegistryError> { self.read_manifest(&self.at_digest(id)).await }

    async fn bytes(&self, id: &Digest) -> Result<Vec<u8>, RegistryError> {
        self.request(&self.at_digest(id), async || {
            let mut bytes = Vec::new();
            self.client.pull_blob(&self.reference, id.as_ref(), &mut bytes).await?;
            Ok(bytes)
        })
        .await
    }

    async fn blob(&self, id: &Digest) -> Result<BlobStream, RegistryError> {
        let target = self.at_digest(id);
        let chunks = self.request(&target, || self.client.pull_blob_stream(&self.reference, id.as_ref())).await?;
        let named = move |broken: io::Error| RegistryError::Request { reference: target.whole(), source: Box::new(OciDistributionError::TransportError(broken.into())) };
        Ok(chunks.map_err(named).boxed())
    }

    async fn referrers(&self, subject: &Digest, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        let target = self.at_digest(subject);
        let listed = self.request(&target, || self.client.pull_referrers(&target, artifact_type)).await?;
        decode_document(subject.as_ref(), &serde_json::to_vec(&listed.manifests).map_err(io::Error::from)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn tagged(repository: &Reference, tag: &str) -> Reference { Reference::with_tag(repository.registry().to_owned(), repository.repository().to_owned(), tag.to_owned()) }
