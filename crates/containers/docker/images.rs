use core::{future::ready, num::NonZero};
use std::{collections::HashMap, io};

use backon::{ExponentialBuilder, Retryable};
use bollard::models::{CreateImageInfo, ImageConfig, ImageInspect, ImageSummary};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions, ListImagesOptions, RemoveImageOptions, TagImageOptions};
use bollard::{auth::DockerCredentials, errors::Error};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::ExposeSecret;
use tokio_util::io::StreamReader;
use zirbana_registry::{AuthConfig, Client, Credential, Layout, PinnedImage, RegistryError, platforms};
#[cfg(feature = "ssh")]
use {
    core::net::{Ipv4Addr, SocketAddr},
    std::error::Report,
    tokio::net::TcpListener,
};

use crate::client::Docker;
use crate::errors::{DockerError, allow_missing, combine_failures};
use crate::output::Stream;
use crate::progress::{Event, Reporter, Step};
#[cfg(feature = "ssh")]
use crate::{client::Host, errors::ConnectionError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub id: Digest,
    pub manifest: Option<Digest>,
    pub config: Option<ImageConfig>,
    pub names: Vec<String>,
    pub digests: Vec<String>,
}

impl Image {
    fn listed(ImageSummary { id, repo_tags, repo_digests, labels, .. }: ImageSummary) -> Result<Self, DockerError> {
        let id = id.parse::<Digest>().map_err(|source| DockerError::malformed(format!("digest of image {id}"), source))?;
        Ok(Self { id, manifest: None, config: Some(ImageConfig { labels: Some(labels), ..ImageConfig::default() }), names: repo_tags, digests: repo_digests })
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
        Ok(Self { id, manifest, config: held.config, names: held.repo_tags.unwrap_or_default(), digests })
    }

    #[must_use]
    pub fn has_digest(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) }

    #[must_use]
    pub fn label(&self, key: &str) -> Option<&str> { self.config.as_ref()?.labels.as_ref()?.get(key).map(String::as_str) }

    #[must_use]
    pub fn portable(&self) -> String { self.digests.first().cloned().unwrap_or_else(|| self.id.to_string()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::EnumString)]
enum LayerStatus {
    #[strum(serialize = "Pulling fs layer")]
    Waiting,
    Downloading,
    #[strum(serialize = "Download complete")]
    Downloaded,
    #[strum(serialize = "Already exists")]
    Existing,
    Extracting,
    #[strum(serialize = "Pull complete")]
    Extracted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RateLimit {
    Wait,
    Refuse,
}

impl RateLimit {
    fn repeats(self, refusal: &Error) -> usize {
        const CUT: &str = "connection reset by peer";
        let (Error::DockerResponseServerError { message, .. } | Error::DockerStreamError { error: message }) = refusal else { return 0 };
        let cause = message.rsplit(": ").next().unwrap_or(message);
        match (cause.split(' ').next().and_then(|code| code.parse::<u16>().ok()), self) {
            (Some(429), Self::Wait) => 6,
            (Some(500 | 502..=504), _) => 3,
            _ if cause == CUT => 3,
            _ => 0,
        }
    }
}

struct Pull<'pull> {
    image: &'pull Step,
    reporter: &'pull Reporter,
    layers: HashMap<String, LayerStatus>,
}

