use core::fmt;
use core::time::Duration;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, Digest, ImageIndexBuilder, MediaType, Platform, SCHEMA_VERSION};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::time::sleep;
#[cfg(feature = "layout")]
use {
    crate::layout::{self, Layout},
    oci_client::client::LayerDescriptor,
    serde::de::DeserializeOwned,
    tokio::task,
};

use crate::credentials::{AuthConfig, Host, HostCredential};
use crate::errors::{RegistryError, digest};
use crate::index::{Content, Document, Manifest, Variant, all, attested, select, variants};
use crate::platforms;
use crate::repository::Repository;
use crate::transfer::Transfer;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedImage {
    pub reference: String,
    pub digest: Digest,
    pub credential: Option<HostCredential>,
}

impl PinnedImage {
    #[must_use]
    pub fn new(reference: &Reference, digest: Digest, credential: Option<HostCredential>) -> Self {
        let (registry, repository, id) = (reference.registry().to_owned(), reference.repository().to_owned(), digest.to_string());
        let reference = match reference.tag() {
            Some(tag) => Reference::with_tag_and_digest(registry, repository, tag.to_owned(), id),
            None => Reference::with_digest(registry, repository, id),
        }
        .to_string();
        Self { reference, digest, credential }
    }

    pub fn parse(image: &str) -> Result<Self, RegistryError> {
        let reference = parse(image)?;
        let pinned = digest(image, reference.digest().unwrap_or_default())?;
        Ok(Self::new(&reference, pinned, None))
    }

    pub async fn with_credentials(self, credentials: &AuthConfig) -> Result<Self, RegistryError> {
        let credential = credentials.find(&Host::from(&parse(&self.reference)?)).await?;
        Ok(Self { credential, ..self })
    }

    pub fn with_digest(&self, digest: Digest) -> Result<Self, RegistryError> {
        let named = parse(&self.reference)?.clone_with_digest(digest.to_string());
        Ok(Self::new(&named, digest, self.credential.clone()))
    }
}

impl fmt::Display for PinnedImage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.reference)?;
        self.credential.iter().try_for_each(|HostCredential { host, .. }| write!(out, " with the credential of {host}"))
    }
}

#[derive(Debug)]
pub struct InspectedImage {
    pub image: PinnedImage,
    pub variants: Vec<Variant>,
}

impl InspectedImage {
    pub fn variant(&self, platform: &Platform) -> Result<&Variant, RegistryError> { select(&self.variants, platform) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Access {
    Anonymous,
    Signed,
    Writing,
}

pub struct Client {
    options: Box<dyn Fn() -> ClientConfig + Send + Sync>,
    transports: Mutex<HashMap<(Access, bool), oci_client::Client>>,
    credentials: AuthConfig,
    mirrors: BTreeMap<Host, Host>,
    requests: Semaphore,
    uploads: Semaphore,
}

impl fmt::Debug for Client {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Client").field("mirrors", &self.mirrors).finish_non_exhaustive() }
}

impl Client {
    #[must_use]
    pub fn new(credentials: AuthConfig) -> Self {
        let options = || ClientConfig { connect_timeout: Some(Duration::from_secs(30)), read_timeout: Some(Duration::from_mins(2)), ..ClientConfig::default() };
        Self::with_config(options, credentials, BTreeMap::from([(Host::DOCKER_HUB, Host::GOOGLE_MIRROR)]))
    }

    #[must_use]
    pub fn with_config(options: impl Fn() -> ClientConfig + Send + Sync + 'static, credentials: AuthConfig, mirrors: BTreeMap<Host, Host>) -> Self {
        Self { options: Box::new(options), transports: Mutex::default(), credentials, mirrors, requests: Semaphore::new(16), uploads: Semaphore::new(4) }
    }

    #[must_use]
    pub const fn credentials(&self) -> &AuthConfig { &self.credentials }

    // --- [READING]

    pub async fn resolve_all<'read>(&self, references: impl IntoIterator<Item = &'read Reference>) -> HashMap<&'read Reference, Result<(PinnedImage, Vec<Platform>), RegistryError>> {
        let distinct = references.into_iter().collect::<HashSet<_>>();
        future::join_all(distinct.into_iter().map(async |reference| (reference, self.resolve(reference).await))).await.into_iter().collect()
    }

    pub async fn resolve(&self, reference: &Reference) -> Result<(PinnedImage, Vec<Platform>), RegistryError> {
        self.read(reference, None, async |repository| {
            let document = repository.read(&repository.reference).await?;
            let image = PinnedImage::new(&repository.reference, document.digest.clone(), repository.credential.clone());
            let platforms = match document.platforms() {
                Some(platforms) => platforms,
                None => variants(&repository, document, None).await?.into_iter().map(|variant| variant.platform).collect(),
            };
            Ok((image, platforms))
        })
        .await
    }

    pub async fn inspect(&self, reference: &Reference) -> Result<InspectedImage, RegistryError> {
        self.read(reference, None, async |repository| {
            let document = repository.read(&repository.reference).await?;
            let image = PinnedImage::new(&repository.reference, document.digest.clone(), repository.credential.clone());
            Ok(InspectedImage { image, variants: variants(&repository, document, None).await? })
        })
        .await
    }

