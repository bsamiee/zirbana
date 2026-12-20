use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap, HashSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use oci_client::client::ClientConfig;
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::manifest::{
    IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OciImageIndex, OciManifest,
};
use oci_client::secrets;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, ImageConfiguration, Os, Platform};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::Semaphore;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::literal;
use zirbana_document::registry::{DOCKER_AUTH_CONFIG, Registry};
use zirbana_document::secret::Secret;

use crate::acquisition::{Image, RegistryAuth, matches_platform, runnable_platform};
use crate::error::{Call, ImageError};
use crate::registry::AuthConfig;

#[derive(Debug)]
pub struct InspectedImage {
    pub image: Image,
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
    pub config: Digest,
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

impl super::Client {
    pub fn new(held: Option<&SecretString>) -> Result<Self, ImageError> {
        let options = || ClientConfig { connect_timeout: Some(Duration::from_secs(30)), read_timeout: Some(Duration::from_mins(2)), ..ClientConfig::default() };
        let host = Registry::try_new("mirror.gcr.io")?;
        let origins = ["docker.io", "registry-1.docker.io"].into_iter().map(|origin| Registry::try_new(origin).map(|origin| (origin, host.clone())));
        let mirrors = origins.collect::<Result<_, _>>()?;
        Self::with_config(options, held.map_or_else(|| Ok(AuthConfig::default()), |text| text.expose_secret().parse()), mirrors)
    }

    pub fn with_config(options: impl Fn() -> ClientConfig, credentials: Result<AuthConfig, super::AuthConfigError>, mirrors: BTreeMap<Registry, Registry>) -> Result<Self, ImageError> {
        let client = || oci_client::Client::try_from(ClientConfig { platform_resolver: None, ..options() }).map_err(|source| ImageError::RegistryClient { source: Box::new(source) });
        Ok(Self { anonymous: client()?, authenticated: client()?, credentials, mirrors })
    }

