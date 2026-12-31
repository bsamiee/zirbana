use std::io::{self, ErrorKind};
use std::{collections::BTreeMap, collections::HashSet, sync::Arc};

use futures::{StreamExt, TryStreamExt};
use http::HeaderValue;
use itertools::Itertools;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, ImageIndexEntry, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, ImageManifest, MediaType};
use serde::de::DeserializeOwned;
#[cfg(feature = "layout")]
use {
    std::fs::File,
    tokio::{io::AsyncWriteExt, task},
};

use crate::connection::{Registry, repeated};
use crate::content::{BlobStream, Content, all, walk, waves};
use crate::credentials::{Credential, Host};
use crate::errors::RegistryError;
use crate::manifest::{Document, decode};
use crate::platforms;
use crate::reference::{PinnedImage, attachment_tags, digest, referrers_tag, tagged};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Repository {
    pub(crate) reference: Reference,
    pub(crate) registry: Arc<Registry>,
    mirror: Option<Box<Self>>,
    copy: Option<Box<Self>>,
    api: oci_client::Client,
}

impl Repository {
    pub(crate) fn new(registry: Arc<Registry>, reference: Reference, mirror: Option<Self>) -> Self {
        let api = registry.protocol(reference.repository());
        Self { reference, registry, mirror: mirror.map(Box::new), copy: None, api }
    }

    pub(crate) fn with_copy(self, copy: Option<Self>) -> Self { Self { copy: copy.map(Box::new), ..self } }

    pub(crate) fn pin(&self, digest: Digest) -> PinnedImage { PinnedImage::new(&self.reference, digest) }

    pub(crate) fn at_digest(&self, id: &Digest) -> Reference { self.reference.clone_with_digest(id.to_string()) }

    pub(crate) async fn reader(&self) -> Option<Credential> { self.registry.reader(self.reference.repository()).await }

    // --- [READING]

    pub(crate) async fn digest_of(&self, target: &Reference) -> Result<Digest, RegistryError> {
        let answered = repeated(async || self.api.fetch_manifest_digest(target, &RegistryAuth::Anonymous).await.map_err(RegistryError::refused(target))).await?;
        digest(&target.whole(), target.digest().unwrap_or(&answered))
    }

