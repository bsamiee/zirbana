use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::Itertools;
use oci_client::client::{ClientConfig, LayerDescriptor};
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OciImageIndex};
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Descriptor, Digest, Os, Platform};
use tokio::sync::Semaphore;

use crate::credentials::{AuthConfig, CredentialError, Host, HostCredential};
use crate::errors::{RegistryError, digest, is_rate_limited};
use crate::index::{Manifest, Manifests, Variant, decode, embedded, variants};
#[cfg(feature = "layout")]
use crate::layout::Layout;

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
        let reference = match reference.digest() {
            Some(held) if held == digest.as_ref() => reference.to_string(),
            _ => reference.clone_with_digest(digest.to_string()).to_string(),
        };
        Self { reference, digest, credential }
    }

    pub fn parse(image: &str) -> Result<Self, RegistryError> {
        let reference = image.parse::<Reference>().map_err(|source| RegistryError::Reference { image: image.to_owned(), source })?;
        let pinned = digest(image, reference.digest().unwrap_or_default())?;
        Ok(Self::new(&reference, pinned, None))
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
    credentials: Result<AuthConfig, CredentialError>,
    mirrors: BTreeMap<Host, Host>,
}

impl fmt::Debug for Client {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Client").field("mirrors", &self.mirrors).finish_non_exhaustive() }
}

impl Client {
    pub fn new(auth_config: Option<&str>) -> Result<Self, RegistryError> {
        let options = || ClientConfig { connect_timeout: Some(Duration::from_secs(30)), read_timeout: Some(Duration::from_mins(2)), ..ClientConfig::default() };
        Self::with_config(options, auth_config.map_or_else(|| Ok(AuthConfig::default()), str::parse), BTreeMap::from([(Host::DOCKER_HUB, Host::GOOGLE_MIRROR)]))
    }

    pub fn with_config(options: impl Fn() -> ClientConfig, credentials: Result<AuthConfig, CredentialError>, mirrors: BTreeMap<Host, Host>) -> Result<Self, RegistryError> {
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

    pub async fn publish_index(&self, reference: &Reference, index: OciImageIndex) -> Result<Digest, RegistryError> {
        let (client, auth) = self.writer(reference)?;
        let published = client.push_manifest_list(reference, &auth, index).await.map_err(|source| RegistryError::request(reference, source))?;
        digest(&reference.whole(), &published.digest)
    }

    #[cfg(feature = "layout")]
    pub async fn publish(&self, reference: &Reference, layout: &Layout) -> Result<Digest, RegistryError> {
        let (client, auth) = self.writer(reference)?;
        client.store_auth_if_needed(reference.resolve_registry(), &auth).await;
        layout.publish(client, reference, &auth).await
    }

    pub fn credential(&self, reference: &Reference) -> Result<Option<HostCredential>, RegistryError> {
        let host = Host::from(reference);
        match &self.credentials {
            Ok(config) => Ok(config.auths.get(&host).cloned().map(|credential| HostCredential { host, credential })),
            Err(invalid) => Err(RegistryError::Credential { reference: reference.whole(), host, source: Box::new(invalid.clone()) }),
        }
    }

    fn writer(&self, reference: &Reference) -> Result<(&oci_client::Client, RegistryAuth), RegistryError> {
        Ok(match self.credential(reference)? {
            Some(held) => (&self.authenticated, held.credential.auth()),
            None => (&self.anonymous, RegistryAuth::Anonymous),
        })
    }

    async fn read<T>(&self, reference: &Reference, operation: impl AsyncFn(&oci_client::Client, &RegistryAuth) -> Result<T, OciDistributionError>) -> Result<T, RegistryError> {
        let refused = match operation(&self.anonymous, &RegistryAuth::Anonymous).await {
            Ok(value) => return Ok(value),
            Err(source) => RegistryError::request(reference, source),
        };
        match (refused.is_unauthorized() || refused.is_rate_limited()).then(|| self.credential(reference)).transpose()?.flatten() {
            Some(held) => operation(&self.authenticated, &held.credential.auth()).await.map_err(|source| RegistryError::request(reference, source)),
            None => Err(refused),
        }
    }

    async fn resolve(&self, reference: &Reference, wanted: Option<&Platform>, requests: (&Semaphore, NonZero<usize>)) -> Result<InspectedImage, RegistryError> {
        let anonymous = async |target: &Reference| inspect(&self.anonymous, target, (&RegistryAuth::Anonymous, None), wanted, requests).await;
        let authenticated = async |held: HostCredential| {
            let auth = held.credential.auth();
            inspect(&self.authenticated, reference, (&auth, Some(held)), wanted, requests).await
        };
        match anonymous(reference).await {
            Err(refused) if refused.is_unauthorized() => match self.credential(reference)? {
                Some(held) => authenticated(held).await,
                None => Err(RegistryError::Unauthorized { reference: reference.whole(), host: Host::from(reference) }),
            },
            Err(limited) if limited.is_rate_limited() => {
                let retried = match self.credential(reference) {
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
    reference: &'client Reference,
    auth: &'client RegistryAuth,
    requests: &'client Semaphore,
}

impl Repository<'_> {
    async fn pull(&self, target: &Reference) -> Result<(Manifest, String), RegistryError> {
        const MEDIA_TYPES: &[&str] = &[IMAGE_MANIFEST_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE];
        let _permit = self.requests.acquire().await.map_err(io::Error::other)?;
        let (bytes, reported) = (|| self.client.pull_manifest_raw(target, self.auth, MEDIA_TYPES))
            .retry(ExponentialBuilder::default().with_jitter())
            .when(is_rate_limited)
            .await
            .map_err(|source| RegistryError::request(target, source))?;
        Ok((decode(&target.whole(), &bytes)?, reported))
    }
}

impl Manifests for Repository<'_> {
    async fn manifest(&self, descriptor: &Descriptor) -> Result<Manifest, RegistryError> {
        match embedded(descriptor)? {
            Some(bytes) => decode(descriptor.digest().as_ref(), &bytes),
            None => self.pull(&self.reference.clone_with_digest(descriptor.digest().to_string())).await.map(|(manifest, _)| manifest),
        }
    }

    async fn configuration(&self, descriptor: &Descriptor) -> Result<Vec<u8>, RegistryError> {
        let _permit = self.requests.acquire().await.map_err(io::Error::other)?;
        let mut bytes = Vec::new();
        let layer = LayerDescriptor { digest: descriptor.digest().as_ref(), urls: descriptor.urls() };
        self.client.pull_blob(self.reference, &layer, &mut bytes).await.map_err(|source| RegistryError::request(self.reference, source))?;
        Ok(bytes)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn inspect(
    client: &oci_client::Client,
    reference: &Reference,
    (auth, credential): (&RegistryAuth, Option<HostCredential>),
    wanted: Option<&Platform>,
    (requests, bound): (&Semaphore, NonZero<usize>),
) -> Result<InspectedImage, RegistryError> {
    let repository = Repository { client, reference, auth, requests };
    let (manifest, reported) = repository.pull(reference).await?;
    let root = digest(&reference.whole(), reference.digest().unwrap_or(&reported))?;
    let variants = variants(&repository, (manifest, root.clone()), wanted, bound).await?;
    Ok(InspectedImage { image: PinnedImage::new(reference, root, credential), variants })
}
