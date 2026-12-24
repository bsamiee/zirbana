use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use oci_client::client::{ClientConfig, LayerDescriptor};
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, ImageIndexEntry, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OciImageIndex};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Descriptor, Digest, Os, Platform};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::credentials::{AuthConfig, Host, HostCredential};
use crate::errors::{RegistryError, digest, is_rate_limited};
use crate::index::{Chunks, Content, Manifest, Root, Variant, attested, decode, embedded, gather, variants};
#[cfg(feature = "layout")]
use crate::layout::{self, Layout};
use crate::platforms;
use crate::transfer::{Transfer, by_digest};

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
        let host = Host::from(&parse(&self.reference)?);
        Ok(Self { credential: credentials.find(&host).await?.map(|credential| HostCredential { host, credential }), ..self })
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
    #[must_use]
    pub fn linux_architectures(&self) -> Vec<Arch> {
        self.variants
            .iter()
            .filter(|variant| variant.platform.os() == &Os::Linux)
            .map(|variant| variant.platform.architecture().clone())
            .unique_by(Arch::to_string)
            .sorted_by_cached_key(Arch::to_string)
            .collect()
    }
}

pub struct Client {
    anonymous: oci_client::Client,
    authenticated: oci_client::Client,
    credentials: AuthConfig,
    mirrors: BTreeMap<Host, Host>,
}

impl fmt::Debug for Client {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Client").field("mirrors", &self.mirrors).finish_non_exhaustive() }
}

impl Client {
    pub fn new(credentials: AuthConfig) -> Result<Self, RegistryError> {
        let options = || ClientConfig { connect_timeout: Some(Duration::from_secs(30)), read_timeout: Some(Duration::from_mins(2)), ..ClientConfig::default() };
        Self::with_config(options, credentials, BTreeMap::from([(Host::DOCKER_HUB, Host::GOOGLE_MIRROR)]))
    }

    pub fn with_config(options: impl Fn() -> ClientConfig, credentials: AuthConfig, mirrors: BTreeMap<Host, Host>) -> Result<Self, RegistryError> {
        let client = || oci_client::Client::try_from(ClientConfig { platform_resolver: None, ..options() }).map_err(|source| RegistryError::Client { source: Box::new(source) });
        Ok(Self { anonymous: client()?, authenticated: client()?, credentials, mirrors })
    }

