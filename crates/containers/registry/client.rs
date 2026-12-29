use core::{slice, time::Duration};
use std::collections::BTreeMap;
use std::{sync::Arc, sync::nonpoison::Mutex};

use futures::future;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, Platform};
use tokio::{sync::Semaphore, time::sleep};
#[cfg(feature = "layout")]
use {
    crate::layout::{self, Layout},
    crate::manifest::decode,
    serde::de::DeserializeOwned,
    std::io,
    tokio::task,
};

use crate::connection::{Connection, Registry};
use crate::content::{ContentSource, Transfer, all};
use crate::credentials::{Credentials, Host};
use crate::errors::{RegistryError, digest};
use crate::manifest::{Manifest, ManifestDocument};
use crate::{reference::PinnedImage, repository::Repository};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Client {
    credentials: Arc<dyn Credentials>,
    pub(crate) connections: BTreeMap<Host, Connection> = BTreeMap::new(),
    pub(crate) registries: Mutex<BTreeMap<Host, Registry>> = Mutex::new(BTreeMap::new()),
    pub(crate) requests: Semaphore = Semaphore::const_new(16),
    pub(crate) uploads: Semaphore = Semaphore::const_new(4),
}

impl Client {
    #[must_use]
    pub fn new(credentials: impl Credentials + 'static) -> Self { Self { credentials: Arc::new(credentials), .. } }

    #[must_use]
    pub fn with_connections(self, connections: BTreeMap<Host, Connection>) -> Self { Self { connections, registries: Mutex::default(), ..self } }

    #[must_use]
    pub const fn credentials(&self) -> &Arc<dyn Credentials> { &self.credentials }

    // --- [READING]

    pub async fn resolve(&self, reference: &Reference) -> Result<(PinnedImage, Vec<Platform>), RegistryError> {
        let source = Repository::source(self, reference.clone(), None);
        let digest = match reference.digest() {
            Some(stated) => digest(&reference.whole(), stated)?,
            None => source.manifest_digest(reference).await?,
        };
        let variants = source.variants(&source.manifest(&digest).await?).await?;
        Ok((source.pin(digest), variants.into_iter().map(|variant| variant.platform).collect()))
    }

    pub async fn find(&self, reference: &Reference) -> Result<Option<PinnedImage>, RegistryError> {
        let source = Repository::source(self, reference.clone(), None);
        Ok(source.find(reference).await?.map(|digest| source.pin(digest)))
    }

    pub async fn referrers(&self, image: &PinnedImage, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> { self.open(image).referrers(&image.digest, artifact_type).await }

    #[cfg(feature = "layout")]
    pub async fn unpack<C: DeserializeOwned + Send + 'static, T: Send + 'static>(
        &self,
        image: &PinnedImage,
        visit: impl FnOnce(&C, &mut layout::Files) -> io::Result<T> + Send + 'static,
    ) -> Result<(C, T), RegistryError> {
        let source = self.open(image);
        let document = source.manifest(&image.digest).await?;
        let (config, layer) = match &document.manifest {
            Manifest::Image(manifest) if let [layer] = manifest.layers().as_slice() => (manifest.config().digest(), layer),
            Manifest::Image(_) | Manifest::Index(_) => return Err(RegistryError::Artifact { image: image.reference.whole() }),
        };
        let (configuration, content) = future::join(source.bytes(config), source.download_blob(layer)).await;
        let (configuration, media_type, content) = (decode::<C>(config.as_ref(), &configuration?)?, layer.media_type().clone(), content?);
        let visiting = task::spawn_blocking(move || visit(&configuration, &mut layout::files(&media_type, content)?).map(|visited| (configuration, visited)));
        Ok(visiting.await.map_err(io::Error::from)??)
    }

    fn open(&self, image: &PinnedImage) -> Repository<'_> { Repository::source(self, image.reference.clone(), image.credential.clone()) }

    // --- [WRITING]

    #[cfg(feature = "layout")]
    pub async fn publish(&self, layout: &Layout, target: &Reference) -> Result<PinnedImage, RegistryError> {
        Transfer::publish(&*layout.blobs, &Repository::target(self, target.clone()).await?, &layout.root).await
    }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let source = self.open(image);
        let document = source.manifest(&image.digest).await?;
        Transfer::publish(&source, &Repository::target(self, target.clone()).await?, &document).await
    }

    pub async fn claim<E: From<RegistryError>>(&self, tag: &Reference, make: impl AsyncFnOnce() -> Result<Digest, E>) -> Result<PinnedImage, E> {
        const WRITE_DELAY: Duration = Duration::from_secs(2);
        let claimed = match self.find(tag).await? {
            Some(image) => Ok(image),
            None => {
                let digest = make().await?;
                let writing = async {
                    let target = Repository::target(self, tag.clone()).await?;
                    let document = target.manifest(&digest).await?;
                    match target.find(tag).await? {
                        Some(current) => Ok(target.pin(current)),
                        None => target.write_manifest(tag.tag(), &document).await.map(|()| target.pin(document.digest)),
                    }
                };
                writing.await
            }
        };
        sleep(WRITE_DELAY).await;
        self.find(tag).await?.map_or(claimed, Ok).map_err(E::from)
    }

    pub async fn join(&self, repository: &Reference, images: &[Digest]) -> Result<PinnedImage, RegistryError> {
        let target = Repository::target(self, repository.clone()).await?;
        let parts = all(images.iter().map(async |id| {
            let document = target.manifest(id).await?;
            let variants = target.variants(&document).await?;
            Ok::<_, RegistryError>((document, variants))
        }));
        let (index, _) = ManifestDocument::join(parts.await?.iter().map(|(document, variants)| (document, variants.as_slice())))?;
        target.write_manifest(None, &index).await?;
        Ok(target.pin(index.digest.clone()).with_digest(index.digest))
    }

    pub async fn attach(&self, image: &PinnedImage, artifact: &PinnedImage) -> Result<PinnedImage, RegistryError> {
        let [subjects, artifacts] = [image, artifact].map(|pinned| self.open(pinned));
        let (subject, content) = future::join(subjects.manifest(&image.digest), artifacts.manifest(&artifact.digest)).await;
        let (subject, Manifest::Image(mut manifest)) = (subject?, content?.manifest) else { return Err(RegistryError::Artifact { image: artifact.reference.whole() }) };
        manifest.set_subject(Some(subject.descriptor()));
        let (artifact_type, annotations) = (manifest.artifact_type().clone().or_else(|| Some(manifest.config().media_type().clone())), manifest.annotations().clone());
        let document = ManifestDocument::encode(Manifest::Image(manifest))?;
        let mut entry = document.descriptor();
        entry.set_artifact_type(artifact_type).set_annotations(annotations);
        let target = Repository::target(self, image.reference.clone_with_digest(document.digest.to_string())).await?;
        let attached = Transfer::publish(&artifacts, &target, &document).await?;
        target.index_referrers(&subject.digest, slice::from_ref(&entry)).await?;
        Ok(attached)
    }
}