impl Pull<'_> {
    fn record(&mut self, CreateImageInfo { id, status, progress_detail, .. }: CreateImageInfo) {
        let Some(text) = status.filter(|text| !text.is_empty()) else { return };
        let Some((id, status)) = id.zip(text.parse::<LayerStatus>().ok()) else {
            return self.reporter.report(self.image, Event::Output { stream: Stream::Stdout, text });
        };
        let earlier = self.layers.get(&id).copied();
        if earlier > Some(status) {
            return;
        }
        let (layer, extraction) = (self.image.part(&id, &id), format!("extracting {id}"));
        let extraction = self.image.part(&extraction, &extraction);
        let progress = match status {
            LayerStatus::Waiting => Some((layer, Event::Started)),
            LayerStatus::Downloading => progress_detail.map(|detail| (layer, Event::advanced(detail.current.unwrap_or_default(), detail.total.unwrap_or_default()))),
            LayerStatus::Downloaded => Some((layer, Event::Completed { cached: false })),
            LayerStatus::Existing => Some((layer, Event::Completed { cached: true })),
            LayerStatus::Extracting => Some((extraction, Event::Started)),
            LayerStatus::Extracted => (earlier == Some(LayerStatus::Extracting)).then_some((extraction, Event::Completed { cached: false })),
        };
        progress.into_iter().for_each(|(step, event)| self.reporter.report(&step, event));
        self.layers.insert(id, status);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Docker {
    pub async fn image(&self, name: &str, platform: Option<&Platform>) -> Result<Option<Image>, DockerError> {
        let held = match (self.inspect_image(name, platform).await, platform) {
            (Err(DockerError::Engine(Error::JsonDataError { .. })), None) if self.inspect_image(name, Some(&self.platform().await?)).await?.is_none() => None,
            (answer, _) => answer?,
        };
        held.map(|held| Image::read(name, platform, held)).transpose()
    }

    async fn inspect_image(&self, name: &str, platform: Option<&Platform>) -> Result<Option<ImageInspect>, DockerError> {
        let platform = platform.map(serde_json::to_string).transpose()?;
        allow_missing(self.api().inspect_image(name, Some(InspectImageOptions { platform, ..InspectImageOptions::default() })).await)
    }

    pub async fn image_of(&self, container: &str) -> Result<Image, DockerError> {
        let id = self.container(container).await?.and_then(|container| container.inspection.image).ok_or_else(|| DockerError::missing(format!("image of container {container}")))?;
        self.image(&id, None).await?.ok_or_else(|| DockerError::missing(format!("image {id}")))
    }
}

// --- [REGISTRIES]

impl Docker {
    pub async fn acquire(&self, image: &PinnedImage, platform: Option<&Platform>) -> Result<Image, DockerError> {
        match self.published(image, platform).await {
            Err(refused) => self.copied(image, platform).await.ok_or(refused),
            held => held,
        }
    }

    async fn copied(&self, image: &PinnedImage, platform: Option<&Platform>) -> Option<Image> {
        let copy = self.registry.as_ref()?.copy_of(image)?;
        let copying = async {
            let login = self.login(&copy).await?;
            self.pull(&image.reference.whole(), &copy.reference.whole(), platform, login.as_ref(), RateLimit::Wait).await?;
            self.image(image.digest.as_ref(), platform).await
        };
        copying.await.unwrap_or_else(|failure| {
            tracing::debug!(image = %copy, error = %failure, "the copy of an image could not be pulled either");
            None
        })
    }

    async fn published(&self, image: &PinnedImage, platform: Option<&Platform>) -> Result<Image, DockerError> {
        let observe = async || self.image(image.digest.as_ref(), platform).await;
        match observe().await? {
            Some(held) => Ok(held),
            None => {
                let (origin, login) = (&image.reference.whole(), self.login(image).await?);
                let credential = login.as_ref();
                match self.registry.as_ref().map_or_else(|| Client::new(AuthConfig::default()).mirror(image), |registry| registry.mirror(image)) {
                    None => self.pull(origin, origin, platform, credential, RateLimit::Wait).await,
                    Some(mirror) => match self.pull(origin, origin, platform, credential, RateLimit::Refuse).await {
                        Err(refused) => {
                            let copying = async {
                                let login = self.login(&mirror).await?;
                                self.pull(origin, &mirror.reference.whole(), platform, login.as_ref(), RateLimit::Wait).await
                            };
                            copying.await.map_err(|_| refused)
                        }
                        pulled => pulled,
                    },
                }?;
                observe().await?.ok_or_else(|| DockerError::ImageChanged { image: origin.clone(), digest: image.digest.clone() })
            }
        }
    }

    async fn login(&self, image: &PinnedImage) -> Result<Option<Credential>, DockerError> {
        let Some(registry) = &self.registry else { return Ok(None) };
        match registry.login(image).await {
            Err(failure @ (RegistryError::Credential(_) | RegistryError::Unauthorized { .. })) => Err(failure.into()),
            Err(unread) => {
                tracing::debug!(image = %image, error = %unread, "pulling without a login, as its registry did not answer here");
                Ok(None)
            }
            Ok(login) => Ok(login),
        }
    }

    async fn pull(&self, name: &str, reference: &str, platform: Option<&Platform>, credential: Option<&Credential>, rate_limit: RateLimit) -> Result<(), DockerError> {
        let platform = platform.map_or_default(|platform| platforms::display(platform).to_string());
        let options = CreateImageOptions { from_image: Some(reference.to_owned()), platform, ..CreateImageOptions::default() };
        let (credential, reporter, image) = (credential.map(credentials), Reporter::new(self.observer.clone()), Step::new(&format!("pulling {name}")));
        reporter.report(&image, Event::Started);
        let pulling = || {
            let pull = Pull { image: &image, reporter: &reporter, layers: HashMap::new() };
            let reports = self.api().create_image(Some(options.clone()), None, credential.clone());
            reports.try_fold(pull, |mut pull, report| {
                pull.record(report);
                ready(Ok(pull))
            })
        };
        let mut repeats = 0;
        let repeated = pulling.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|refusal| {
            repeats += 1;
            repeats <= rate_limit.repeats(refusal)
        });
        let reported = repeated.notify(|refusal, pause| tracing::debug!(image = reference, error = %refusal, seconds = pause.as_secs_f64(), "pulling again after a pause"));
        let pulled = reported.await.map(drop).map_err(DockerError::operation("pull", reference));
        reporter.report(&image, Event::from(&pulled));
        pulled
    }
}

fn credentials(credential: &Credential) -> DockerCredentials {
    let text = |secret: &secrecy::SecretString| Some(secret.expose_secret().to_owned());
    match credential {
        Credential::Password(user, password) => DockerCredentials { username: Some(user.clone()), password: text(password), ..DockerCredentials::default() },
        Credential::Identity(token) => DockerCredentials { identitytoken: text(token), ..DockerCredentials::default() },
    }
}

