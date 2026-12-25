use core::iter;
use core::num::NonZero;
use core::pin::pin;

use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::{ImageConfig, ImageInspect};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions, ListImagesOptions, RemoveImageOptions, TagImageOptions};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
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

use crate::client::Docker;
#[cfg(feature = "ssh")]
use crate::client::Host;
use crate::errors::{DockerError, all, found};
use crate::projects::filters;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub id: Digest,
    pub manifest: Option<Digest>,
    pub config: Option<ImageConfig>,
    pub names: Vec<String>,
}

impl Image {
    #[must_use]
    pub fn has_digest(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) }

    #[must_use]
    pub fn label(&self, key: &str) -> Option<&str> { self.config.as_ref()?.labels.as_ref()?.get(key).map(String::as_str) }

    #[must_use]
    pub fn reference(&self) -> PinnedImage { PinnedImage { reference: self.id.to_string(), digest: self.id.clone(), credential: None } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Docker {
    pub async fn image(&self, name: &str, platform: Option<&Platform>) -> Result<Option<Image>, DockerError> {
        let digest = |held: &ImageInspect| held.id.as_deref().unwrap_or_default().parse::<Digest>().map_err(|source| DockerError::malformed(format!("digest of image {name}"), source));
        let Some(held) = self.inspected(name, None).await? else { return Ok(None) };
        let id = digest(&held)?;
        let names = held.repo_tags.clone().unwrap_or_default();
        let (manifest, config) = match platform.map(serde_json::to_string).transpose()? {
            None => (None, held.config),
            wanted => match self.inspected(id.as_ref(), Some(InspectImageOptions { manifests: false, platform: wanted })).await? {
                Some(selected) => (Some(digest(&selected)?), selected.config),
                None => return Ok(None),
            },
        };
        Ok(Some(Image { id, manifest, config, names }))
    }

    async fn inspected(&self, name: &str, options: Option<InspectImageOptions>) -> Result<Option<ImageInspect>, DockerError> {
        const WITHOUT_CONTENT: &str = "missing field `Type`";
        match self.api().inspect_image(name, options).await {
            Err(Error::JsonDataError { message, .. }) if message.starts_with(WITHOUT_CONTENT) => Ok(None),
            answer => found(answer),
        }
    }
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
    pub async fn export_image(&self, name: &str, platforms: &NEVec<Platform>) -> Result<Layout, DockerError> {
        let missing = || DockerError::ImageMissing { image: name.to_owned() };
        let held = stream::iter(platforms).then(async |platform| self.image(name, Some(platform)).await?.ok_or_else(missing)).try_collect::<Vec<_>>().await?;
        let file = NamedTempFile::new()?;
        let mut output = BufWriter::with_capacity(TRANSFER_BUFFER, tokio::fs::File::from_std(file.reopen()?));
        let options = ExportImageOptions { platform: Some(platforms.iter().map(serde_json::to_string).collect::<Result<_, _>>()?) };
        let mut chunks = pin!(self.api().export_image(name, Some(options)));
        while let Some(bytes) = chunks.try_next().await.map_err(DockerError::operation("export image", name))? {
            output.write_all(&bytes).await?;
        }
        output.flush().await?;
        drop(output);
        let layout = Layout::read(file).await?;
        let changed = iter::zip(platforms, &held).find(|(platform, held)| !layout.variant(platform).is_ok_and(|found| held.manifest.as_ref() == Some(&found.manifest)));
        changed.map_or(Ok(layout), |(_, image)| Err(DockerError::ImageChanged { image: name.to_owned(), digest: image.id.clone() }))
    }

    pub async fn import_image(&self, layout: &Layout, platform: &Platform) -> Result<Image, DockerError> {
        layout.variant(platform)?;
        let digest = layout.digest().as_ref();
        let served = match self.image(digest, Some(platform)).await? {
            Some(_) => None,
            None => self.send(layout, platform).await?,
        };
        for name in layout.names() {
            self.tag_image(digest, name).await?;
        }
        if let Some(served) = served.filter(|_| !layout.names().is_empty()) {
            found(self.api().remove_image(&served, None::<RemoveImageOptions>, None).await)?;
        }
        self.image(digest, Some(platform)).await?.ok_or_else(|| DockerError::ImageMissing { image: digest.to_owned() })
    }

    #[cfg_attr(not(feature = "ssh"), expect(unused_variables, reason = "The `ssh` feature pulls the layers of one platform"))]
    async fn send(&self, layout: &Layout, platform: &Platform) -> Result<Option<String>, DockerError> {
        #[cfg(feature = "ssh")]
        if let Host::Ssh(client) = self.host() {
            match self.pull_layout(client, layout, platform).await {
                Err(unreachable) => tracing::debug!(error = %Report::new(unreachable), "sending the whole image"),
                served => return served.map(Some),
            }
        }
        self.load(layout).await.map(|()| None)
    }

    async fn load(&self, layout: &Layout) -> Result<(), DockerError> {
        let input = tokio::fs::File::from_std(layout.archive()?);
        let importing = self.api().import_image_stream(ImportImageOptions { quiet: true, platform: None }, ReaderStream::with_capacity(input, TRANSFER_BUFFER), None);
        importing.try_for_each(async |_| Ok(())).await.map_err(DockerError::operation("import image", layout.digest()))
    }

    #[cfg(feature = "ssh")]
    async fn pull_layout(&self, client: &zirbana_ssh::Client, layout: &Layout, platform: &Platform) -> Result<String, DockerError> {
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(loopback).await?;
        let forward = client.forward_remote(loopback, Some(listener.local_addr()?)).await?;
        let served = format!("{}/{}@{}", forward.address(), layout.digest().digest(), layout.digest());
        let serving = async { layout.serve(listener).await.and(Err(io::ErrorKind::ConnectionAborted.into())).map_err(DockerError::from) };
        let pulled = async {
            tokio::select! {
                stopped = serving => stopped,
                pulled = self.pull(&served, Some(platform), None) => pulled,
            }
        }
        .await;
        DockerError::cleaned(pulled, forward.close().await.map_err(DockerError::from)).map(|()| served)
    }
}

// --- [NAMES]

impl Docker {
    pub async fn tag_image(&self, held: &str, name: &str) -> Result<(), DockerError> {
        let name = name.parse::<Reference>().map_err(|source| DockerError::malformed(format!("image name `{name}`"), source))?;
        let target = TagImageOptions { repo: Some(format!("{}/{}", name.registry(), name.repository())), tag: name.tag().map(str::to_owned) };
        Ok(self.api().tag_image(held, Some(target)).await?)
    }

    pub async fn prune_images(&self, pattern: Option<&str>, keep: impl Fn(&Image, &str) -> bool, bound: NonZero<usize>) -> Result<Vec<String>, NEVec<DockerError>> {
        let chosen = ListImagesOptions { filters: pattern.map(|pattern| filters("reference", vec![pattern.to_owned()])), ..ListImagesOptions::default() };
        let summaries = self.api().list_images(Some(chosen)).await.map_err(DockerError::from)?;
        let removing = stream::iter(summaries.into_iter().filter(|summary| summary.containers == 0).map(|summary| summary.id).unique()).map(async |listed| {
            let Some(held) = self.image(&listed, None).await? else { return Ok(Vec::new()) };
            let names = if held.names.is_empty() { vec![held.id.to_string()] } else { held.names.clone() };
            let unneeded = stream::iter(names.into_iter().filter(|name| !keep(&held, name))).map(Ok::<_, DockerError>);
            let pruned = unneeded.try_filter_map(async |name| match found(self.api().remove_image(&name, None::<RemoveImageOptions>, None).await) {
                Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 409, .. })) => Ok(None),
                answer => answer.map(|_| Some(name)),
            });
            pruned.try_collect::<Vec<_>>().await
        });
        let (removed, failed): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        all(failed).map(|()| removed.into_iter().flatten().collect())
    }
}