    pub async fn inspect_all<'read>(&self, references: impl IntoIterator<Item = &'read Reference>, bound: NonZero<usize>) -> HashMap<&'read Reference, Result<InspectedImage, ImageError>> {
        let requests = &Semaphore::new(bound.get());
        let references = references.into_iter().collect::<HashSet<_>>();
        stream::iter(references).map(async |reference| (reference, self.resolve(reference, None, requests, bound).await)).buffer_unordered(bound.get()).collect().await
    }

    pub async fn inspect(&self, reference: &Reference, platform: Option<&Platform>, bound: NonZero<usize>) -> Result<InspectedImage, ImageError> {
        self.resolve(reference, platform, &Semaphore::new(bound.get()), bound).await
    }

    pub async fn fetch_digest(&self, reference: &Reference) -> Result<Digest, ImageError> {
        let digest = self.read(reference, async |client, auth| client.fetch_manifest_digest(reference, auth).await).await?;
        Call::Manifest { reference: reference.whole() }.digest(digest)
    }

    pub async fn list_tags(&self, reference: &Reference) -> Result<Vec<String>, ImageError> {
        self.read(reference, async |client, auth| client.list_tags(reference, auth, None, None).await.map(|listed| listed.tags)).await
    }

    pub async fn referrers(&self, reference: &Reference, artifact_type: Option<&str>) -> Result<OciImageIndex, ImageError> {
        self.read(reference, async |client, auth| {
            client.store_auth_if_needed(reference.resolve_registry(), auth).await;
            client.pull_referrers(reference, artifact_type).await
        })
        .await
    }

    pub async fn publish_index(&self, reference: &Reference, index: OciImageIndex) -> Result<Digest, ImageError> {
        let (client, auth) = self.client(reference)?;
        let published = client.push_manifest_list(reference, &auth, index).await.map_err(|source| ImageError::manifest(reference, source))?;
        Call::Manifest { reference: reference.whole() }.digest(published.digest)
    }

    pub(super) fn signer(&self, reference: &Reference) -> Result<Option<RegistryAuth>, ImageError> {
        let host = Registry::try_from(reference)?;
        match &self.credentials {
            Ok(config) => Ok(config.auths.get(&host).cloned().map(|credential| RegistryAuth { host, credential })),
            Err(invalid) => Err(ImageError::Unsigned { reference: reference.whole(), host, source: Box::new(invalid.clone()) }),
        }
    }

    fn client(&self, reference: &Reference) -> Result<(&oci_client::Client, secrets::RegistryAuth), ImageError> {
        Ok(match self.signer(reference)? {
            Some(signer) => (&self.authenticated, signer.credential.oci()),
            None => (&self.anonymous, secrets::RegistryAuth::Anonymous),
        })
    }

    async fn read<T>(&self, reference: &Reference, operation: impl AsyncFn(&oci_client::Client, &secrets::RegistryAuth) -> Result<T, OciDistributionError>) -> Result<T, ImageError> {
        match operation(&self.anonymous, &secrets::RegistryAuth::Anonymous).await {
            Ok(value) => Ok(value),
            Err(error) if refused(&error) || rate_limited(&error) => match self.signer(reference)? {
                Some(signer) => operation(&self.authenticated, &signer.credential.oci()).await.map_err(|source| ImageError::manifest(reference, source)),
                None => Err(ImageError::manifest(reference, error)),
            },
            Err(error) => Err(ImageError::manifest(reference, error)),
        }
    }

    async fn resolve(&self, reference: &Reference, want: Option<&Platform>, requests: &Semaphore, bound: NonZero<usize>) -> Result<InspectedImage, ImageError> {
        let anonymous = async |target: &Reference| inspect(&self.anonymous, target, &secrets::RegistryAuth::Anonymous, want, requests, bound).await;
        let found = anonymous(reference).await;
        let authenticated = async |signer: RegistryAuth| {
            let (digest, variants) = inspect(&self.authenticated, reference, &signer.credential.oci(), want, requests, bound).await?;
            Ok(InspectedImage { image: Image::pinned(reference, digest, Some(signer)), variants })
        };
        match found {
            Ok((digest, variants)) => Ok(InspectedImage { image: Image::pinned(reference, digest, None), variants }),
            Err(ImageError::Manifest { source, .. }) if refused(&source) => {
                let Some(signer) = self.signer(reference)? else {
                    let within = Box::new(Subject::Secret(Secret::Named(literal!(VariableName, DOCKER_AUTH_CONFIG))));
                    return Err(Refusal::Unresolved { subject: Subject::Image(reference.whole()), names: Subject::Registry(Registry::try_from(reference)?), within }.into());
                };
                authenticated(signer).await
            }
            Err(failed) if throttled(&failed) => {
                let retried = match self.signer(reference) {
                    Ok(Some(signer)) => authenticated(signer).await,
                    Ok(None) => Err(failed),
                    Err(error) => Err(error),
                };
                match (retried, reference.digest().zip(self.mirrors.get(&Registry::try_from(reference)?))) {
                    (Err(error), Some((digest, host))) => {
                        let mirror = Reference::with_digest(host.to_string(), reference.repository().to_owned(), digest.to_owned());
                        match anonymous(&mirror).await {
                            Ok((resolved, variants)) => Ok(InspectedImage { image: Image::pinned(&mirror, resolved, None), variants }),
                            Err(_) => Err(error),
                        }
                    }
                    (result, _) => result,
                }
            }
            Err(failed) => Err(failed),
        }
    }
}

pub(crate) fn throttled(error: &ImageError) -> bool { matches!(error, ImageError::Manifest { source, .. } if rate_limited(source)) }

fn rate_limited(source: &OciDistributionError) -> bool {
    matches!(source, OciDistributionError::AuthenticationFailure { status: 429, .. } | OciDistributionError::RegistryError { code: 429, .. } | OciDistributionError::ServerError { code: 429, .. })
        || matches!(source, OciDistributionError::RegistryError { envelope, .. } if envelope.errors.iter().any(|error| matches!(error.code, OciErrorCode::Toomanyrequests)))
}

pub(crate) fn refused(source: &OciDistributionError) -> bool {
    matches!(
        source,
        OciDistributionError::UnauthorizedError { .. }
            | OciDistributionError::AuthenticationFailure { status: 401 | 403, .. }
            | OciDistributionError::RegistryError { code: 401 | 403, .. }
            | OciDistributionError::ServerError { code: 401 | 403, .. }
    ) || matches!(source, OciDistributionError::RegistryError { envelope, .. } if envelope.errors.iter().any(|error| matches!(error.code, OciErrorCode::Unauthorized | OciErrorCode::Denied)))
}