    pub async fn inspect_all<'read>(&self, references: impl IntoIterator<Item = &'read Reference>, bound: NonZero<usize>) -> HashMap<&'read Reference, Result<InspectedImage, RegistryError>> {
        let requests = &Semaphore::new(bound.get());
        let references = references.into_iter().collect::<HashSet<_>>();
        stream::iter(references).map(async |reference| (reference, self.resolve(reference, None, (requests, bound)).await)).buffer_unordered(bound.get()).collect().await
    }

    pub async fn inspect(&self, reference: &Reference, platform: Option<&Platform>, bound: NonZero<usize>) -> Result<InspectedImage, RegistryError> {
        self.resolve(reference, platform, (&Semaphore::new(bound.get()), bound)).await
    }

    pub async fn digest(&self, reference: &Reference) -> Result<Digest, RegistryError> {
        let found = self.read(reference, async |client, auth| client.fetch_manifest_digest(reference, auth).await).await?;
        digest(&reference.whole(), &found)
    }

    pub async fn tags(&self, reference: &Reference) -> Result<Vec<String>, RegistryError> {
        self.read(reference, async |client, auth| client.list_tags(reference, auth, None, None).await.map(|listed| listed.tags)).await
    }

    pub async fn referrers(&self, reference: &Reference, artifact_type: Option<&str>) -> Result<OciImageIndex, RegistryError> {
        self.read(reference, async |client, auth| {
            client.store_auth_if_needed(reference.resolve_registry(), auth).await;
            client.pull_referrers(reference, artifact_type).await
        })
        .await
    }

    pub async fn attestations(&self, image: &PinnedImage, variant: &Variant) -> Result<Vec<Value>, RegistryError> {
        let source = self.repository(image).await?;
        let Manifest::Index(index) = source.root(&source.reference).await?.manifest else { return Ok(Vec::new()) };
        let stated = index.manifests.iter().map(|entry| &entry.descriptor).filter(|entry| attested(entry) == Some(variant.manifest.as_ref()));
        stream::iter(stated)
            .then(async |entry| match source.manifest(entry).await?.1 {
                Manifest::Image(attestation) =>
                    stream::iter(attestation.layers()).then(async |layer| decode(layer.digest().as_ref(), &gather(&source, layer).await?)).try_collect::<Vec<Value>>().await,
                Manifest::Index(_) => Ok(Vec::new()),
            })
            .try_concat()
            .await
    }

    #[cfg(feature = "layout")]
    pub async fn publish(&self, reference: &Reference, layout: &Layout) -> Result<Digest, RegistryError> {
        let (client, auth) = self.account(reference).await?;
        Transfer::new(&**layout.content(), None, client, &auth, reference).await.publish(layout.root().await?).await
    }

    pub async fn copy(&self, image: &PinnedImage, target: &Reference) -> Result<Digest, RegistryError> {
        let (source, (client, auth)) = (self.repository(image).await?, self.account(target).await?);
        let from = &source.reference;
        let shared = (from.resolve_registry() == target.resolve_registry()).then_some(from);
        let transfer = Transfer::new(&source, shared, client, &auth, target).await;
        let (root, referrers) = future::join(source.root(from), self.referrers(from, None)).await;
        let published = transfer.publish(root?).await?;
        for entry in referrers?.manifests {
            let size = u64::try_from(entry.size).map_err(io::Error::other)?;
            transfer.manifest(&Descriptor::new(entry.media_type.as_str().into(), size, digest(&from.whole(), &entry.digest)?)).await?;
        }
        Ok(published)
    }

    pub async fn join(&self, reference: &Reference, images: &[Digest]) -> Result<Digest, RegistryError> {
        let (client, auth) = self.account(reference).await?;
        let source = &Repository { client, reference: reference.clone(), auth: auth.clone(), requests: None };
        if let [only] = images {
            return Transfer::new(source, None, client, &auth, reference).await.publish(source.root(&by_digest(reference, only)).await?).await;
        }
        let entries = stream::iter(images).then(async |image| {
            let Root { digest, bytes, manifest } = source.root(&by_digest(reference, image)).await?;
            let subject = digest.as_ref();
            match &manifest {
                Manifest::Index(_) => Ok::<_, RegistryError>(decode::<OciImageIndex>(subject, &bytes)?.manifests),
                Manifest::Image(built) => Ok(vec![ImageIndexEntry {
                    media_type: manifest.media_type().to_string(),
                    digest: digest.to_string(),
                    size: i64::try_from(bytes.len()).map_err(io::Error::other)?,
                    platform: Some(decode(subject, &gather(source, built.config()).await?)?),
                    annotations: None,
                    artifact_type: None,
                }]),
            }
        });
        let manifests = entries.try_concat().await?.into_iter().unique_by(|entry| entry.digest.clone()).collect::<Vec<_>>();
        let available = manifests.iter().filter_map(|entry| entry.platform.clone()).map(platforms::described).filter(platforms::is_runnable).map(|platform| platforms::display(&platform).to_string());
        let available = available.collect::<Vec<_>>();
        if let Some(required) = available.iter().duplicates().next().cloned() {
            return Err(RegistryError::Platform { required, available });
        }
        let index = OciImageIndex { schema_version: 2, media_type: Some(OCI_IMAGE_INDEX_MEDIA_TYPE.to_owned()), manifests, artifact_type: None, annotations: None };
        let published = client.push_manifest_list(reference, &auth, index).await.map_err(|refused| RegistryError::request(reference, refused))?;
        digest(&reference.whole(), &published.digest)
    }

    #[cfg(feature = "layout")]
    pub async fn unpack<T: Send + 'static>(
        &self,
        image: &PinnedImage,
        variant: &Variant,
        visit: impl FnOnce(&mut layout::Files) -> io::Result<T> + Send + 'static,
    ) -> Result<(oci_spec::image::ImageConfiguration, T), RegistryError> {
        let source = self.repository(image).await?;
        let from = &source.reference;
        let Manifest::Image(manifest) = source.root(&by_digest(from, &variant.manifest)).await?.manifest else {
            return Err(RegistryError::Platform { required: platforms::display(&variant.platform).to_string(), available: Vec::new() });
        };
        let configuration = decode(variant.config.as_ref(), &gather(&source, manifest.config()).await?)?;
        let layers = stream::iter(manifest.layers()).then(async |layer| {
            let held = tempfile::tempfile()?;
            let descriptor = LayerDescriptor { digest: layer.digest().as_ref(), urls: layer.urls() };
            source.client.pull_blob(from, &descriptor, tokio::fs::File::from_std(held.try_clone()?)).await.map_err(|refused| RegistryError::request(from, refused))?;
            Ok::<_, RegistryError>((layer.media_type().clone(), held))
        });
        let layers = layers.try_collect::<Vec<_>>().await?;
        let visited = tokio::task::spawn_blocking(move || visit(&mut layout::files(layers)?)).await.map_err(io::Error::from)??;
        Ok((configuration, visited))
    }

    #[must_use]
    pub const fn credentials(&self) -> &AuthConfig { &self.credentials }

    async fn credential(&self, reference: &Reference) -> Result<Option<HostCredential>, RegistryError> {
        let host = Host::from(reference);
        Ok(self.credentials.find(&host).await?.map(|credential| HostCredential { host, credential }))
    }

    async fn account(&self, reference: &Reference) -> Result<(&oci_client::Client, RegistryAuth), RegistryError> { self.credential(reference).await.map(|held| self.connection(held.as_ref())) }

    async fn repository(&self, image: &PinnedImage) -> Result<Repository<'_>, RegistryError> {
        let reference = parse(&image.reference)?;
        let (client, auth) = match &image.credential {
            Some(held) => self.connection(Some(held)),
            None => self.account(&reference).await?,
        };
        Ok(Repository { client, reference, auth, requests: None })
    }

    fn connection(&self, held: Option<&HostCredential>) -> (&oci_client::Client, RegistryAuth) {
        held.map_or((&self.anonymous, RegistryAuth::Anonymous), |held| (&self.authenticated, (&held.credential).into()))
    }

    async fn read<T>(&self, reference: &Reference, operation: impl AsyncFn(&oci_client::Client, &RegistryAuth) -> Result<T, OciDistributionError>) -> Result<T, RegistryError> {
        let refused = match operation(&self.anonymous, &RegistryAuth::Anonymous).await {
            Ok(value) => return Ok(value),
            Err(source) => RegistryError::request(reference, source),
        };
        let held = if refused.is_unauthorized() || refused.is_rate_limited() { self.credential(reference).await? } else { None };
        match held {
            Some(held) => operation(&self.authenticated, &(&held.credential).into()).await.map_err(|source| RegistryError::request(reference, source)),
            None => Err(refused),
        }
    }

    async fn resolve(&self, reference: &Reference, wanted: Option<&Platform>, requests: (&Semaphore, NonZero<usize>)) -> Result<InspectedImage, RegistryError> {
        let anonymous = async |target: &Reference| inspect(&self.anonymous, target, (RegistryAuth::Anonymous, None), wanted, requests).await;
        let authenticated = async |held: HostCredential| inspect(&self.authenticated, reference, ((&held.credential).into(), Some(held)), wanted, requests).await;
        match anonymous(reference).await {
            Err(refused) if refused.is_unauthorized() => match self.credential(reference).await? {
                Some(held) => authenticated(held).await,
                None => Err(RegistryError::Unauthorized { reference: reference.whole(), host: Host::from(reference) }),
            },
            Err(limited) if limited.is_rate_limited() => {
                let retried = match self.credential(reference).await {
                    Ok(Some(held)) => authenticated(held).await,
                    Ok(None) => Err(limited),
                    Err(error) => Err(error),
                };
                match (retried, reference.digest().zip(self.mirrors.get(&Host::from(reference)))) {
                    (Err(error), Some((digest, mirror))) => {
                        let mirrored = Reference::with_digest(mirror.to_string(), reference.repository().to_owned(), digest.to_owned());
                        anonymous(&mirrored).await.map_err(|_| error)
                    }
                    (result, _) => result,
                }
            }
            outcome => outcome,
        }
    }
}

