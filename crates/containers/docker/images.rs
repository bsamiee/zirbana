use core::iter;
use core::num::NonZero;
use core::pin::pin;

use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::{ImageConfig, ImageInspect, OciPlatform};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions, ListImagesOptions, RemoveImageOptions, TagImageOptions};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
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

use crate::client::{Docker, Host};
use crate::errors::{DockerError, all, found};

// --- [TYPES] ---------------------------------------------------------------------------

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
}

impl Image {
    #[must_use]
    pub fn has_digest(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) }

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
        let digest = |held: &ImageInspect| held.id.as_deref().unwrap_or_default().parse::<Digest>().map_err(|_| DockerError::missing(format!("digest of image {name}")));
        let Some(held) = found(self.api().inspect_image(name, None::<InspectImageOptions>).await)? else { return Ok(None) };
        let id = digest(&held)?;
        let tagged = held.metadata.as_ref().and_then(|metadata| metadata.last_tag_time.as_deref()?.parse().ok());
        let names = held.repo_tags.clone().unwrap_or_default();
        let (manifest, config) = match platform.map(encode).transpose()? {
            None => (None, held.config),
            wanted => match found(self.api().inspect_image(id.as_ref(), Some(InspectImageOptions { manifests: false, platform: wanted })).await)? {
                Some(selected) => (Some(digest(&selected)?), selected.config),
                None => return Ok(None),
            },
        };
        Ok(Some(Image { id, manifest, config, names, tagged }))
    }
}

fn encode(platform: &Platform) -> Result<String, DockerError> {
    let (os, architecture) = (Some(platform.os().to_string()), Some(platform.architecture().to_string()));
    Ok(serde_json::to_string(&OciPlatform { os, architecture, variant: platform.variant().clone(), ..OciPlatform::default() })?)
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
        let mut held = Vec::new();
        for platform in platforms {
            held.push(self.image(digest.as_ref(), Some(platform)).await?.ok_or_else(|| DockerError::ImageMissing { digest: digest.clone() })?);
        }
        let file = NamedTempFile::new()?;
        let mut output = BufWriter::with_capacity(TRANSFER_BUFFER, tokio::fs::File::from_std(file.reopen()?));
        let options = ExportImageOptions { platform: Some(platforms.iter().map(encode).collect::<Result<_, _>>()?) };
        let name = held.iter().flat_map(|held| &held.names).find(|name| !name.contains('@')).map_or_else(|| digest.as_ref(), String::as_str);
        let mut chunks = pin!(self.api().export_image(name, Some(options)));
        while let Some(bytes) = chunks.try_next().await.map_err(DockerError::operation("export image", digest))? {
            output.write_all(&bytes).await?;
        }
        output.flush().await?;
        drop(output);
        let layout = Layout::read(file).await?;
        let same = iter::zip(platforms, &held).all(|(platform, held)| layout.variant(platform).is_ok_and(|found| held.manifest.as_ref() == Some(&found.manifest)));
        same.then_some(layout).ok_or_else(|| DockerError::ImageChanged { image: name.to_owned(), digest: digest.clone() })
    }

    pub async fn import_image(&self, layout: &Layout, platform: &Platform) -> Result<Image, DockerError> {
        layout.variant(platform)?;
        let observe = async || self.image(layout.digest().as_ref(), Some(platform)).await;
        if let Some(held) = observe().await? {
            return Ok(held);
        }
        match self.host() {
            #[cfg(feature = "ssh")]
            Host::Ssh(client) =>
                if let Err(unreachable) = self.pull_layout(client, layout, platform).await {
                    tracing::debug!(error = %Report::new(unreachable), "sending the whole image");
                    self.load(layout).await?;
                },
            Host::Socket(_) | Host::VirtualMachine(_) => self.load(layout).await?,
        }
        observe().await?.ok_or_else(|| DockerError::ImageMissing { digest: layout.digest().clone() })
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
