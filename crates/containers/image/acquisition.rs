use core::fmt;
use core::net::Ipv4Addr;
use std::collections::HashSet;

use bollard::models::{Identity, ImageConfig, ImageInspect, ImageManifestSummaryKindEnum, OciPlatform};
use bollard::query_parameters::{CreateImageOptions, InspectImageOptions};
use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os, Platform};
use zirbana_docker::container::ImageSelector;
use zirbana_docker::endpoint::{Daemon, Docker};
use zirbana_docker::readiness::{DIGEST, PIN};
use zirbana_docker::rollout::{Change, Steps, gone};
use zirbana_document::catalog::Pin;
use zirbana_document::names::Name;
use zirbana_document::registry::Registry;

use crate::error::{Call, ImageError};
use crate::registry::{Credential, Digests};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub digest: Digest,
    pub source: ImageSource,
}

impl Image {
    #[must_use]
    pub fn resolve(image: impl Into<Pin>) -> Self {
        let Pin { reference, digest } = image.into();
        Self::pinned(&reference, digest, None)
    }

    #[must_use]
    pub fn from_reference(reference: &str, digest: &str) -> Self {
        #[expect(clippy::expect_used, reason = "Every digest a pin of this release names is `sha256:` and 64 lowercase hex digits, which `Digest` admits")]
        let digest = digest.parse().expect("a pinned digest");
        Self { name: reference.to_owned(), digest, source: ImageSource { reference: reference.to_owned(), signer: None } }
    }

    pub fn from_tunnel(backend: &Name, app: &Name, port: u16, digests: &Digests, daemon: &Daemon) -> Result<Self, ImageError> {
        daemon
            .loopback
            .then(|| {
                let held = digests.native_id(daemon.store);
                let reference = format!("{}:{port}/{backend}/{app}@{}", Ipv4Addr::LOCALHOST, digests.manifest);
                Self { name: held.to_string(), digest: held.clone(), source: ImageSource { reference, signer: None } }
            })
            .ok_or(ImageError::Untunnelled)
    }

    #[must_use]
    pub fn selector(&self) -> ImageSelector { ImageSelector { name: self.name.clone(), digest: self.digest.clone() } }

    pub async fn present(&self, docker: &Docker) -> Result<bool, ImageError> { self.present_as(docker, &self.name).await }

    pub async fn present_as(&self, docker: &Docker, image: &str) -> Result<bool, ImageError> { Ok(observe_image(docker, image, None).await?.is_some_and(|held| held.carries(&self.digest))) }

    pub async fn acquire_for(&self, docker: &Docker, platform: &Platform) -> Result<Observation, ImageError> { self.acquire(docker, Some(platform)).await }

    async fn acquire(&self, docker: &Docker, platform: Option<&Platform>) -> Result<Observation, ImageError> {
        let observed = async || observe_image(docker, &self.name, platform).await.map(|held| held.filter(|held| held.carries(&self.digest)));
        match observed().await? {
            Some(held) => Ok(held),
            None => {
                pull(docker, &self.source.reference, platform, self.source.signer.as_ref()).await?;
                observed().await?.ok_or_else(|| ImageError::Moved { image: self.source.reference.clone(), digest: self.digest.clone() })
            }
        }
    }

    pub(crate) fn pinned(reference: &Reference, digest: Digest, signer: Option<RegistryAuth>) -> Self {
        let pinned = match reference.digest() {
            Some(existing) if existing == digest.as_ref() => reference.to_string(),
            _ => reference.clone_with_digest(digest.to_string()).to_string(),
        };
        Self { name: pinned.clone(), digest, source: ImageSource { reference: pinned, signer } }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub id: Digest,
    pub manifest: Option<Digest>,
    pub config: Option<ImageConfig>,
    pub identity: Option<Identity>,
    repository_digests: Vec<Digest>,
}

impl Observation {
    #[must_use]
    pub fn carries(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) || self.repository_digests.contains(digest) }

    #[must_use]
    pub fn selector(&self) -> ImageSelector { ImageSelector { name: self.id.to_string(), digest: self.id.clone() } }
}