    pub async fn find(&self, reference: &Reference) -> Result<Option<InspectedImage>, RegistryError> {
        match self.inspect(reference).await {
            Err(absent) if absent.is_missing() => Ok(None),
            found => found.map(Some),
        }
    }

    pub async fn digest(&self, reference: &Reference) -> Result<Digest, RegistryError> { self.read(reference, None, async |repository| Ok(repository.read(&repository.reference).await?.digest)).await }

    pub async fn tags(&self, reference: &Reference) -> Result<Vec<String>, RegistryError> { self.read(reference, None, async |repository| repository.tags().await).await }

    pub async fn referrers(&self, image: &PinnedImage, artifact_type: Option<&str>) -> Result<Vec<Descriptor>, RegistryError> {
        let listing = async |repository: Repository<'_>| Ok(repository.referrers(&image.digest, artifact_type).await?.manifests().clone());
        self.read(&parse(&image.reference)?, image.credential.as_ref(), listing).await
    }

    pub async fn attestations(&self, image: &PinnedImage, variant: &Variant) -> Result<Vec<Value>, RegistryError> {
        let (source, document) = self.open(image).await?;
        let Manifest::Index(index) = document.manifest else { return Ok(Vec::new()) };
        stream::iter(index.manifests().iter().filter(|entry| attested(entry) == Some(variant.manifest.as_ref())))
            .then(async |entry| match source.manifest(entry).await?.manifest {
                Manifest::Image(attestation) => stream::iter(attestation.layers()).then(|layer| source.json(layer)).try_collect::<Vec<Value>>().await,
                Manifest::Index(_) => Ok(Vec::new()),
            })
            .try_concat()
            .await
    }

    #[cfg(feature = "layout")]
    pub async fn unpack<C: DeserializeOwned + Send + 'static, T: Send + 'static>(
        &self,
        image: &PinnedImage,
        visit: impl FnOnce(&C, &mut layout::Files) -> io::Result<T> + Send + 'static,
    ) -> Result<(C, T), RegistryError> {
        let (source, document) = self.open(image).await?;
        let Manifest::Image(manifest) = document.manifest else { return Err(RegistryError::Index { image: image.reference.clone() }) };
        let configuration = source.json::<C>(manifest.config()).await?;
        let layers = stream::iter(manifest.layers()).then(async |layer| {
            let (held, descriptor) = (tempfile::tempfile()?, LayerDescriptor { digest: layer.digest().as_ref(), urls: layer.urls() });
            source.client.pull_blob(&source.reference, &descriptor, tokio::fs::File::from_std(held.try_clone()?)).await.map_err(|refused| source.failed(&source.reference, refused))?;
            Ok::<_, RegistryError>((layer.media_type().clone(), held))
        });
        let layers = layers.try_collect::<Vec<_>>().await?;
        let visiting = task::spawn_blocking(move || visit(&configuration, &mut layout::files(layers)?).map(|visited| (configuration, visited)));
        Ok(visiting.await.map_err(io::Error::from)??)
    }

