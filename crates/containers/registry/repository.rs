use core::time::Duration;
#[cfg(feature = "layout")]
use std::fs::File;
use std::{io, sync::Arc, sync::nonpoison::Mutex};

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use http::HeaderValue;
use itertools::Itertools;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};

use crate::client::Client;
use crate::connection::{Document, READ_TIMEOUT};
use crate::content::{BlobStream, ContentSource};
use crate::credentials::{Credential, Host};
use crate::errors::{Refusal, RegistryError, digest};
use crate::manifest::{ManifestDocument, decode};
use crate::reference::{PinnedImage, tagged};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Repository<'client> {
    pub(crate) reference: Reference,
    client: &'client Client,
    credential: Mutex<Option<Credential>>,
}

impl<'client> Repository<'client> {
    pub(crate) const fn source(client: &'client Client, reference: Reference, credential: Option<Credential>) -> Self { Self { reference, client, credential: Mutex::new(credential) } }

    pub(crate) async fn target(client: &'client Client, reference: Reference) -> Result<Self, RegistryError> {
        let credential = client.login(&Host::from(&reference), None).await?;
        Ok(Self::source(client, reference, credential))
    }

    pub(crate) fn pin(&self, digest: Digest) -> PinnedImage { PinnedImage::new(&self.reference, digest, self.credential.lock().clone()) }

    pub(crate) fn at_digest(&self, id: &Digest) -> Reference { self.reference.clone_with_digest(id.to_string()) }

    // --- [REQUESTS]

    async fn request<T, F: Future<Output = Result<T, OciDistributionError>>>(&self, target: &Reference, send: impl Fn(oci_client::Client, Reference) -> F) -> Result<T, RegistryError> {
        self.request_within(Some(READ_TIMEOUT), target, send).await
    }

    async fn request_within<T, F: Future<Output = Result<T, OciDistributionError>>>(
        &self,
        read_timeout: Option<Duration>,
        target: &Reference,
        send: impl Fn(oci_client::Client, Reference) -> F,
    ) -> Result<T, RegistryError> {
        let host = Host::from(target);
        let (mut session, mut sign_ins) = (self.client.session(&host, self.credential.lock().clone(), read_timeout), 0);
        loop {
            let transport = self.client.transport(&host, &session)?;
            let authorization = session.credential.as_ref().map_or(RegistryAuth::Anonymous, Into::into);
            transport.store_auth_if_needed(target.resolve_registry(), &authorization).await;
            let attempt = async || {
                let _permit = self.client.requests.acquire().await.map_err(io::Error::other)?;
                Box::pin(send(transport.clone(), target.clone())).await.map_err(|source| match (Refusal::from(&source), &session.credential) {
                    (Refusal::Unauthorized, None) => RegistryError::Unauthorized { reference: target.whole(), host: host.clone(), source: Box::new(source) },
                    _ => RegistryError::Request { reference: target.whole(), source: Box::new(source) },
                })
            };
            let passes = |failure: &RegistryError| match failure.refusal() {
                Some(Refusal::Interrupted) => true,
                Some(Refusal::RateLimited) => sign_ins > 0 || session.credential.is_some(),
                Some(Refusal::Unauthorized | Refusal::MissingManifest | Refusal::UntrustedTokenService | Refusal::Rejected) | None => false,
            };
            let answer = attempt.retry(ExponentialBuilder::default().with_jitter()).when(passes).await;
            match answer {
                Ok(answer) => break Ok(answer),
                Err(failure) => (session, sign_ins) = self.client.recover(&host, session, sign_ins, failure).await?,
            }
            self.credential.lock().clone_from(&session.credential);
        }
    }

    async fn content<T, F: Future<Output = Result<T, OciDistributionError>>>(&self, id: &Digest, send: impl Fn(oci_client::Client, Reference) -> F) -> Result<T, RegistryError> {
        match (self.request(&self.at_digest(id), &send).await, self.pin(id.clone()).mirror()) {
            (Err(failure), Some(mirror)) if matches!(failure.refusal(), Some(Refusal::RateLimited | Refusal::Interrupted)) =>
                Repository::source(self.client, mirror.clone(), None).request(&mirror, send).await.map_err(|_| failure),
            (answer, _) => answer,
        }
    }

    async fn document<F: Future<Output = Result<Bytes, OciDistributionError>>>(&self, id: &Digest, send: impl Fn(oci_client::Client, Reference) -> F) -> Result<Bytes, RegistryError> {
        let document = Arc::clone(self.client.registries.lock().entry(Host::from(&self.reference)).or_default().documents.entry(self.at_digest(id)).or_default());
        let reading = async || {
            let bytes = self.content(id, send).await?;
            Ok::<_, RegistryError>(Document { bytes, credential: self.credential.lock().clone() })
        };
        let Document { bytes, credential } = document.get_or_try_init(reading).await?;
        if let Some(credential) = credential {
            self.credential.lock().get_or_insert_with(|| credential.clone());
        }
        Ok(bytes.clone())
    }

    // --- [MANIFESTS]

    pub(crate) async fn manifest_digest(&self, target: &Reference) -> Result<Digest, RegistryError> {
        let reported = self.request(target, async |client, image| client.fetch_manifest_digest(&image, &RegistryAuth::Anonymous).await).await?;
        digest(&target.whole(), target.digest().unwrap_or(&reported))
    }

    pub(crate) async fn find(&self, target: &Reference) -> Result<Option<Digest>, RegistryError> {
        match self.manifest_digest(target).await {
            Err(failure) if failure.refusal() == Some(Refusal::MissingManifest) => Ok(None),
            answer => answer.map(Some),
        }
    }

    pub(crate) async fn write_manifest(&self, tag: Option<&str>, document: &ManifestDocument) -> Result<(), RegistryError> {
        let media_type = document.media_type().as_ref().parse::<HeaderValue>().map_err(io::Error::other)?;
        let target = tagged(&self.reference, tag.unwrap_or(document.digest.as_ref()));
        self.request(&target, async |client, image| client.push_manifest_raw(&image, document.bytes.clone(), media_type.clone()).await).await.map(drop)
    }

    // --- [REFERRERS]

    pub(crate) async fn index_referrers(&self, subject: &Digest, artifacts: &[Descriptor]) -> Result<(), RegistryError> {
        let [_, ..] = artifacts else { return Ok(()) };
        let listed = self.referrers(subject, None).await?;
        let missing = artifacts.iter().filter(|artifact| listed.iter().all(|entry| entry.digest() != artifact.digest())).unique_by(|artifact| artifact.digest().as_ref()).cloned().collect::<Vec<_>>();
        match missing.as_slice() {
            [] => Ok(()),
            _ => self.write_manifest(Some(&subject.as_ref().replace(':', "-")), &ManifestDocument::index(listed.into_iter().chain(missing).collect())?).await,
        }
    }

    // --- [BLOBS]

    pub(crate) async fn copy_blob(&self, descriptor: &Descriptor, source: &impl ContentSource, origin: Option<&Reference>) -> Result<(), RegistryError> {
        let id = descriptor.digest();
        let target = self.at_digest(id);
        match (self.request(&target, async |client, image| client.blob_exists(&image, id.as_ref()).await).await?, origin) {
            (true, _) => Ok(()),
            (false, Some(origin)) if self.request(&target, async |client, image| client.mount_blob(&image, origin, id.as_ref()).await).await.is_ok() => Ok(()),
            (false, _) => {
                let _upload = self.client.uploads.acquire().await.map_err(io::Error::other)?;
                let uploading = self.request_within(None, &target, async |client, image| {
                    let content = source.blob(id).await.map_err(io::Error::other)?.map_err(|broken| OciDistributionError::TransportError(broken.into()));
                    client.push_blob_stream(&image, content, id.as_ref(), Some(descriptor.size())).await
                });
                uploading.await.map(drop)
            }
        }
    }

    #[cfg(feature = "layout")]
    pub(crate) async fn download_blob(&self, descriptor: &Descriptor) -> Result<File, RegistryError> {
        let id = descriptor.digest();
        let downloading = self.content(id, async |client, image| {
            let mut file = tokio::fs::File::from_std(tokio::task::spawn_blocking(tempfile::tempfile).await.map_err(io::Error::from)??);
            client.pull_blob(&image, id.as_ref(), &mut file).await?;
            Ok(file.into_std().await)
        });
        downloading.await
    }
}

impl ContentSource for Repository<'_> {
    fn repository(&self) -> Option<&Reference> { Some(&self.reference) }