#[derive(Clone, PartialEq, Eq)]
pub struct RegistryAuth {
    pub host: Registry,
    pub credential: Credential,
}

impl fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { host, credential: _ } = self;
        f.debug_struct("RegistryAuth").field("host", host).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{reference}{}", signer.iter().format_with("", |RegistryAuth { host, credential: _ }, write| write(&format_args!(" signed by {host}"))))]
pub struct ImageSource {
    pub reference: String,
    pub signer: Option<RegistryAuth>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn select_acquisitions<'image>(steps: &Steps, images: impl IntoIterator<Item = &'image Image>) -> Vec<Image> {
    let changes = steps.waves.iter().flatten().flat_map(Change::units);
    let probed = changes.clone().any(Change::needs_helper).then(|| Image::from_reference(PIN, DIGEST));
    let wanted = changes
        .filter_map(|change| match change {
            Change::Create(row) | Change::Recreate { wanted: row, .. } => Some((row.image.name.as_str(), &row.image.digest)),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let chosen = images.into_iter().filter(|image| wanted.contains(&(image.name.as_str(), &image.digest))).cloned();
    chosen
        .chain(probed)
        .sorted_by(|left, right| (&left.name, left.digest.as_ref()).cmp(&(&right.name, right.digest.as_ref())))
        .dedup_by(|left, right| left.name == right.name && left.digest == right.digest)
        .collect()
}

pub async fn acquire(docker: &Docker, image: &Image) -> Result<(), NEVec<ImageError>> { image.acquire(docker, None).await.map(drop).map_err(NEVec::new) }

pub async fn observe_image(docker: &Docker, image: &str, platform: Option<&Platform>) -> Result<Option<Observation>, ImageError> {
    let options = platform.map(|_| InspectImageOptions { manifests: true, platform: None });
    let Some(held) = gone(docker.inspect_image(image, options).await)? else { return Ok(None) };
    let call = Call::Inspect { image: image.to_owned() };
    let repository_digests = held
        .repo_digests
        .iter()
        .flatten()
        .map(|name| {
            let reference = name.parse::<Reference>().map_err(|source| ImageError::Reference { image: name.clone(), source })?;
            call.digest(reference.digest().ok_or_else(|| ImageError::Unanswered { subject: name.clone() })?.to_owned())
        })
        .collect::<Result<_, _>>()?;
    let missing = || ImageError::Unanswered { subject: image.to_owned() };
    let id = call.digest(held.id.clone().ok_or_else(missing)?)?;
    let (manifest, config, identity) = match (platform, &held.manifests) {
        (Some(platform), Some(manifests)) => {
            let candidates = manifests
                .iter()
                .filter(|entry| entry.available && matches!(entry.kind, None | Some(ImageManifestSummaryKindEnum::IMAGE)))
                .filter_map(|entry| {
                    let data = entry.image_data.as_ref()?;
                    decode_platform(&data.platform).filter(|variant| matches_platform(variant, platform)).map(|_| (entry, data))
                })
                .collect::<Vec<_>>();
            match candidates.as_slice() {
                [] => return Ok(None),
                [(entry, data)] if entry.id.as_str() == id.as_ref() => (Some(id.clone()), held.config, held.identity.or_else(|| data.identity.clone())),
                _ => {
                    let inspection = InspectImageOptions { manifests: false, platform: Some(platform_json(platform)) };
                    let Some(selected) = gone(docker.inspect_image(id.as_ref(), Some(inspection)).await)? else { return Ok(None) };
                    let child = selected.id.ok_or_else(missing)?;
                    match candidates.into_iter().find(|(entry, _)| entry.id == child) {
                        Some((_, data)) => (Some(call.digest(child)?), selected.config, selected.identity.or_else(|| data.identity.clone())),
                        None => return Ok(None),
                    }
                }
            }
        }
        (Some(wanted), None) if !on_platform(&held, wanted) => return Ok(None),
        (None, _) | (Some(_), None) => (None, held.config, held.identity),
    };
    Ok(Some(Observation { id, manifest, config, identity, repository_digests }))
}

#[expect(clippy::expect_used, reason = "OCI platform serializes only strings and string arrays")]
pub(crate) fn platform_json(platform: &Platform) -> String {
    let platform = OciPlatform {
        architecture: Some(platform.architecture().to_string()),
        os: Some(platform.os().to_string()),
        variant: platform.variant().clone(),
        os_version: platform.os_version().clone(),
        os_features: platform.os_features().clone(),
    };
    serde_json::to_string(&platform).expect("serializable OCI platform")
}

#[must_use]
pub fn spell_platform(platform: &Platform) -> String {
    let (os, arch) = (platform.os(), platform.architecture());
    match platform.variant() {
        Some(variant) => format!("{os}/{arch}/{variant}"),
        None => format!("{os}/{arch}"),
    }
}

#[must_use]
pub fn parse_platform(written: &str) -> Option<Platform> {
    let mut parts = written.split('/');
    let (os, arch, variant) = (Os::from(parts.next()?), Arch::from(parts.next()?), parts.next());
    match (os, arch, variant, parts.next()) {
        (Os::Other(_), _, _, _) | (_, Arch::Other(_), _, _) | (_, _, Some(""), _) | (_, _, _, Some(_)) => None,
        (os, arch, variant, None) => {
            let mut platform = Platform::default();
            platform.set_os(os).set_architecture(arch).set_variant(variant.map(str::to_owned));
            Some(platform)
        }
    }
}

#[must_use]
pub fn matches_platform(available: &Platform, wanted: &Platform) -> bool {
    fn variant(platform: &Platform) -> Option<&str> {
        nonempty(platform.variant().as_deref()).or(match platform.architecture() {
            Arch::Amd64 => Some("v1"),
            Arch::ARM64 => Some("v8"),
            Arch::ARM => Some("v7"),
            _ => None,
        })
    }
    available.os() == wanted.os()
        && available.architecture() == wanted.architecture()
        && variant(available) == variant(wanted)
        && nonempty(wanted.os_version().as_deref()).is_none_or(|version| nonempty(available.os_version().as_deref()) == Some(version))
        && wanted.os_features().iter().flatten().all(|feature| available.os_features().as_ref().is_some_and(|features| features.contains(feature)))
}

pub(crate) fn runnable_platform(platform: &Platform) -> bool {
    !matches!(platform.os(), Os::Other(os) if os.is_empty() || os == "unknown")
        && !matches!(platform.architecture(), Arch::Other(arch) if arch.is_empty() || arch == "unknown")
}

fn nonempty(value: Option<&str>) -> Option<&str> { value.filter(|text| !text.is_empty()) }

fn on_platform(image: &ImageInspect, wanted: &Platform) -> bool {
    decode_platform(&OciPlatform { os: image.os.clone(), architecture: image.architecture.clone(), variant: image.variant.clone(), os_version: image.os_version.clone(), os_features: None })
        .is_some_and(|available| matches_platform(&available, wanted))
}

fn decode_platform(platform: &OciPlatform) -> Option<Platform> {
    let mut decoded = Platform::default();
    decoded
        .set_os(Os::from(nonempty(platform.os.as_deref())?))
        .set_architecture(Arch::from(nonempty(platform.architecture.as_deref())?))
        .set_variant(nonempty(platform.variant.as_deref()).map(str::to_owned))
        .set_os_version(nonempty(platform.os_version.as_deref()).map(str::to_owned))
        .set_os_features(platform.os_features.clone());
    Some(decoded)
}

pub(crate) async fn pull(docker: &Docker, reference: &str, platform: Option<&Platform>, signer: Option<&RegistryAuth>) -> Result<(), ImageError> {
    let options = CreateImageOptions { from_image: Some(reference.to_owned()), platform: platform.map_or_default(spell_platform), ..CreateImageOptions::default() };
    let credentials = signer.map(|RegistryAuth { host: _, credential }| credential.docker());
    let pulling = docker.create_image(Some(options), None, credentials);
    pulling.try_for_each(async |_| Ok(())).await.map_err(|source| ImageError::from_registry(reference.to_owned(), source))
}
