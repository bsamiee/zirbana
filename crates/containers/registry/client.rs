use core::{fmt::Display, slice, time::Duration};
use std::collections::{BTreeMap, btree_map::Entry};
use std::io::{self, ErrorKind};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future;
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Descriptor, Digest, Os, Platform};
use serde::de::DeserializeOwned;
use tokio::{task, time::sleep};

use crate::connection::{Connection, Registry};
use crate::content::{Content, all, first_of};
use crate::credentials::{AuthConfig, Credential, Credentials, Host};
use crate::errors::RegistryError;
use crate::layout::{self, Layout};
use crate::manifest::{Document, Variant};
use crate::reference::PinnedImage;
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

    pub fn architectures(&self) -> Vec<Arch> {
        let linux = self.variants.iter().map(|variant| &variant.platform).filter(|platform| *platform.os() == Os::Linux);
        linux.map(|platform| platform.architecture().clone()).sorted_by_cached_key(Arch::to_string).dedup().collect()
    }
}

#[derive(Debug, Default)]
pub struct Client {
    credentials: Option<Arc<dyn Credentials>> = None,
    pub mut(self) connections: BTreeMap<Host, Connection> = BTreeMap::new(),
    mirrors: BTreeMap<Host, Host> = BTreeMap::new(),
    copies: Option<Reference> = None,
    registries: Mutex<BTreeMap<Host, Arc<Registry>>> = Mutex::new(BTreeMap::new()),
}

impl Client {
    pub fn new(credentials: impl Credentials + 'static) -> Self { Self { credentials: Some(Arc::new(credentials)), .. } }
    pub fn with_connections(self, connections: BTreeMap<Host, Connection>) -> Self { Self { connections, registries: Mutex::default(), ..self } }
    pub fn with_mirrors(self, mirrors: BTreeMap<Host, Host>) -> Self { Self { mirrors, ..self } }
    pub fn with_copies(self, repository: Reference) -> Self { Self { copies: Some(repository), ..self } }

    pub fn connection(&self, host: &Host) -> Option<&Connection> { self.connections.get(host).or_else(|| host.is_loopback().then_some(&Connection::Http)) }
    pub fn credentials(&self) -> Arc<dyn Credentials> { self.credentials.clone().unwrap_or_else(|| Arc::new(AuthConfig::default())) }

    pub(crate) fn open(&self, reference: &Reference) -> Result<Repository, RegistryError> { Ok(Repository::new(self.registry(Host::from(reference))?, reference.clone(), Vec::new())) }

    fn source(&self, image: &PinnedImage) -> Result<Repository, RegistryError> {
        let others = self.others(image).into_iter().map(|(follows, other)| Ok((follows, self.open(&other.reference)?))).collect::<Result<_, RegistryError>>()?;
        Ok(Repository::new(self.registry(Host::from(&image.reference))?, image.reference.clone(), others))
    }

    fn registry(&self, host: Host) -> Result<Arc<Registry>, RegistryError> {
        let connection = self.connection(&host);
        match self.registries.lock().entry(host.clone()) {
            Entry::Occupied(registry) => Ok(Arc::clone(registry.get())),
            Entry::Vacant(place) => Ok(Arc::clone(place.insert(Arc::new(Registry::open(host, connection, self.credentials.clone())?)))),
        }
    }

    fn others(&self, PinnedImage { reference, digest }: &PinnedImage) -> Vec<(fn(ErrorKind) -> bool, PinnedImage)> {
        let host = Host::from(reference);
        let is_unanswered = |refusal: ErrorKind| !matches!(refusal, ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::Unsupported);
        let mirror = self.mirrors.get(&host).or_else(|| (host == Host::DOCKER_HUB).then_some(const { &Host::DOCKER_HUB_MIRROR }));
        let mirror = mirror.map(|mirror| Reference::with_digest(mirror.to_string(), reference.repository().to_owned(), digest.to_string()));
        let copy = self.copies.as_ref().map(|repository| repository.clone_with_digest(digest.to_string()));
        let places: [(fn(ErrorKind) -> bool, _); 2] = [(is_unanswered, mirror), (|_| true, copy)];
        let others = places.into_iter().filter_map(|(follows, other)| Some((follows, PinnedImage::new(&other?, digest.clone()))));
        others.filter(|(_, other)| (other.reference.registry(), other.reference.repository()) != (reference.registry(), reference.repository())).collect()
    }

    // --- [READING]

    pub async fn resolve(&self, reference: &Reference) -> Result<ResolvedImage, RegistryError> {
        let image = match reference.digest() {
            Some(_) => PinnedImage::try_from(reference)?,
            None => self.open(reference)?.pinned(reference).await?,
        };
        let source = self.source(&image)?;
        let document = source.manifest(&image.digest).await?;
        let variants = source.variants(&document).await?;
        Ok(ResolvedImage { image, variants, annotations: document.manifest.annotations() })
    }

    pub async fn find(&self, reference: &Reference) -> Result<Option<PinnedImage>, RegistryError> { self.open(reference)?.find(reference).await }

    pub async fn referrers(&self, image: &PinnedImage, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        self.open(&image.reference)?.referrers_of(&image.digest, artifact_type).await
    }

    pub async fn login(&self, image: &PinnedImage) -> Result<Option<Credential>, RegistryError> {
        if self.credentials.is_none() {
            return Ok(None);
        }
        let source = self.open(&image.reference)?;
        source.pinned(&image.reference).await?;
        Ok(source.registry.reader(source.reference.repository()).await)
    }

    pub async fn pull<T, E: Display + From<RegistryError>, F: Future<Output = Result<T, E>>>(
        &self,
        image: &PinnedImage,
        kind: impl Fn(&E) -> ErrorKind,
        pull: impl Fn(PinnedImage, Option<Credential>) -> F,
    ) -> Result<T, E> {
        let asking = async |place: PinnedImage| {
            let login = match self.login(&place).await {
                Err(refused @ (RegistryError::Credential(_) | RegistryError::Unauthorized { .. })) => return Err(refused.into()),
                answer => answer.inspect_err(|unread| tracing::debug!(image = %place, error = %unread, "pulling without a login, as its registry did not answer here")).unwrap_or_default(),
            };
            pull(place, login).await
        };
        first_of(image.clone(), self.others(image), kind, asking).await
    }

    pub async fn configuration<C: DeserializeOwned>(&self, image: &PinnedImage) -> Result<C, RegistryError> {
        let source = self.source(image)?;
        let document = source.manifest(&image.digest).await?;
        let (config, _) = document.image()?;
        source.configuration(config).await
    }

    pub async fn unpack<C: DeserializeOwned + Send + 'static, T: Send + 'static>(
        &self,
        image: &PinnedImage,
        visit: impl FnOnce(&C, Vec<layout::Files>) -> io::Result<T> + Send + 'static,
    ) -> Result<(C, T), RegistryError> {
        let source = self.source(image)?;
        let document = source.manifest(&image.digest).await?;
        let (config, layers) = document.image()?;
        let layers = all(layers.iter().map(async |layer| source.download(layer.digest()).await.map(|content| (layer.media_type().clone(), content))));
        let (configuration, layers) = future::join(source.configuration::<C>(config), layers).await;
        let (configuration, layers) = (configuration?, layers?);
        let visiting = task::spawn_blocking(move || {
            let files = layers.into_iter().map(|(media_type, content)| layout::files(&media_type, content)).collect::<io::Result<Vec<_>>>()?;
            visit(&configuration, files).map(|visited| (configuration, visited))
        });
        Ok(visiting.await.map_err(io::Error::from)??)
    }

    // --- [WRITING]

    pub async fn publish(&self, layout: &Layout, target: &Reference) -> Result<PinnedImage, RegistryError> { self.open(target)?.receive(layout, layout.digest()).await }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let (source, target) = (self.source(image)?, self.open(target)?);
        if source.mount_source(&target.registry.host).is_some_and(|source| source.repository() == target.reference.repository()) {
            return target.write_name(&source.manifest(&image.digest).await?).await;
        }
        target.receive(&source, &image.digest).await
    }