    async fn manifest(&self, id: &Digest) -> Result<ManifestDocument, RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let reading = self.document(id, async |client, image| client.pull_manifest_raw(&image, &RegistryAuth::Anonymous, MEDIA_TYPES).await.map(|(bytes, _)| bytes));
        ManifestDocument::decode(id.clone(), reading.await?)
    }

    async fn referrers(&self, subject: &Digest, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        let index = self.request(&self.at_digest(subject), async |client, image| client.pull_referrers(&image, artifact_type).await).await?;
        decode(subject.as_ref(), &serde_json::to_vec(&index.manifests).map_err(io::Error::from)?)
    }

    async fn blob(&self, id: &Digest) -> Result<BlobStream, RegistryError> {
        let chunks = self.content(id, async |client, image| client.pull_blob_stream(&image, id.as_ref()).await).await?;
        let reference = self.at_digest(id).whole();
        let interrupted = move |broken: io::Error| RegistryError::Request { reference: reference.clone(), source: Box::new(OciDistributionError::TransportError(broken.into())) };
        Ok(chunks.map_err(interrupted).boxed())
    }

    async fn bytes(&self, id: &Digest) -> Result<Bytes, RegistryError> {
        let reading = self.document(id, async |client, image| {
            let mut bytes = Vec::new();
            client.pull_blob(&image, id.as_ref(), &mut bytes).await?;
            Ok(Bytes::from(bytes))
        });
        reading.await
    }
}