pub(super) async fn inspect(
    client: &oci_client::Client,
    reference: &Reference,
    auth: &secrets::RegistryAuth,
    want: Option<&Platform>,
    requests: &Semaphore,
    bound: NonZero<usize>,
) -> Result<(Digest, Vec<Variant>), ImageError> {
    let pull_manifest = async |target: &Reference| {
        let _permit = requests.acquire().await.map_err(std::io::Error::other)?;
        (|| client.pull_manifest(target, auth))
            .retry(ExponentialBuilder::default().with_jitter())
            .when(rate_limited)
            .await
            .map_err(|source| ImageError::manifest(target, source))
    };
    let (first, reported) = pull_manifest(reference).await?;
    let call = Call::Manifest { reference: reference.whole() };
    let root = call.digest(reference.digest().map_or_else(|| reported.clone(), str::to_owned))?;
    let mut visited = HashMap::from([(reported, vec![None])]);
    visited.entry(root.as_ref().to_owned()).or_insert_with(|| vec![None]);
    let mut read = vec![(first, root.clone(), None)];
    let mut variants = Vec::new();
    while !read.is_empty() {
        let mut pending = Vec::new();
        let mut images = Vec::new();
        for (found, digest, described) in read {
            match found {
                OciManifest::Image(image) if image.artifact_type.is_none() && matches!(image.config.media_type.as_str(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                    images.push((image, digest, described));
                }
                OciManifest::ImageIndex(index) =>
                    for entry in index.manifests.into_iter().filter(|entry| {
                        entry.artifact_type.is_none()
                            && entry.annotations.as_ref().and_then(|annotations| annotations.get("vnd.docker.reference.type")).is_none_or(|kind| kind != "attestation-manifest")
                    }) {
                        let platform = entry.platform.or_else(|| described.clone());
                        let follows = match entry.media_type.as_str() {
                            OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE => true,
                            OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE =>
                                platform.clone().map(decoded).is_none_or(|platform| runnable_platform(&platform) && want.is_none_or(|want| matches_platform(&platform, want))),
                            _ => false,
                        };
                        if follows {
                            let platforms = visited.entry(entry.digest.clone()).or_default();
                            if !platforms.contains(&platform) {
                                platforms.push(platform.clone());
                                pending.push((entry.digest, platform));
                            }
                        }
                    },
                OciManifest::Image(_) => {}
            }
        }
        let configured = stream::iter(images).map(async |(image, digest, described)| {
            let platform = match described {
                Some(platform) => decoded(platform),
                None => {
                    let _permit = requests.acquire().await.map_err(std::io::Error::other)?;
                    let mut bytes = Vec::new();
                    let config_call = Call::Configuration { reference: reference.whole(), digest: image.config.digest.clone() };
                    client.pull_blob(reference, &image.config, &mut bytes).await.map_err(|source| ImageError::Manifest { call: config_call.clone(), source: Box::new(source) })?;
                    let config = zirbana_document::wire::read::<ImageConfiguration>(&bytes).map_err(|source| ImageError::Undecoded { call: config_call, source })?;
                    let mut platform = Platform::default();
                    platform
                        .set_architecture(config.architecture().clone())
                        .set_os(config.os().clone())
                        .set_variant(config.variant().clone())
                        .set_os_version(config.os_version().clone())
                        .set_os_features(config.os_features().clone());
                    platform
                }
            };
            (runnable_platform(&platform) && want.is_none_or(|want| matches_platform(&platform, want)))
                .then(|| call.digest(image.config.digest).map(|config| Variant { platform, manifest: digest, config }))
                .transpose()
        });
        for variant in configured.buffered(bound.get()).try_collect::<Vec<_>>().await?.into_iter().flatten() {
            if !variants.contains(&variant) {
                variants.push(variant);
            }
        }
        read = stream::iter(pending)
            .map(async |(child, platform)| {
                let digest = call.digest(child)?;
                let target = reference.clone_with_digest(digest.as_ref().to_owned());
                let (manifest, _) = pull_manifest(&target).await?;
                Ok::<_, ImageError>((manifest, digest, platform))
            })
            .buffered(bound.get())
            .try_collect()
            .await?;
    }
    Ok((root, variants))
}

fn decoded(oci_client::manifest::Platform { architecture, os, os_version, os_features, variant, features }: oci_client::manifest::Platform) -> Platform {
    let mut platform = Platform::default();
    platform.set_architecture(architecture).set_os(os).set_os_version(os_version).set_os_features(os_features).set_variant(variant).set_features(features);
    platform
}