    pub async fn claim<E: From<RegistryError>>(&self, tag: &Reference, make: impl AsyncFnOnce() -> Result<Digest, E>) -> Result<PinnedImage, E> {
        const WRITE_DELAY: Duration = Duration::from_secs(2);
        let target = self.open(tag)?;
        if let Some(image) = target.find(tag).await? {
            return Ok(image);
        }
        let made = make().await?;
        if let Some(image) = target.find(tag).await? {
            return Ok(image);
        }
        let written = target.write_name(&target.manifest(&made).await?).await?;
        sleep(WRITE_DELAY).await;
        Ok(target.find(tag).await?.unwrap_or(written))
    }

    pub async fn join(&self, repository: &Reference, images: &[(Platform, Digest)], annotations: BTreeMap<String, String>) -> Result<PinnedImage, RegistryError> {
        let target = self.open(repository)?;
        let parts = all(images.iter().map(async |(platform, id)| {
            let document = target.manifest(id).await?;
            let variant = Variant::best(&target.variants(&document).await?, platform)?.clone();
            Ok::<_, RegistryError>((document, variant))
        }));
        let index = Document::join(parts.await?.iter().map(|(document, variant)| (document, slice::from_ref(variant))), annotations)?;
        target.write(index.digest.as_ref(), &index).await?;
        Ok(PinnedImage::new(&target.at_digest(&index.digest), index.digest))
    }

    pub async fn attach(&self, image: &PinnedImage, artifact: &PinnedImage) -> Result<PinnedImage, RegistryError> {
        let (target, artifacts) = (self.open(&image.reference)?, self.source(artifact)?);
        let subject = target.manifest(&image.digest).await?;
        let document = Document::encode(artifacts.manifest(&artifact.digest).await?.manifest.referring_to(subject.descriptor()))?;
        let entry = document.referrer()?;
        all(document.manifest.contents.blobs().map(|blob| target.copy_blob(blob, &artifacts))).await?;
        target.write(document.digest.as_ref(), &document).await?;
        target.index_referrers(&subject.digest, vec![entry]).await?;
        Ok(image.with_digest(document.digest))
    }
}
