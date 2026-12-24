use core::num::NonZero;
use core::pin::pin;

use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::{ImageConfig, ImageInspect, ImageManifestSummaryKindEnum, OciPlatform, SystemInfo};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions, ListImagesOptions, RemoveImageOptions, TagImageOptions};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::ExposeSecret;
use tempfile::NamedTempFile;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::io::ReaderStream;
use zirbana_registry::{Credential, Layout, PinnedImage, platforms};
#[cfg(feature = "ssh")]
use {
    core::net::{Ipv4Addr, SocketAddr},
    std::error::Report,
    std::io,
    tokio::net::TcpListener,
};

use crate::client::{Daemon, Docker, Host};
use crate::errors::{DockerError, all, found};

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
    pub names: Vec<String>,
    pub tagged: Option<Timestamp>,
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
        let tagged = held.metadata.as_ref().and_then(|metadata| metadata.last_tag_time.as_deref()?.parse().ok());
        let names = held.repo_tags.clone().unwrap_or_default();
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
        Ok(Some(Image { id, manifest, config, names, tagged, repository_digests }))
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
    let text = |secret: &secrecy::SecretString| Some(secret.expose_secret().to_owned());
    match credential {
        Credential::Password(user, password) => DockerCredentials { username: Some(user.clone()), password: text(password), ..DockerCredentials::default() },
        Credential::Identity(token) => DockerCredentials { identitytoken: text(token), ..DockerCredentials::default() },
        Credential::Bearer(token) => DockerCredentials { registrytoken: text(token), ..DockerCredentials::default() },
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
        let name = expected.iter().flat_map(|(_, held)| &held.names).find(|name| !name.contains('@')).map_or_else(|| digest.as_ref(), String::as_str);
        let mut chunks = pin!(self.api().export_image(name, Some(options)));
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
        let variant = layout.variant(&daemon.platform)?;
        let digest = match daemon.store {
            ImageStore::Containerd => layout.digest(),
            ImageStore::GraphDriver => &variant.config,
        };
        let observe = async || self.image(digest.as_ref(), Some(&daemon.platform)).await.map(|held| held.filter(|held| &held.id == digest));
        if let Some(held) = observe().await? {
            return Ok(held);
        }
        match self.host() {
            #[cfg(feature = "ssh")]
            Host::Ssh(client) =>
                if let Err(unreachable) = self.pull_layout(client, layout, &daemon.platform).await {
                    tracing::debug!(error = %Report::new(unreachable), "sending the whole image");
                    self.load(layout).await?;
                },
            Host::Socket(_) | Host::VirtualMachine(_) => self.load(layout).await?,
        }
        observe().await?.ok_or_else(|| DockerError::ImageMissing { digest: digest.clone() })
    }

    async fn load(&self, layout: &Layout) -> Result<(), DockerError> {
        let input = tokio::fs::File::from_std(layout.archive()?);
        let importing = self.api().import_image_stream(ImportImageOptions { quiet: true, platform: None }, ReaderStream::with_capacity(input, TRANSFER_BUFFER), None);
        importing.try_for_each(async |_| Ok(())).await.map_err(DockerError::operation("import image", layout.digest()))
    }

    #[cfg(feature = "ssh")]
    async fn pull_layout(&self, client: &zirbana_ssh::Client, layout: &Layout, platform: &Platform) -> Result<(), DockerError> {
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(loopback).await?;
        let forward = client.forward_remote(loopback, Some(listener.local_addr()?)).await?;
        let served = format!("{}/{}@{}", forward.address(), layout.digest().digest(), layout.digest());
        let serving = async { layout.serve(listener).await.and(Err(io::ErrorKind::ConnectionAborted.into())).map_err(DockerError::from) };
        let pulled = async {
            tokio::select! {
                stopped = serving => stopped,
                pulled = self.pull(&served, Some(platform), None) => pulled,
            }?;
            for name in layout.names() {
                self.tag_image(&served, name).await?;
            }
            if !layout.names().is_empty() {
                found(self.api().remove_image(&served, None::<RemoveImageOptions>, None).await)?;
            }
            Ok(())
        }
        .await;
        DockerError::cleaned(pulled, forward.close().await.map_err(DockerError::from))
    }
}

// --- [NAMES]

impl Docker {
    pub async fn tag_image(&self, held: &str, name: &str) -> Result<(), DockerError> {
        let name = name.parse::<Reference>().map_err(|source| DockerError::malformed(format!("image name `{name}`"), source))?;
        let target = TagImageOptions { repo: Some(format!("{}/{}", name.registry(), name.repository())), tag: name.tag().map(str::to_owned) };
        Ok(self.api().tag_image(held, Some(target)).await?)
    }

    pub async fn prune_images(&self, label: &str, keep: &[Digest], oldest: Timestamp, bound: NonZero<usize>) -> Result<Vec<Digest>, NEVec<DockerError>> {
        let options = ListImagesOptions { filters: Some([("label".to_owned(), vec![label.to_owned()])].into()), ..ListImagesOptions::default() };
        let summaries = self.api().list_images(Some(options)).await.map_err(DockerError::from)?;
        let removing = stream::iter(summaries.into_iter().map(|summary| summary.id).unique()).map(async |listed| {
            let held = self.image(&listed, None).await?.filter(|held| held.tagged.is_none_or(|tagged| tagged < oldest) && !keep.iter().any(|digest| held.has_digest(digest)));
            let Some(Image { id, names, .. }) = held else { return Ok(None) };
            let names = if names.is_empty() { vec![id.to_string()] } else { names };
            for name in names {
                match found(self.api().remove_image(&name, None::<RemoveImageOptions>, None).await) {
                    Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 409, .. })) => return Ok(None),
                    removed => removed.map(drop)?,
                }
            }
            Ok::<_, DockerError>(Some(id))
        });
        let (removed, failed): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        all(failed).map(|()| removed.into_iter().flatten().collect())
    }
}