// --- [LAYOUTS]

impl Docker {
    pub async fn export_image(&self, name: &str, platforms: &NEVec<Platform>) -> Result<Layout, DockerError> {
        let exporting = self.api().export_image(name, None::<ExportImageOptions>);
        let layout = Layout::read(StreamReader::new(exporting.map_err(|source| io::Error::other(DockerError::operation("export image", name)(source))))).await?;
        platforms.iter().try_for_each(|platform| layout.variant(platform).map(drop))?;
        Ok(layout)
    }

    pub async fn import_image(&self, layout: &Layout, platform: &Platform) -> Result<Image, DockerError> {
        layout.variant(platform)?;
        let digest = layout.digest().as_ref();
        let needs_import = self.image(digest, Some(platform)).await?.is_none();
        #[cfg(feature = "ssh")]
        let served = match (needs_import, self.host()) {
            (true, Host::Ssh(client)) => self.pull_layout(client, layout, platform).await.inspect_err(|error| tracing::debug!(error = %Report::new(error), "sending the whole image")).ok(),
            _ => None,
        };
        #[cfg(not(feature = "ssh"))]
        let served = None;
        if needs_import && served.is_none() {
            let importing = self.api().import_image_stream(ImportImageOptions { quiet: true, platform: None }, layout.archive()?, None);
            importing.try_for_each(async |_| Ok(())).await.map_err(DockerError::operation("import image", layout.digest()))?;
        }
        if !layout.names().is_empty() {
            let naming = self.clone().restore_tags(digest.to_owned(), layout.names().to_vec(), served);
            self.finishing(Box::pin(naming)).await?;
        }
        self.image(digest, Some(platform)).await?.ok_or_else(|| DockerError::missing(format!("image {digest}")))
    }

    async fn restore_tags(self, digest: String, names: Vec<String>, served: Option<String>) -> Result<(), DockerError> {
        let tagged = future::join_all(names.iter().map(|name| self.tag_image(&digest, name))).await.into_iter().collect();
        match served {
            None => tagged,
            Some(served) => DockerError::cleaned(tagged, self.remove_image(&served).await),
        }
    }

    #[cfg(feature = "ssh")]
    async fn pull_layout(&self, client: &zirbana_ssh::Client, layout: &Layout, platform: &Platform) -> Result<String, DockerError> {
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(loopback).await?;
        let client = client.current().await.map_err(ConnectionError::Ssh)?;
        let forward = client.listen(loopback.into()).await.map_err(ConnectionError::from)?.forward(listener.local_addr()?.into());
        let served = format!("{}/{}@{}", forward.address(), layout.digest().digest(), layout.digest());
        let name = layout.names().first().cloned().unwrap_or_else(|| layout.digest().to_string());
        tokio::select! {
            Err(stopped) = layout.serve(listener) => Err(stopped.into()),
            pulled = self.pull(&name, &served, Some(platform), None, RateLimit::Refuse) => pulled.map(|()| served),
        }
    }
}

// --- [NAMES]

impl Docker {
    pub async fn tag_image(&self, held: &str, name: &str) -> Result<(), DockerError> {
        let name = name.parse::<Reference>().map_err(|source| DockerError::malformed(format!("image name `{name}`"), source))?;
        let target = TagImageOptions { repo: Some(format!("{}/{}", name.registry(), name.repository())), tag: name.tag().map(str::to_owned) };
        self.api().tag_image(held, Some(target)).await.map_err(DockerError::operation("tag image", held))
    }

    pub async fn remove_image(&self, name: &str) -> Result<(), DockerError> { allow_missing(self.api().remove_image(name, None::<RemoveImageOptions>, None).await).map(drop) }

    pub async fn prune_images(&self, keep: impl Fn(&Image, &str) -> bool, bound: NonZero<usize>) -> Result<Vec<String>, NEVec<DockerError>> {
        let listed = self.api().list_images(None::<ListImagesOptions>).await.map_err(DockerError::from)?;
        let unneeded = listed.into_iter().map(|summary| {
            let (is_used, image) = (summary.containers > 0, Image::listed(summary)?);
            let names = if image.names.is_empty() { vec![image.id.to_string()] } else { image.names.clone() };
            let (removed, kept) = names.into_iter().partition::<Vec<_>, _>(|name| !keep(&image, name));
            Ok(if is_used && kept.is_empty() && removed.len() > 1 { Vec::new() } else { removed })
        });
        let unneeded = unneeded.collect::<Result<Vec<_>, DockerError>>()?;
        let removing = stream::iter(unneeded).map(async |names| {
            let gone = stream::iter(names).map(Ok).try_filter_map(async |name| match allow_missing(self.api().remove_image(&name, None::<RemoveImageOptions>, None).await) {
                Err(used) if used.status() == Some(409) => Ok(None),
                removal => Ok::<_, DockerError>(removal?.map(|_| name)),
            });
            gone.try_collect::<Vec<_>>().await
        });
        let (removed, failed): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        combine_failures(failed).map(|()| removed.into_iter().flatten().collect())
    }
}
