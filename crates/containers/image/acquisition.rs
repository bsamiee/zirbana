use core::fmt;
use core::net::Ipv4Addr;
use std::collections::HashSet;

use bollard::auth::DockerCredentials;
use bollard::query_parameters::{CreateImageOptions, InspectImageOptions};
use bollard_stubs::models::{ImageConfig, ImageInspect, OciPlatform};
use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::ExposeSecret;
use zirbana_docker::container::ImageSelector;
use zirbana_docker::endpoint::{Daemon, Docker, Store};
use zirbana_docker::readiness::{DIGEST, PIN};
use zirbana_docker::rollout::{Change, Steps, gone};
use zirbana_document::catalog::Pin;

use crate::registry::Digests;
use zirbana_document::names::Name;
use zirbana_document::registry::Registry;

use crate::error::ImageError;
use crate::registry::Credential;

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
        Self::from_reference(reference, digest)
    }

    #[must_use]
    pub fn from_reference(reference: &str, digest: &str) -> Self {
        #[expect(clippy::expect_used, reason = "Every digest a pin of this release names is `sha256:` and 64 lowercase hex digits, which `Digest` admits")]
        let digest = digest.parse().expect("a pinned digest");
        Self { name: reference.to_owned(), digest, source: ImageSource { reference: reference.to_owned(), signer: None } }
    }

    pub fn from_tunnel(backend: &Name, app: &Name, port: u16, digests: &Digests, daemon: &Daemon) -> Result<Self, ImageError> {
        let held = match daemon.store {
            Store::Containerd => &digests.manifest,
            Store::Graph => &digests.config,
        };
        let reference = format!("{}:{port}/{backend}/{app}@{}", Ipv4Addr::LOCALHOST, digests.manifest);
        daemon.loopback.ok_or(ImageError::Untunnelled).map(|()| Self { name: held.to_string(), digest: held.clone(), source: ImageSource { reference, signer: None } })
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
            Some(_) => reference.to_string(),
            None => reference.clone_with_digest(digest.to_string()).to_string(),
        };
        Self { name: pinned.clone(), digest, source: ImageSource { reference: pinned, signer } }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub id: Digest,
    pub manifest: Option<Digest>,
    pub config: Option<ImageConfig>,
    repository_digests: Vec<Digest>,
}

impl Observation {
    #[must_use]
    pub fn carries(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) || self.repository_digests.contains(digest) }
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

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Undigest {
    #[error(transparent)]
    Reference(#[from] ParseError),
    #[error("it names no digest")]
    Absent,
    #[error(transparent)]
    Digest(#[from] OciSpecError),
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

fn repository_digests(held: &ImageInspect, image: &str) -> Result<Vec<Digest>, ImageError> {
    let refused = |found: &str, source: Undigest| ImageError::Undigested { image: image.to_owned(), found: found.to_owned(), source };
    held.repo_digests
        .iter()
        .flatten()
        .map(|entry| {
            let reference = entry.parse::<Reference>().map_err(|source| refused(entry, source.into()))?;
            reference.digest().ok_or_else(|| refused(entry, Undigest::Absent))?.parse().map_err(|source: OciSpecError| refused(entry, source.into()))
        })
        .collect()
}

pub async fn observe_image(docker: &Docker, image: &str, platform: Option<&Platform>) -> Result<Option<Observation>, ImageError> {
    let options = platform.map(|_| InspectImageOptions { manifests: true, platform: None });
    let Some(held) = gone(docker.inspect_image(image, options).await)? else { return Ok(None) };
    let repository_digests = repository_digests(&held, image)?;
    let read_digest = |found: &str| found.parse::<Digest>().map_err(|source| ImageError::Undigested { image: image.to_owned(), found: found.to_owned(), source: source.into() });
    let id = read_digest(held.id.as_deref().ok_or_else(|| ImageError::Unanswered { subject: image.to_owned() })?)?;
    let (manifest, config) = match (platform, &held.manifests) {
        (Some(platform), Some(manifests)) => {
            let options = InspectImageOptions { manifests: false, platform: Some(platform_json(platform)) };
            let Some(selected) = gone(docker.inspect_image(id.as_ref(), Some(options)).await)? else { return Ok(None) };
            let child = selected.id.as_deref().ok_or_else(|| ImageError::Unanswered { subject: image.to_owned() })?;
            match manifests.iter().any(|entry| entry.available && entry.image_data.is_some() && entry.id == child) {
                true => (Some(read_digest(child)?), selected.config),
                false => return Ok(None),
            }
        }
        (Some(wanted), None) if !on_platform(&held, wanted) => return Ok(None),
        (None, _) | (Some(_), None) => (None, held.config),
    };
    Ok(Some(Observation { id, manifest, config, repository_digests }))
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

pub(crate) fn spell_platform(platform: &Platform) -> String {
    let (os, arch) = (platform.os(), platform.architecture());
    match platform.variant() {
        Some(variant) => format!("{os}/{arch}/{variant}"),
        None => format!("{os}/{arch}"),
    }
}

fn on_platform(image: &ImageInspect, wanted: &Platform) -> bool {
    image.os.as_deref().is_some_and(|os| Os::from(os) == *wanted.os())
        && image.architecture.as_deref().is_some_and(|arch| Arch::from(arch) == *wanted.architecture())
        && wanted.variant().as_ref().is_none_or(|variant| image.variant.as_ref() == Some(variant))
        && wanted.os_version().as_ref().is_none_or(|version| image.os_version.as_ref() == Some(version))
}

pub(crate) async fn pull(docker: &Docker, reference: &str, platform: Option<&Platform>, signer: Option<&RegistryAuth>) -> Result<(), ImageError> {
    let options = CreateImageOptions { from_image: Some(reference.to_owned()), platform: platform.map_or_default(spell_platform), ..CreateImageOptions::default() };
    let credentials = signer.map(|RegistryAuth { host: _, credential }| DockerCredentials {
        username: Some(credential.user().to_owned()),
        password: Some(credential.token().expose_secret().to_owned()),
        ..DockerCredentials::default()
    });
    let pulling = docker.create_image(Some(options), None, credentials);
    pulling.try_for_each(async |_| Ok(())).await.map_err(|source| ImageError::from_registry(reference.to_owned(), source))
}
