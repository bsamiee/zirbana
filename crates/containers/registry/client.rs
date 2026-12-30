use core::time::Duration;
use std::collections::{BTreeMap, btree_map::Entry};
use std::{sync::Arc, sync::nonpoison::Mutex};

use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Descriptor, Digest, Os, Platform};
use serde::de::DeserializeOwned;
use tokio::time::sleep;
#[cfg(feature = "layout")]
use {
    crate::layout::{self, Layout},
    futures::future,
    std::io,
    tokio::task,
};

use crate::connection::{Connection, Registry};
use crate::content::{Content, all};
use crate::credentials::{Credential, Credentials, Host};
use crate::errors::RegistryError;
use crate::manifest::{Document, Manifest, Variant};
use crate::reference::{PinnedImage, digest};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImage {
    pub image: PinnedImage,
    pub variants: Vec<Variant>,
    pub annotations: BTreeMap<String, String>,
}

impl ResolvedImage {
    pub fn variant(&self, machine: &Platform) -> Result<&Variant, RegistryError> { Variant::best(&self.variants, machine) }

    #[must_use]
    pub fn architectures(&self) -> Vec<Arch> {
        let linux = self.variants.iter().map(|variant| &variant.platform).filter(|platform| *platform.os() == Os::Linux);
        linux.map(|platform| platform.architecture().clone()).sorted_by_cached_key(Arch::to_string).dedup().collect()
    }
}

#[derive(Debug)]
pub struct Client {
    credentials: Arc<dyn Credentials>,
    connections: BTreeMap<Host, Connection> = BTreeMap::new(),
    mirrors: BTreeMap<Host, Host> = BTreeMap::new(),
    copies: BTreeMap<String, Reference> = BTreeMap::new(),
    registries: Mutex<BTreeMap<Host, Arc<Registry>>> = Mutex::new(BTreeMap::new()),
}

impl Client {
    #[must_use]
    pub fn new(credentials: impl Credentials + 'static) -> Self { Self { credentials: Arc::new(credentials), .. } }

    #[must_use]
    pub fn with_connections(self, connections: BTreeMap<Host, Connection>) -> Self { Self { connections, registries: Mutex::default(), ..self } }

    #[must_use]
    pub fn with_mirrors(self, mirrors: BTreeMap<Host, Host>) -> Self { Self { mirrors, ..self } }

    #[must_use]
    pub fn with_copies(self, images: impl IntoIterator<Item = Digest>, repository: &Reference) -> Self {
        Self { copies: images.into_iter().map(|digest| (digest.to_string(), repository.clone_with_digest(digest.to_string()))).collect(), ..self }
    }

    #[must_use]
    pub fn connection(&self, host: &Host) -> Option<&Connection> { self.connections.get(host).or_else(|| host.is_loopback().then_some(&Connection::Http)) }

    #[must_use]
    pub const fn credentials(&self) -> &Arc<dyn Credentials> { &self.credentials }

    #[must_use]
    pub fn mirror(&self, image: &PinnedImage) -> Option<PinnedImage> {
        let (_, copy) = self.mirrored(&image.reference)?;
        Some(PinnedImage::new(&copy.clone_with_digest(image.digest.to_string()), image.digest.clone()))
    }

    #[must_use]
    pub fn copy_of(&self, image: &PinnedImage) -> Option<PinnedImage> { Some(PinnedImage::new(self.copied(&image.reference)?, image.digest.clone())) }

    fn copied(&self, reference: &Reference) -> Option<&Reference> {
        let is_apart = |copy: &&Reference| (copy.registry(), copy.repository()) != (reference.registry(), reference.repository());
        self.copies.get(reference.digest()?).filter(is_apart)
    }

    fn mirrored(&self, reference: &Reference) -> Option<(Host, Reference)> {
        let host = Host::from(reference);
        let mirror = self.mirrors.get(&host).cloned().or_else(|| host.mirror())?;
        let copy = Reference::with_tag(mirror.to_string(), reference.repository().to_owned(), String::new());
        Some((mirror, copy))
    }

    pub(crate) fn open(&self, reference: &Reference) -> Result<Repository, RegistryError> {
        let mirror = self.mirrored(reference).map(|(mirror, copy)| Ok::<_, RegistryError>(Repository::new(self.registry(mirror)?, copy, None)));
        let copy = self.copied(reference).and_then(|copy| Some(Repository::new(self.registry(Host::from(copy)).ok()?, copy.clone(), None)));
        Ok(Repository::new(self.registry(Host::from(reference))?, reference.clone(), mirror.transpose()?).with_copy(copy))
    }

    fn registry(&self, host: Host) -> Result<Arc<Registry>, RegistryError> {
        let connection = self.connection(&host);
        match self.registries.lock().entry(host.clone()) {
            Entry::Occupied(registry) => Ok(Arc::clone(registry.get())),
            Entry::Vacant(place) => Ok(Arc::clone(place.insert(Arc::new(Registry::open(host, connection, Arc::clone(&self.credentials))?)))),
        }
    }

    // --- [READING]

    pub async fn resolve(&self, reference: &Reference) -> Result<ResolvedImage, RegistryError> {
        let source = self.open(reference)?;
        let digest = match reference.digest() {
            Some(stated) => digest(&reference.whole(), stated)?,
            None => source.digest_of(reference).await?,
        };
        let document = source.manifest(&digest).await?;
        let variants = source.variants(&document).await?;
        Ok(ResolvedImage { image: source.pin(document.digest), variants, annotations: document.manifest.annotations() })
    }

    pub async fn find(&self, reference: &Reference) -> Result<Option<PinnedImage>, RegistryError> {
        let source = self.open(reference)?;
        Ok(source.find(reference).await?.map(|digest| source.pin(digest)))
    }

    pub async fn referrers(&self, image: &PinnedImage, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        self.open(&image.reference)?.referrers_of(&image.digest, artifact_type).await
    }

    pub async fn login(&self, image: &PinnedImage) -> Result<Option<Credential>, RegistryError> {
        let source = self.open(&image.reference)?;
        source.digest_of(&image.reference).await?;
        Ok(source.reader().await)
    }

    pub async fn configuration<C: DeserializeOwned>(&self, image: &PinnedImage) -> Result<C, RegistryError> {
        let source = self.open(&image.reference)?;
        let manifest = source.manifest(&image.digest).await?.image()?;
        source.configuration(&manifest).await
    }

    #[cfg(feature = "layout")]
    pub async fn unpack<C: DeserializeOwned + Send + 'static, T: Send + 'static>(
        &self,
        image: &PinnedImage,
        visit: impl FnOnce(&C, Vec<layout::Files>) -> io::Result<T> + Send + 'static,
    ) -> Result<(C, T), RegistryError> {
        let source = self.open(&image.reference)?;
        let manifest = source.manifest(&image.digest).await?.image()?;
        let layers = all(manifest.layers().iter().map(async |layer| source.download(layer.digest()).await.map(|content| (layer.media_type().clone(), content))));
        let (configuration, layers) = future::join(source.configuration::<C>(&manifest), layers).await;
        let (configuration, layers) = (configuration?, layers?);
        let visiting = task::spawn_blocking(move || {
            let files = layers.into_iter().map(|(media_type, content)| layout::files(&media_type, content)).collect::<io::Result<Vec<_>>>()?;
            visit(&configuration, files).map(|visited| (configuration, visited))
        });
        Ok(visiting.await.map_err(io::Error::from)??)
    }

    // --- [WRITING]

    #[cfg(feature = "layout")]
    pub async fn publish(&self, layout: &Layout, target: &Reference) -> Result<PinnedImage, RegistryError> { self.open(target)?.receive(layout, layout.digest()).await }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let (source, target) = (self.open(&image.reference)?, self.open(target)?);
        if source.mount_source(&target.registry.host).is_some_and(|source| source.repository() == target.reference.repository()) {
            return target.write_name(&source.manifest(&image.digest).await?).await;
        }
        target.receive(&source, &image.digest).await
    }

