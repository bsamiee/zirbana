use core::net::Ipv4Addr;
use core::{fmt, iter};
use std::collections::HashSet;

use bollard::auth::DockerCredentials;
use bollard::query_parameters::{CreateImageOptions, InspectImageOptions};
use bollard_stubs::models::ImageInspect;
use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::{Digest, Platform};
use secrecy::ExposeSecret;
use zirbana_docker::{Change, DIGEST, Daemon, Docker, ImageSelector, PIN, Steps, Store, gone};
use zirbana_document::{Digests, Name, Pin, Registry};

use crate::ImageError;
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

    pub fn from_tunnel(backend: &Name, app: &Name, port: u16, digests: &Digests<Digest>, daemon: &Daemon) -> Result<Self, ImageError> {
        let held = match daemon.store {
            Store::Containerd => &digests.manifest,
            Store::Graph => &digests.config,
        };
        let reference = format!("{}:{port}/{backend}/{app}@{}", Ipv4Addr::LOCALHOST, digests.manifest);
        daemon.loopback.ok_or(ImageError::Untunnelled).map(|()| Self { name: held.to_string(), digest: held.clone(), source: ImageSource { reference, signer: None } })
    }

    #[must_use]
    pub fn selector(&self) -> ImageSelector { ImageSelector { name: self.name.clone(), digest: self.digest.clone() } }

    pub async fn present(&self, docker: &Docker) -> Result<bool, ImageError> {
        let Self { name, digest, .. } = self;
        let carries = |held: ImageInspect| {
            let refused = |found: &str, source: Undigest| ImageError::Undigested { image: name.clone(), found: found.to_owned(), source };
            let id = held.id.as_deref().map(|id| id.parse::<Digest>().map_err(|source| refused(id, source.into())));
            let entries = held.repo_digests.iter().flatten().map(|entry| {
                let reference = entry.parse::<Reference>().map_err(|source| refused(entry, source.into()))?;
                let stated = reference.digest().ok_or_else(|| refused(entry, Undigest::Absent))?;
                stated.parse::<Digest>().map_err(|source| refused(entry, source.into()))
            });
            iter::chain(id, entries).try_fold(false, |matched, candidate| candidate.map(|candidate| matched || &candidate == digest))
        };
        Ok(gone(docker.inspect_image(name, None::<InspectImageOptions>).await)?.map(carries).transpose()?.unwrap_or(false))
    }

    pub(crate) fn pinned(reference: &Reference, digest: Digest, signer: Option<RegistryAuth>) -> Self {
        let pinned = match reference.digest() {
            Some(_) => reference.to_string(),
            None => reference.clone_with_digest(digest.to_string()).to_string(),
        };
        Self { name: pinned.clone(), digest, source: ImageSource { reference: pinned, signer } }
    }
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

pub async fn acquire(docker: &Docker, image: &Image) -> Result<(), NEVec<ImageError>> {
    let Image { name: _, digest, source: ImageSource { reference: pulled, signer } } = image;
    if image.present(docker).await? {
        Ok(())
    } else {
        pull(docker, pulled, None, signer.as_ref()).await?;
        image.present(docker).await?.ok_or_else(|| nev![ImageError::Moved { image: pulled.clone(), digest: digest.clone() }])
    }
}

pub(crate) fn spell_platform(platform: &Platform) -> String {
    let (os, arch) = (platform.os(), platform.architecture());
    match platform.variant() {
        Some(variant) => format!("{os}/{arch}/{variant}"),
        None => format!("{os}/{arch}"),
    }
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
