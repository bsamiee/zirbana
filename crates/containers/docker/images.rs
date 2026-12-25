use core::num::NonZero;
use std::io;

use backon::{ExponentialBuilder, Retryable};
use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::{ImageConfig, ImageInspect, ImageSummary};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions, ListImagesOptions, RemoveImageOptions, TagImageOptions};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::ExposeSecret;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{BufWriter, copy_buf};
use tokio_util::io::{ReaderStream, StreamReader};
use zirbana_registry::{Credential, Layout, PinnedImage, platforms};
#[cfg(feature = "ssh")]
use {
    core::net::{Ipv4Addr, SocketAddr},
    std::error::Report,
    tokio::net::TcpListener,
};

use crate::client::Docker;
#[cfg(feature = "ssh")]
use crate::client::Host;
use crate::errors::{DockerError, all, found};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub id: Digest,
    pub manifest: Option<Digest>,
    pub config: Option<ImageConfig>,
    pub names: Vec<String>,
    pub digests: Vec<String>,
    pub tagged: Option<Timestamp>,
}

impl Image {
    fn listed(ImageSummary { id, repo_tags, repo_digests, labels, .. }: ImageSummary) -> Result<Self, DockerError> {
        let id = id.parse::<Digest>().map_err(|source| DockerError::malformed(format!("digest of image {id}"), source))?;
        Ok(Self { id, manifest: None, config: Some(ImageConfig { labels: Some(labels), ..ImageConfig::default() }), names: repo_tags, digests: repo_digests, tagged: None })
    }

    fn read(name: &str, platform: Option<&Platform>, held: ImageInspect) -> Result<Self, DockerError> {
        let digest = |text: &str| text.parse::<Digest>().map_err(|source| DockerError::malformed(format!("digest of image {name}"), source));
        let digests = held.repo_digests.unwrap_or_default();
        let selected = digest(held.id.as_deref().unwrap_or_default())?;
        let (id, manifest) = match platform {
            None => (selected, None),
            Some(_) => {
                let pinned = digests.first().map_or(name, String::as_str);
                (digest(pinned.rsplit('@').next().unwrap_or(pinned))?, Some(selected))
            }
        };
        let tagged = held.metadata.and_then(|metadata| metadata.last_tag_time?.parse().ok()).filter(|at| *at > Timestamp::UNIX_EPOCH);
        Ok(Self { id, manifest, config: held.config, names: held.repo_tags.unwrap_or_default(), digests, tagged })
    }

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
        const WITHOUT_CONTENT: &str = "missing field `Type`";
        let wanted = platform.map(serde_json::to_string).transpose()?;
        let options = wanted.map(|wanted| InspectImageOptions { platform: Some(wanted), ..InspectImageOptions::default() });
        let held = match self.api().inspect_image(name, options).await {
            Err(Error::JsonDataError { message, .. }) if message.starts_with(WITHOUT_CONTENT) => None,
            answer => found(answer)?,
        };
        held.map(|held| Image::read(name, platform, held)).transpose()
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
        let platform = platform.map_or_default(|platform| platforms::display(platform).to_string());
        let options = CreateImageOptions { from_image: Some(reference.to_owned()), platform, ..CreateImageOptions::default() };
        let credential = credential.map(credentials);
        let pulling = || self.api().create_image(Some(options.clone()), None, credential.clone()).try_for_each(async |_| Ok(()));
        let repeated = pulling.retry(ExponentialBuilder::default().with_jitter()).when(is_passing);
        let reported = repeated.notify(|refusal, pause| tracing::debug!(image = reference, error = %refusal, seconds = pause.as_secs_f64(), "pulling again after a pause"));
        reported.await.map_err(DockerError::operation("pull", reference))
    }
}