    pub(crate) async fn find(&self, target: &Reference) -> Result<Option<Digest>, RegistryError> {
        match self.digest_of(target).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
            answer => answer.map(Some),
        }
    }

    pub(crate) async fn tags(&self) -> Result<Vec<String>, RegistryError> {
        let listing = repeated(async || self.api.list_tags(&self.reference, &RegistryAuth::Anonymous, None, None).await.map_err(RegistryError::refused(&self.reference)));
        listing.await.map(|listed| listed.tags)
    }

    pub(crate) async fn referrers_of(&self, subject: &Digest, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        let target = self.at_digest(subject);
        let index = repeated(async || self.api.pull_referrers(&target, artifact_type).await.map_err(RegistryError::refused(&target))).await?;
        index.manifests.into_iter().map(descriptor).collect()
    }

    async fn mirrored<'read, T, F: Future<Output = Result<T, RegistryError>>>(&'read self, read: impl Fn(&'read Self) -> F) -> Result<T, RegistryError> {
        match (read(self).await, self.mirror.as_deref()) {
            (Err(failure), Some(mirror)) if matches!(failure.kind(), ErrorKind::Interrupted | ErrorKind::ResourceBusy | ErrorKind::Other) => read(mirror).await.map_err(|_| failure),
            (answer, _) => answer,
        }
    }

    async fn read_manifest(&self, id: &Digest) -> Result<Document, RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let target = self.at_digest(id);
        let (bytes, _) = self.api.pull_manifest_raw(&target, &RegistryAuth::Anonymous, MEDIA_TYPES).await.map_err(RegistryError::refused(&target))?;
        Document::decode(id.clone(), bytes)
    }

    async fn read_blob(&self, id: &Digest) -> Result<BlobStream, RegistryError> {
        let target = self.at_digest(id);
        let chunks = self.api.pull_blob_stream(&target, id.as_ref()).await.map_err(RegistryError::refused(&target))?;
        let broken =
            move |broken: io::Error| RegistryError::refused(&target)(broken.downcast().map_or_else(|broken| OciDistributionError::TransportError(broken.into()), OciDistributionError::DigestError));
        Ok(chunks.map_err(broken).boxed())
    }

    pub(crate) async fn configuration<C: DeserializeOwned>(&self, manifest: &ImageManifest) -> Result<C, RegistryError> {
        let config = manifest.config().digest();
        decode(config.as_ref(), &self.bytes(config).await?)
    }

    #[cfg(feature = "layout")]
    pub(crate) async fn download(&self, id: &Digest) -> Result<File, RegistryError> {
        let downloading = repeated(async || {
            let file = task::spawn_blocking(tempfile::tempfile).await.map_err(io::Error::from)??;
            let writing = self.blob(id).await?.try_fold(tokio::fs::File::from_std(file), async |mut file, chunk| {
                file.write_all(&chunk).await?;
                Ok::<_, RegistryError>(file)
            });
            let mut file = writing.await?;
            file.flush().await?;
            Ok(file.into_std().await)
        });
        downloading.await
    }

    // --- [WRITING]

    pub(crate) async fn write(&self, name: &str, document: &Document) -> Result<(), RegistryError> {
        let (target, media_type) = (tagged(&self.reference, name), document.media_type().as_ref().parse::<HeaderValue>().map_err(io::Error::other)?);
        let writing = repeated(async || self.api.push_manifest_raw(&target, document.bytes.clone(), media_type.clone()).await.map_err(RegistryError::refused(&target)));
        writing.await.map(drop)
    }

    pub(crate) async fn write_name(&self, document: &Document) -> Result<PinnedImage, RegistryError> {
        self.write(self.reference.tag().unwrap_or_else(|| document.digest.digest()), document).await?;
        Ok(self.pin(document.digest.clone()))
    }

    pub(crate) async fn copy_blob(&self, part: &Descriptor, source: &impl Content) -> Result<(), RegistryError> {
        let target = self.at_digest(part.digest());
        repeated(async || self.upload(&target, part, source).await.map_err(RegistryError::refused(&target))).await
    }

    async fn upload(&self, target: &Reference, part: &Descriptor, source: &impl Content) -> Result<(), OciDistributionError> {
        let id = part.digest().as_ref();
        let is_held = match (self.api.blob_exists(target, id).await?, source.mount_source(&self.registry.host)) {
            (false, Some(origin)) => self.api.mount_blob(target, origin, id).await.is_ok(),
            (is_held, _) => is_held,
        };
        if !is_held {
            let _upload = self.registry.uploads.acquire().await.map_err(io::Error::other)?;
            let broken = |failure: RegistryError| OciDistributionError::TransportError(failure.into());
            let content = source.blob(part.digest()).await.map_err(broken)?.map_err(broken);
            self.api.push_blob_stream(target, content, id, Some(part.size())).await?;
        }
        Ok(())
    }

    pub(crate) async fn index_referrers(&self, subject: &Digest, artifacts: Vec<Descriptor>) -> Result<(), RegistryError> {
        if artifacts.is_empty() || self.registry.indexes_referrers() {
            return Ok(());
        }
        let listed = self.referrers_of(subject, None).await?;
        let entries = listed.iter().cloned().chain(artifacts).unique_by(|entry| entry.digest().clone()).collect::<Vec<_>>();
        if entries.len() == listed.len() {
            return Ok(());
        }
        self.write(&referrers_tag(subject), &Document::index(entries, BTreeMap::new())?).await
    }

    // --- [COPYING]

    pub(crate) async fn receive(&self, source: &impl Content, image: &Digest) -> Result<PinnedImage, RegistryError> {
        if let Some(expected) = self.reference.digest().filter(|&expected| expected != image.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&self.reference.whole(), expected)?, found: image.clone() });
        }
        let root = source.manifest(image).await?;
        let walking = walk(HashSet::from([image.clone()]), async |id: Digest| {
            let (document, referrers, attachments) = (source.manifest(&id).await?, source.referrers(&id).await?, source.attachments(&id).await?);
            let next = document.manifest.children().iter().chain(&referrers).map(Descriptor::digest).chain(attachments.iter().map(|(_, id)| id)).cloned().collect();
            Ok(((document, referrers, attachments), next))
        });
        let (nodes, absent) = walking.await?;
        absent.into_values().next().map_or(Ok(()), Err)?;

        let held = all(nodes.keys().map(async |id| self.find(&self.at_digest(id)).await)).await?.into_iter().flatten().collect::<HashSet<_>>();
        let is_absent = |document: &&Document| !held.contains(&document.digest);
        let blobs = nodes.values().map(|(document, ..)| document).filter(is_absent).flat_map(|document| document.manifest.blobs()).unique_by(|blob| blob.digest());
        all(blobs.map(|blob| self.copy_blob(blob, source))).await?;
        for wave in waves(&nodes, |(document, ..)| document.manifest.named()).into_iter().rev() {
            all(wave.into_iter().map(|(document, ..)| document).filter(is_absent).map(|document| self.write(document.digest.as_ref(), document))).await?;
        }

        let children = nodes.values().flat_map(|(document, ..)| document.manifest.children()).map(Descriptor::digest).collect::<HashSet<_>>();
        let attached = nodes.iter().map(|(id, (_, referrers, _))| (id, referrers.iter().filter(|artifact| !children.contains(artifact.digest())).cloned().collect()));
        all(attached.map(|(subject, artifacts)| self.index_referrers(subject, artifacts))).await?;
        let named = nodes.values().flat_map(|(.., attachments)| attachments).filter_map(|(tag, id)| Some((tag, &nodes.get(id)?.0)));
        let naming = named.map(async |(tag, document)| match self.find(&tagged(&self.reference, tag)).await? {
            Some(_) => Ok(()),
            None => self.write(tag, document).await,
        });
        all(naming).await?;
        self.write_name(&root).await
    }
}