    pub async fn claim<E: From<RegistryError>>(&self, tag: &Reference, make: impl AsyncFnOnce() -> Result<Digest, E>) -> Result<PinnedImage, E> {
        const WRITE_DELAY: Duration = Duration::from_secs(2);
        let target = self.open(tag)?;
        if let Some(digest) = target.find(tag).await? {
            return Ok(target.pin(digest));
        }
        let made = make().await?;
        if let Some(digest) = target.find(tag).await? {
            return Ok(target.pin(digest));
        }
        let written = target.write_name(&target.manifest(&made).await?).await?;
        sleep(WRITE_DELAY).await;
        Ok(target.find(tag).await?.map_or(written, |digest| target.pin(digest)))
    }

    pub async fn join(&self, repository: &Reference, images: &[Digest], annotations: BTreeMap<String, String>) -> Result<PinnedImage, RegistryError> {
        let target = self.open(repository)?;
        let parts = all(images.iter().map(async |id| {
            let document = target.manifest(id).await?;
            let variants = target.variants(&document).await?;
            Ok::<_, RegistryError>((document, variants))
        }));
        let (index, _) = Document::join(parts.await?.iter().map(|(document, variants)| (document, variants.as_slice())), annotations)?;
        target.write(index.digest.as_ref(), &index).await?;
        Ok(PinnedImage::new(&target.at_digest(&index.digest), index.digest))
    }

    pub async fn attach(&self, image: &PinnedImage, artifact: &PinnedImage) -> Result<PinnedImage, RegistryError> {
        let (target, artifacts) = (self.open(&image.reference)?, self.open(&artifact.reference)?);
        let subject = target.manifest(&image.digest).await?;
        let mut manifest = artifacts.manifest(&artifact.digest).await?.image()?;
        manifest.set_subject(Some(subject.descriptor()));
        let (artifact_type, annotations) = (manifest.artifact_type().clone().or_else(|| Some(manifest.config().media_type().clone())), manifest.annotations().clone());
        let document = Document::encode(Manifest::Image(manifest))?;
        let mut entry = document.descriptor();
        entry.set_artifact_type(artifact_type).set_annotations(annotations);
        all(document.manifest.blobs().map(|blob| target.copy_blob(blob, &artifacts))).await?;
        target.write(document.digest.as_ref(), &document).await?;
        target.index_referrers(&subject.digest, vec![entry]).await?;
        Ok(image.with_digest(document.digest))
    }
}