struct Repository<'client> {
    client: &'client oci_client::Client,
    reference: Reference,
    auth: RegistryAuth,
    requests: Option<&'client Semaphore>,
}

impl Repository<'_> {
    async fn root(&self, target: &Reference) -> Result<Root, RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let _permit = OptionFuture::from(self.requests.map(Semaphore::acquire)).await.transpose().map_err(io::Error::other)?;
        let (bytes, reported) = (|| self.client.pull_manifest_raw(target, &self.auth, MEDIA_TYPES))
            .retry(ExponentialBuilder::default().with_jitter())
            .when(is_rate_limited)
            .await
            .map_err(|source| RegistryError::request(target, source))?;
        let manifest = decode(&target.whole(), &bytes)?;
        Ok(Root { digest: digest(&target.whole(), target.digest().unwrap_or(&reported))?, bytes, manifest })
    }
}

impl Content for Repository<'_> {
    async fn manifest(&self, descriptor: &Descriptor) -> Result<(Bytes, Manifest), RegistryError> {
        match embedded(descriptor)? {
            Some(bytes) => Ok((bytes.clone().into(), decode(descriptor.digest().as_ref(), &bytes)?)),
            None => self.root(&by_digest(&self.reference, descriptor.digest())).await.map(|Root { bytes, manifest, .. }| (bytes, manifest)),
        }
    }

    async fn blob(&self, descriptor: &Descriptor) -> Result<Chunks, RegistryError> {
        if let Some(bytes) = embedded(descriptor)? {
            return Ok(stream::once(core::future::ready(Ok(bytes.into()))).boxed());
        }
        let _permit = OptionFuture::from(self.requests.map(Semaphore::acquire)).await.transpose().map_err(io::Error::other)?;
        self.client.store_auth_if_needed(self.reference.resolve_registry(), &self.auth).await;
        let layer = LayerDescriptor { digest: descriptor.digest().as_ref(), urls: descriptor.urls() };
        let chunks = self.client.pull_blob_stream(&self.reference, &layer).await.map_err(|source| RegistryError::request(&self.reference, source))?;
        Ok(chunks.map_err(OciDistributionError::from).boxed())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse(image: &str) -> Result<Reference, RegistryError> { image.parse().map_err(|source| RegistryError::Reference { image: image.to_owned(), source }) }

async fn inspect(
    client: &oci_client::Client,
    reference: &Reference,
    (auth, credential): (RegistryAuth, Option<HostCredential>),
    wanted: Option<&Platform>,
    (requests, bound): (&Semaphore, NonZero<usize>),
) -> Result<InspectedImage, RegistryError> {
    let repository = Repository { client, reference: reference.clone(), auth, requests: Some(requests) };
    let Root { digest: root, manifest, .. } = repository.root(reference).await?;
    let variants = variants(&repository, (manifest, root.clone()), wanted, bound).await?;
    Ok(InspectedImage { image: PinnedImage::new(reference, root, credential), variants })
}