impl Content for Repository {
    async fn manifest(&self, id: &Digest) -> Result<Document, RegistryError> {
        let published = repeated(async || self.mirrored(|registry| registry.read_manifest(id)).await).await;
        match (published, self.copy.as_deref()) {
            (Err(failure), Some(copy)) => repeated(async || copy.read_manifest(id).await).await.map_err(|_| failure),
            (published, _) => published,
        }
    }

    async fn referrers(&self, subject: &Digest) -> Result<Vec<Descriptor>, RegistryError> { self.referrers_of(subject, None).await }

    async fn attachments(&self, subject: &Digest) -> Result<Vec<(String, Digest)>, RegistryError> {
        let looking = attachment_tags(subject).map(async |tag| Ok(self.find(&tagged(&self.reference, &tag)).await?.map(|id| (tag, id))));
        Ok(all(looking).await?.into_iter().flatten().collect())
    }

    async fn blob(&self, id: &Digest) -> Result<BlobStream, RegistryError> {
        match (self.mirrored(|registry| registry.read_blob(id)).await, self.copy.as_deref()) {
            (Err(failure), Some(copy)) => copy.read_blob(id).await.map_err(|_| failure),
            (published, _) => published,
        }
    }

    fn mount_source(&self, host: &Host) -> Option<&Reference> { (self.registry.host == *host).then_some(&self.reference) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn descriptor(entry: ImageIndexEntry) -> Result<Descriptor, RegistryError> {
    let digest = entry.digest.parse::<Digest>().map_err(|source| RegistryError::Digest { subject: entry.media_type.clone(), found: entry.digest.clone(), source })?;
    let mut descriptor = Descriptor::new(MediaType::from(entry.media_type.as_str()), u64::try_from(entry.size).map_err(io::Error::other)?, digest);
    descriptor
        .set_platform(entry.platform.map(platforms::of_entry))
        .set_annotations(entry.annotations.map(|annotations| annotations.into_iter().collect()))
        .set_artifact_type(entry.artifact_type.map(|kind| MediaType::from(kind.as_str())));
    Ok(descriptor)
}