fn is_passing(refusal: &Error) -> bool {
    const CUT: &str = "connection reset by peer";
    let (Error::DockerResponseServerError { message, .. } | Error::DockerStreamError { error: message }) = refusal else { return false };
    let cause = message.rsplit(": ").next().unwrap_or(message);
    let status = cause.split(' ').next().and_then(|code| code.parse::<u16>().ok());
    cause == CUT || matches!(status, Some(500 | 502..=504))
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
        let options = ExportImageOptions { platform: Some(platforms.iter().map(serde_json::to_string).collect::<Result<_, _>>()?) };
        let exporting = self.api().export_image(name, Some(options));
        let mut archive = StreamReader::new(exporting.map_err(|source| io::Error::other(DockerError::operation("export image", name)(source))));
        let file = NamedTempFile::new()?;
        let mut output = BufWriter::with_capacity(TRANSFER_BUFFER, File::from_std(file.reopen()?));
        copy_buf(&mut archive, &mut output).await?;
        let layout = Layout::read(file).await?;
        platforms.iter().try_for_each(|platform| layout.variant(platform).map(drop))?;
        Ok(layout)
    }

    pub async fn import_image(&self, layout: &Layout, platform: &Platform) -> Result<Image, DockerError> {
        layout.variant(platform)?;
        let digest = layout.digest().as_ref();
        let served = match self.image(digest, Some(platform)).await? {
            Some(_) => None,
            None => self.send(layout, platform).await?,
        };
        if !layout.names().is_empty() {
            let naming = self.clone().give_names(digest.to_owned(), layout.names().to_vec(), served);
            self.finishing(Box::pin(naming)).await?;
        }
        self.image(digest, Some(platform)).await?.ok_or_else(|| DockerError::ImageMissing { image: digest.to_owned() })
    }

    async fn give_names(self, digest: String, names: Vec<String>, served: Option<String>) -> Result<(), DockerError> {
        let tagged = future::join_all(names.iter().map(|name| self.tag_image(&digest, name))).await.into_iter().collect();
        match served {
            None => tagged,
            Some(served) => DockerError::cleaned(tagged, found(self.api().remove_image(&served, None::<RemoveImageOptions>, None).await).map(drop)),
        }
    }

    #[cfg_attr(not(feature = "ssh"), expect(unused_variables, reason = "The `ssh` feature pulls the layers of one platform"))]
    async fn send(&self, layout: &Layout, platform: &Platform) -> Result<Option<String>, DockerError> {
        #[cfg(feature = "ssh")]
        if let Host::Ssh(client) = self.host() {
            match self.pull_layout(client, layout, platform).await {
                Ok(served) => return Ok(Some(served)),
                Err(unreachable) => tracing::debug!(error = %Report::new(unreachable), "sending the whole image"),
            }
        }
        let archive = ReaderStream::with_capacity(File::from_std(layout.archive()?), TRANSFER_BUFFER);
        let importing = self.api().import_image_stream(ImportImageOptions { quiet: true, platform: None }, archive, None);
        importing.try_for_each(async |_| Ok(())).await.map_err(DockerError::operation("import image", layout.digest()))?;
        Ok(None)
    }

    #[cfg(feature = "ssh")]
    async fn pull_layout(&self, client: &zirbana_ssh::Client, layout: &Layout, platform: &Platform) -> Result<String, DockerError> {
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(loopback).await?;
        let forward = client.forward_remote(loopback, Some(listener.local_addr()?.into())).await?;
        let served = format!("{}/{}@{}", forward.address(), layout.digest().digest(), layout.digest());
        let serving = async { layout.serve(listener).await.and(Err(io::ErrorKind::ConnectionAborted.into())).map_err(DockerError::from) };
        let pulled = tokio::select! {
            stopped = serving => stopped,
            pulled = self.pull(&served, Some(platform), None) => pulled,
        };
        pulled.map(|()| served)
    }
}

// --- [NAMES]

impl Docker {
    pub async fn tag_image(&self, held: &str, name: &str) -> Result<(), DockerError> {
        let name = name.parse::<Reference>().map_err(|source| DockerError::malformed(format!("image name `{name}`"), source))?;
        let target = TagImageOptions { repo: Some(format!("{}/{}", name.registry(), name.repository())), tag: name.tag().map(str::to_owned) };
        self.api().tag_image(held, Some(target)).await.map_err(DockerError::operation("tag image", held))
    }

    pub async fn prune_images(&self, keep: impl Fn(&Image) -> bool, bound: NonZero<usize>) -> Result<Vec<Digest>, NEVec<DockerError>> {
        let summaries = self.api().list_images(None::<ListImagesOptions>).await.map_err(DockerError::from)?;
        let unused = summaries.into_iter().filter(|summary| summary.containers == 0).map(Image::listed).filter_ok(|listed| !keep(listed));
        let unused = unused.collect::<Result<Vec<_>, _>>()?;
        let removing = stream::iter(unused).map(async |listed| match self.image(listed.id.as_ref(), None).await? {
            Some(held) if !keep(&held) => self.discard(held).await,
            _ => Ok(None),
        });
        let (removed, failed): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        all(failed).map(|()| removed.into_iter().flatten().collect())
    }

    async fn discard(&self, Image { id, digests, .. }: Image) -> Result<Option<Digest>, DockerError> {
        let seen = if digests.is_empty() { vec![format!("moby-dangling@{id}")] } else { digests };
        let removing = stream::iter(seen).then(async |name| found(self.api().remove_image(&name, None::<RemoveImageOptions>, None).await));
        match removing.try_collect::<Vec<_>>().await {
            Err(used) if used.status() == Some(409) => Ok(None),
            removed => Ok(removed?.into_iter().flatten().flatten().any(|item| item.deleted.is_some()).then_some(id)),
        }
    }
}
