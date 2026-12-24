use core::pin::pin;

use bollard::auth::DockerCredentials;
use bollard::models::{ImageConfig, ImageInspect, ImageManifestSummaryKindEnum, OciPlatform, SystemInfo};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions};
use futures::{TryStreamExt, future};
use nonempty_collections::NEVec;
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::ExposeSecret;
use tempfile::NamedTempFile;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::io::ReaderStream;
use zirbana_registry::{Credential, Layout, PinnedImage, Variant, platforms};

use crate::client::{Daemon, Docker};
use crate::errors::{DockerError, found};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageStore {
    Containerd,
    GraphDriver,
}

impl From<&SystemInfo> for ImageStore {
    fn from(info: &SystemInfo) -> Self {
        const SNAPSHOTTER: [&str; 2] = ["driver-type", "io.containerd.snapshotter.v1"];
        if info.driver_status.iter().flatten().any(|pair| *pair == SNAPSHOTTER) { Self::Containerd } else { Self::GraphDriver }
    }
}

impl ImageStore {
    const fn image_id(self, variant: &Variant) -> &Digest {
        match self {
            Self::Containerd => &variant.manifest,
            Self::GraphDriver => &variant.config,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReference {
    pub name: String,
    pub digest: Digest,
}

impl From<&PinnedImage> for ImageReference {
    fn from(image: &PinnedImage) -> Self { Self { name: image.reference.clone(), digest: image.digest.clone() } }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub id: Digest,
    pub manifest: Option<Digest>,
    pub config: Option<ImageConfig>,
    repository_digests: Vec<Digest>,
}

impl Image {
    #[must_use]
    pub fn has_digest(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) || self.repository_digests.contains(digest) }

    #[must_use]
    pub fn reference(&self) -> ImageReference { ImageReference { name: self.id.to_string(), digest: self.id.clone() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Docker {
    pub(crate) async fn image_for(&self, reference: &ImageReference) -> Result<Image, DockerError> {
        let ImageReference { name, digest } = reference;
        let held = self.image(name, None).await?.ok_or_else(|| DockerError::ImageMissing { digest: digest.clone() })?;
        held.has_digest(digest).then_some(held).ok_or_else(|| DockerError::ImageChanged { image: name.clone(), digest: digest.clone() })
    }

    pub async fn image(&self, name: &str, platform: Option<&Platform>) -> Result<Option<Image>, DockerError> {
        let digest = |text: String| text.parse::<Digest>().map_err(|_| DockerError::missing(format!("digest of image {name}")));
        let options = platform.map(|_| InspectImageOptions { manifests: true, platform: None });
        let Some(held) = found(self.api().inspect_image(name, options).await)? else { return Ok(None) };
        let repository_digests = held.repo_digests.iter().flatten().filter_map(|reference| reference.rsplit_once('@')).map(|(_, text)| digest(text.to_owned())).collect::<Result<_, _>>()?;
        let id = digest(held.id.clone().unwrap_or_default())?;
        let (manifest, config) = match (platform, &held.manifests) {
            (Some(platform), Some(manifests)) => {
                let candidates = manifests
                    .iter()
                    .filter(|entry| entry.available && matches!(entry.kind, None | Some(ImageManifestSummaryKindEnum::IMAGE)))
                    .filter(|entry| entry.image_data.as_ref().and_then(|data| decode(&data.platform)).is_some_and(|variant| platforms::matches(&variant, platform)))
                    .collect::<Vec<_>>();
                match candidates.as_slice() {
                    [] => return Ok(None),
                    [entry] if entry.id.as_str() == id.as_ref() => (Some(id.clone()), held.config),
                    _ => {
                        let selecting = InspectImageOptions { manifests: false, platform: Some(encode(platform)?) };
                        let Some(selected) = found(self.api().inspect_image(id.as_ref(), Some(selecting)).await)? else { return Ok(None) };
                        let child = selected.id.unwrap_or_default();
                        if !candidates.iter().any(|entry| entry.id == child) {
                            return Ok(None);
                        }
                        (Some(digest(child)?), selected.config)
                    }
                }
            }
            (Some(wanted), None) if !runs_on(&held, wanted) => return Ok(None),
            (None, _) | (Some(_), None) => (None, held.config),
        };
        Ok(Some(Image { id, manifest, config, repository_digests }))
    }
}

fn encode(platform: &Platform) -> Result<String, DockerError> {
    Ok(serde_json::to_string(&OciPlatform {
        architecture: Some(platform.architecture().to_string()),
        os: Some(platform.os().to_string()),
        variant: platform.variant().clone(),
        os_version: platform.os_version().clone(),
        os_features: platform.os_features().clone(),
    })?)
}

fn decode(platform: &OciPlatform) -> Option<Platform> {
    let stated = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
    let mut decoded = Platform::default();
    decoded
        .set_os(Os::from(stated(&platform.os)?.as_str()))
        .set_architecture(Arch::from(stated(&platform.architecture)?.as_str()))
        .set_variant(stated(&platform.variant))
        .set_os_version(stated(&platform.os_version))
        .set_os_features(platform.os_features.clone());
    Some(decoded)
}

fn runs_on(image: &ImageInspect, wanted: &Platform) -> bool {
    decode(&OciPlatform { os: image.os.clone(), architecture: image.architecture.clone(), variant: image.variant.clone(), os_version: image.os_version.clone(), os_features: None })
        .is_some_and(|available| platforms::matches(&available, wanted))
}

// --- [REGISTRIES]

impl Docker {
    pub async fn acquire(&self, image: &PinnedImage, platform: Option<&Platform>) -> Result<Image, DockerError> {
        let observe = async || self.image(&image.reference, platform).await.map(|held| held.filter(|held| held.has_digest(&image.digest)));
        match observe().await? {
            Some(held) => Ok(held),
            None => {
                self.pull(&image.reference, platform, image.credential.as_ref().map(|held| &held.credential)).await?;
                observe().await?.ok_or_else(|| DockerError::ImageChanged { image: image.reference.clone(), digest: image.digest.clone() })
            }
        }
    }

    async fn pull(&self, reference: &str, platform: Option<&Platform>, credential: Option<&Credential>) -> Result<(), DockerError> {
        let options =
            CreateImageOptions { from_image: Some(reference.to_owned()), platform: platform.map_or_default(|platform| platforms::display(platform).to_string()), ..CreateImageOptions::default() };
        let pulling = self.api().create_image(Some(options), None, credential.map(credentials));
        pulling.try_for_each(async |_| Ok(())).await.map_err(DockerError::operation("pull", reference))
    }
}

fn credentials(credential: &Credential) -> DockerCredentials {
    let token = Some(credential.token().expose_secret().to_owned());
    match credential.user() {
        Some(user) => DockerCredentials { username: Some(user.to_owned()), password: token, ..DockerCredentials::default() },
        None => DockerCredentials { registrytoken: token, ..DockerCredentials::default() },
    }
}

// --- [LAYOUTS]

const TRANSFER_BUFFER: usize = 256 * 1024;

impl Docker {
    pub async fn export_image(&self, digest: &Digest, platforms: &NEVec<Platform>) -> Result<Layout, DockerError> {
        let checked = future::join_all(platforms.iter().map(async |platform| {
            let held = self.image(digest.as_ref(), Some(platform)).await?.filter(|held| held.has_digest(digest));
            held.map(|held| (platform, held)).ok_or_else(|| DockerError::ImageMissing { digest: digest.clone() })
        }));
        let expected = checked.await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let file = NamedTempFile::new()?;
        let mut output = BufWriter::with_capacity(TRANSFER_BUFFER, tokio::fs::File::from_std(file.reopen()?));
        let options = ExportImageOptions { platform: Some(platforms.iter().map(encode).collect::<Result<_, _>>()?) };
        let mut chunks = pin!(self.api().export_image(digest.as_ref(), Some(options)));
        while let Some(bytes) = chunks.try_next().await.map_err(DockerError::operation("export image", digest))? {
            output.write_all(&bytes).await?;
        }
        output.flush().await?;
        drop(output);
        let layout = Layout::read(file).await?;
        expected.into_iter().try_for_each(|(platform, held)| {
            let variant = layout.variant(platform)?;
            let (wanted, actual) = held.manifest.as_ref().map_or((&held.id, &variant.config), |manifest| (manifest, &variant.manifest));
            (wanted == actual).ok_or_else(|| DockerError::ImageChanged { image: actual.to_string(), digest: wanted.clone() })
        })?;
        Ok(layout)
    }

    pub async fn import_image(&self, layout: &Layout, daemon: &Daemon) -> Result<Image, DockerError> {
        let digest = daemon.store.image_id(layout.variant(&daemon.platform)?);
        let observe = async || self.image(digest.as_ref(), Some(&daemon.platform)).await.map(|held| held.filter(|held| &held.id == digest));
        if let Some(held) = observe().await? {
            return Ok(held);
        }
        let input = tokio::fs::File::from_std(layout.archive()?);
        let platform = (layout.variants().len().get() > 1).then(|| encode(&daemon.platform).map(|platform| vec![platform])).transpose()?;
        let importing = self.api().import_image_stream(ImportImageOptions { quiet: true, platform }, ReaderStream::with_capacity(input, TRANSFER_BUFFER), None);
        importing.try_for_each(async |_| Ok(())).await.map_err(DockerError::operation("import image", digest))?;
        observe().await?.ok_or_else(|| DockerError::ImageMissing { digest: digest.clone() })
    }
}
