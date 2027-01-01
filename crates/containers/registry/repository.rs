use std::collections::HashSet;
#[cfg(feature = "layout")]
use std::fs::File;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, future};
use http::HeaderValue;
use itertools::Itertools;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest};
use serde::de::DeserializeOwned;
#[cfg(feature = "layout")]
use tokio::{io::AsyncWriteExt, task};

use crate::connection::{Registry, repeated};
use crate::content::{BlobStream, Content, StandIn, all, first_of, walk, waves};
use crate::credentials::Host;
use crate::errors::RegistryError;
use crate::manifest::{Contents, Document, decode};
use crate::reference::{PinnedImage, attachment_tags, digest, referrers_tag, tagged};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Repository {
    pub(crate) reference: Reference,
    pub(crate) registry: Arc<Registry>,
    others: Vec<(StandIn, Self)>,
    api: oci_client::Client,
}

impl Repository {
    pub(crate) fn new(registry: Arc<Registry>, reference: Reference) -> Self {
        let api = registry.protocol(reference.repository());
        Self { reference, registry, others: Vec::new(), api }
    }

    pub(crate) fn or(self, others: Vec<(StandIn, Self)>) -> Self { Self { others, ..self } }

    pub(crate) fn at_digest(&self, id: &Digest) -> Reference { self.reference.clone_with_digest(id.to_string()) }

    fn others(&self) -> Vec<(StandIn, &Self)> { self.others.iter().map(|(place, other)| (*place, other)).collect() }

    // --- [READING]

    pub(crate) async fn pinned(&self, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let answered = repeated(async || self.api.fetch_manifest_digest(target, &RegistryAuth::Anonymous).await.map_err(RegistryError::refused(target))).await?;
        Ok(PinnedImage::new(target, digest(&target.whole(), target.digest().unwrap_or(&answered))?))
    }

    pub(crate) async fn find(&self, target: &Reference) -> Result<Option<PinnedImage>, RegistryError> {
        match self.pinned(target).await {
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
        let index = Document::decode(subject.clone(), serde_json::to_vec(&index).map_err(io::Error::from)?.into())?;
        Ok(index.manifest.contents.children().to_vec())
    }

    pub(crate) async fn configuration<C: DeserializeOwned>(&self, config: &Descriptor) -> Result<C, RegistryError> { decode(config.digest().as_ref(), &self.bytes(config.digest()).await?) }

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

    // --- [WRITING]

    pub(crate) async fn write(&self, name: &str, document: &Document) -> Result<(), RegistryError> {
        let (target, media_type) = (tagged(&self.reference, name), document.media_type().as_ref().parse::<HeaderValue>().map_err(io::Error::other)?);
        let writing = repeated(async || self.api.push_manifest_raw(&target, document.bytes.clone(), media_type.clone()).await.map_err(RegistryError::refused(&target)));
        writing.await.map(drop)
    }

    pub(crate) async fn write_name(&self, document: &Document) -> Result<PinnedImage, RegistryError> {
        self.write(self.reference.tag().unwrap_or_else(|| document.digest.digest()), document).await?;
        Ok(PinnedImage::new(&self.reference, document.digest.clone()))
    }

    pub(crate) async fn copy_blob(&self, part: &Descriptor, source: &impl Content) -> Result<(), RegistryError> {
        let target = self.at_digest(part.digest());
        repeated(async || self.upload(&target, part, source).await.map_err(RegistryError::refused(&target))).await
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
        self.write(&referrers_tag(subject), &Document::encode(Contents::Index { manifests: entries }.into())?).await
    }

    pub(crate) async fn receive(&self, source: &impl Content, image: &Digest) -> Result<PinnedImage, RegistryError> {
        if let Some(expected) = self.reference.digest().filter(|&expected| expected != image.as_ref()) {
            return Err(RegistryError::Content { expected: digest(&self.reference.whole(), expected)?, found: image.clone() });
        }
        let walking = walk(HashSet::from([image.clone()]), async |id: Digest| {
            let (document, referrers, attachments) = future::join3(source.manifest(&id), source.referrers(&id), source.attachments(&id)).await;
            let (document, referrers, attachments) = (document?, referrers?, attachments?);
            let children = document.manifest.contents.children().iter().chain(&referrers).map(Descriptor::digest);
            let next = children.chain(attachments.iter().map(|(_, id)| id)).cloned().collect();
            Ok(((document, referrers, attachments), next))
        });
        let nodes = walking.await?;

        let held = all(nodes.keys().map(async |id| self.find(&self.at_digest(id)).await)).await?.into_iter().flatten().map(|image| image.digest).collect::<HashSet<_>>();
        let is_absent = |document: &&Document| !held.contains(&document.digest);
        let blobs = nodes.values().map(|(document, ..)| document).filter(is_absent).flat_map(|document| document.manifest.contents.blobs()).unique_by(|blob| blob.digest());
        all(blobs.map(|blob| self.copy_blob(blob, source))).await?;
        for wave in waves(&nodes, |(document, ..)| document.manifest.named()).into_iter().rev() {
            all(wave.into_iter().map(|(document, ..)| document).filter(is_absent).map(|document| self.write(document.digest.as_ref(), document))).await?;
        }

        let children = nodes.values().flat_map(|(document, ..)| document.manifest.contents.children()).map(Descriptor::digest).collect::<HashSet<_>>();
        let attached = nodes.iter().map(|(id, (_, referrers, _))| (id, referrers.iter().filter(|artifact| !children.contains(artifact.digest())).cloned().collect()));
        all(attached.map(|(subject, artifacts)| self.index_referrers(subject, artifacts))).await?;
        let named = nodes.values().flat_map(|(.., attachments)| attachments).filter_map(|(tag, id)| Some((tag, &nodes.get(id)?.0)));
        let naming = named.map(async |(tag, document)| match self.find(&tagged(&self.reference, tag)).await? {
            Some(_) => Ok(()),
            None => self.write(tag, document).await,
        });
        all(naming).await?;
        let (root, ..) = nodes.get(image).ok_or_else(|| io::Error::from(ErrorKind::NotFound))?;
        self.write_name(root).await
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
}

impl Content for Repository {
    async fn manifest(&self, id: &Digest) -> Result<Document, RegistryError> { repeated(async || first_of(self, self.others(), RegistryError::kind, |place| place.read_manifest(id)).await).await }
    async fn referrers(&self, subject: &Digest) -> Result<Vec<Descriptor>, RegistryError> { self.referrers_of(subject, None).await }
    async fn blob(&self, id: &Digest) -> Result<BlobStream, RegistryError> { first_of(self, self.others(), RegistryError::kind, |place| place.read_blob(id)).await }

    async fn attachments(&self, subject: &Digest) -> Result<Vec<(String, Digest)>, RegistryError> {
        let looking = attachment_tags(subject).map(async |tag| Ok(self.find(&tagged(&self.reference, &tag)).await?.map(|image| (tag, image.digest))));
        Ok(all(looking).await?.into_iter().flatten().collect())
    }

    fn mount_source(&self, host: &Host) -> Option<&Reference> { (self.registry.host == *host).then_some(&self.reference) }
}