    async fn open<'client>(&'client self, image: &PinnedImage) -> Result<(Repository<'client>, Document), RegistryError> {
        let opening = async |repository: Repository<'client>| {
            let document = repository.read(&repository.reference).await?;
            Ok((repository, document))
        };
        self.read(&parse(&image.reference)?, image.credential.as_ref(), opening).await
    }

    async fn read<'client, T>(
        &'client self,
        reference: &Reference,
        held: Option<&HostCredential>,
        operation: impl AsyncFn(Repository<'client>) -> Result<T, RegistryError>,
    ) -> Result<T, RegistryError> {
        let host = Host::from(reference);
        let anonymous = async |target: Reference| operation(self.repository(Access::Anonymous, target, None).await?).await;
        let signed = async |credential: HostCredential| operation(self.repository(Access::Signed, reference.clone(), Some(credential)).await?).await;
        if let Some(credential) = held {
            return signed(credential.clone()).await;
        }
        let refused = match anonymous(reference.clone()).await {
            Err(refused) if refused.is_unauthorized() || refused.is_rate_limited() => refused,
            answered => return answered,
        };
        let limited = refused.is_rate_limited();
        let answered = match self.credentials.find(&host).await {
            Ok(Some(credential)) => signed(credential).await,
            Ok(None) => Err(refused),
            Err(unread) => Err(unread),
        };
        match (answered, reference.digest().zip(self.mirrors.get(&host)).filter(|_| limited)) {
            (Err(error), Some((digest, mirror))) => anonymous(Reference::with_digest(mirror.to_string(), reference.repository().to_owned(), digest.to_owned())).await.map_err(|_| error),
            (answered, _) => answered,
        }
    }

    // --- [WRITING]

    #[cfg(feature = "layout")]
    pub async fn publish(&self, layout: &Layout, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let target = self.target(target.clone()).await?;
        Transfer::new(&**layout.content(), None, &target, &self.uploads).publish(&layout.root().await?).await
    }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<PinnedImage, RegistryError> {
        let ((source, document), target) = (self.open(image).await?, self.target(target.clone()).await?);
        let origin = Some(&source.reference).filter(|from| from.resolve_registry() == target.reference.resolve_registry());
        let transfer = Transfer::new(&source, origin, &target, &self.uploads);
        let referrers = source.referrers(&document.digest, None).await?.manifests().clone();
        all(referrers.iter().map(|artifact| transfer.manifest(artifact))).await?;
        target.refer(&document.digest, &referrers).await?;
        transfer.publish(&document).await
    }

    pub async fn claim(&self, image: &PinnedImage, tag: &Reference) -> Result<PinnedImage, RegistryError> {
        const OTHER_WRITERS: Duration = Duration::from_secs(2);
        if let Some(held) = self.find(tag).await? {
            return Ok(held.image);
        }
        let written = self.copy(image, tag).await;
        sleep(OTHER_WRITERS).await;
        self.find(tag).await?.map_or(written, |held| Ok(held.image))
    }

    pub async fn join(&self, repository: &Reference, images: &[Digest]) -> Result<PinnedImage, RegistryError> {
        let target = self.target(repository.clone()).await?;
        let parts = all(images.iter().map(async |id| {
            let document = target.read(&target.at(id)).await?;
            let mut entry = document.descriptor()?;
            let listed = if let Manifest::Index(index) = &document.manifest { index.manifests().clone() } else { Vec::new() };
            let found = variants(&target, document, None).await?;
            entry.set_platform(found.first().map(|variant| variant.platform.clone()));
            Ok::<_, RegistryError>((if listed.is_empty() { vec![entry] } else { listed }, found))
        }));
        let (entries, found): (Vec<_>, Vec<_>) = parts.await?.into_iter().unzip();
        let (entries, found) = (entries.concat().into_iter().unique_by(|entry| entry.digest().to_string()).collect::<Vec<_>>(), found.concat());
        if let Some([one, _]) = found.iter().array_combinations().find(|[one, other]| one.manifest != other.manifest && platforms::matches(&one.platform, &other.platform)) {
            return Err(RegistryError::platform(&one.platform, &found));
        }
        let index = ImageIndexBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageIndex).manifests(entries).build().map_err(io::Error::other)?;
        let document = Document::new(Manifest::Index(Box::new(index)))?;
        target.write(&target.at(&document.digest), &document).await?;
        Ok(PinnedImage::new(&repository.clone_with_digest(document.digest.to_string()), document.digest, target.credential))
    }

    #[cfg(feature = "layout")]
    pub async fn attach(&self, image: &PinnedImage, artifact: &Layout) -> Result<PinnedImage, RegistryError> {
        let ((source, subject), root) = (self.open(image).await?, artifact.root().await?);
        let Manifest::Image(mut manifest) = root.manifest else { return Err(RegistryError::Index { image: root.digest.to_string() }) };
        manifest.set_subject(Some(subject.descriptor()?));
        let (artifact_type, annotations) = (manifest.artifact_type().clone().or_else(|| Some(manifest.config().media_type().clone())), manifest.annotations().clone());
        let document = Document::new(Manifest::Image(manifest))?;
        let target = self.target(source.reference.clone_with_digest(document.digest.to_string())).await?;
        let attached = Transfer::new(&**artifact.content(), None, &target, &self.uploads).publish(&document).await?;
        let mut entry = document.descriptor()?;
        entry.set_artifact_type(artifact_type).set_annotations(annotations);
        target.refer(&subject.digest, &[entry]).await?;
        Ok(attached)
    }

    async fn target(&self, reference: Reference) -> Result<Repository<'_>, RegistryError> {
        let credential = self.credentials.find(&Host::from(&reference)).await?;
        self.repository(Access::Writing, reference, credential).await
    }

    async fn repository(&self, access: Access, reference: Reference, credential: Option<HostCredential>) -> Result<Repository<'_>, RegistryError> {
        let transport = self.transport(access, Host::from(&reference).is_loopback())?;
        Ok(Repository::new(transport, reference, credential, &self.requests).await)
    }

    fn transport(&self, access: Access, is_loopback: bool) -> Result<oci_client::Client, RegistryError> {
        match self.transports.lock().entry((access, is_loopback)) {
            Entry::Occupied(held) => Ok(held.get().clone()),
            Entry::Vacant(vacant) => {
                let mut config = ClientConfig { platform_resolver: None, ..(self.options)() };
                if is_loopback {
                    config.protocol = ClientProtocol::Http;
                }
                if access == Access::Writing {
                    (config.use_monolithic_push, config.read_timeout) = (true, None);
                }
                let created = oci_client::Client::try_from(config).map_err(|source| RegistryError::Client { source: Box::new(source) })?;
                Ok(vacant.insert(created).clone())
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse(image: &str) -> Result<Reference, RegistryError> { image.parse().map_err(|source| RegistryError::Reference { image: image.to_owned(), source }) }
