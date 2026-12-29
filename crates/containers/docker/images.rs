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
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter, copy_buf};
use tokio_util::io::StreamReader;
use zirbana_registry::{Credential, Layout, PinnedImage, platforms};
#[cfg(feature = "ssh")]
use {
    core::net::{Ipv4Addr, SocketAddr},
    std::error::Report,
    tokio::net::TcpListener,
};

use crate::client::Docker;
use crate::containers::output::Stream;
use crate::errors::{DockerError, allow_missing, combine_failures};
use crate::progress::{Event, Reporter, Step};
use crate::projects::filters;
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
        const WITHOUT_CONTENT: &str = "missing field `Type`";
        let wanted = platform.map(serde_json::to_string).transpose()?;
        let options = wanted.map(|wanted| InspectImageOptions { platform: Some(wanted), ..InspectImageOptions::default() });
        let held = match self.api().inspect_image(name, options).await {
            Err(Error::JsonDataError { message, .. }) if message.starts_with(WITHOUT_CONTENT) => None,
            answer => allow_missing(answer)?,
        };
        held.map(|held| Image::read(name, platform, held)).transpose()
    }

    pub async fn image_of(&self, container: &str) -> Result<Image, DockerError> {
        let id = self.container(container).await?.and_then(|held| held.image).ok_or_else(|| DockerError::missing(format!("image of container {container}")))?;
        self.image(&id, None).await?.ok_or_else(|| DockerError::missing(format!("image {id}")))
    }
}

// --- [REGISTRIES]

impl Docker {
    pub async fn acquire(&self, image: &PinnedImage, platform: Option<&Platform>) -> Result<Image, DockerError> {
        let observe = async || self.image(image.digest.as_ref(), platform).await;
        match observe().await? {
            Some(held) => Ok(held),
            None => {
                let (origin, credential) = (&image.reference.whole(), image.credential.as_ref());
                match image.mirror() {
                    None => self.pull(origin, origin, platform, credential, RateLimit::Wait).await,
                    Some(mirror) => match self.pull(origin, origin, platform, credential, RateLimit::Refuse).await {
                        Err(refused) => self.pull(origin, &mirror.whole(), platform, None, RateLimit::Wait).await.map_err(|_| refused),
                        pulled => pulled,
                    },
                }?;
                observe().await?.ok_or_else(|| DockerError::ImageChanged { image: origin.clone(), digest: image.digest.clone() })
            }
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

const TRANSFER_BUFFER: usize = 256 * 1024;

impl Docker {
    pub async fn export_image(&self, name: &str, platforms: &NEVec<Platform>) -> Result<Layout, DockerError> {
        let options = ExportImageOptions { platform: Some(platforms.iter().map(serde_json::to_string).collect::<Result<_, _>>()?) };
        let exporting = self.api().export_image(name, Some(options));
        let mut archive = StreamReader::new(exporting.map_err(|source| io::Error::other(DockerError::operation("export image", name)(source))));
        let file = NamedTempFile::new()?;
        let mut output = BufWriter::with_capacity(TRANSFER_BUFFER, File::from_std(file.reopen()?));
        copy_buf(&mut archive, &mut output).await?;
        output.flush().await?;
        let layout = Layout::read(file).await?;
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
        let forward = client.forward_remote(loopback.into(), Some(listener.local_addr()?.into())).await.map_err(ConnectionError::from)?;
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

    pub async fn prune_images(&self, pattern: Option<&str>, keep: impl Fn(&Image, &str) -> bool, bound: NonZero<usize>) -> Result<Vec<String>, NEVec<DockerError>> {
        let chosen = ListImagesOptions { filters: pattern.map(|pattern| filters("reference", vec![pattern.to_owned()])), ..ListImagesOptions::default() };
        let summaries = self.api().list_images(Some(chosen)).await.map_err(DockerError::from)?;
        let unneeded = |held: &Image| {
            let names = if held.names.is_empty() { vec![held.id.to_string()] } else { held.names.clone() };
            names.into_iter().partition::<Vec<_>, _>(|name| !keep(held, name))
        };
        let listed = summaries.into_iter().map(|summary| Ok::<_, DockerError>((summary.containers == 0, Image::listed(summary)?)));
        let unused = listed.filter_ok(|(_, image)| !unneeded(image).0.is_empty()).collect::<Result<Vec<_>, _>>()?;
        let removing = stream::iter(unused).map(async |(is_free, image)| {
            let Some(held) = self.image(image.id.as_ref(), None).await? else { return Ok(Vec::new()) };
            let (removed, kept) = unneeded(&held);
            if kept.is_empty() && !is_free {
                return Ok(Vec::new());
            }
            let references = match (kept.as_slice(), held.digests.as_slice()) {
                ([], []) => vec![format!("moby-dangling@{}", held.id)],
                ([], digests) => digests.to_vec(),
                _ => removed.clone(),
            };
            let discarding = stream::iter(references).then(async |name| allow_missing(self.api().remove_image(&name, None::<RemoveImageOptions>, None).await));
            match discarding.try_collect::<Vec<_>>().await {
                Err(used) if used.status() == Some(409) => Ok(Vec::new()),
                gone => gone.map(|gone| if gone.iter().flatten().next().is_some() { removed } else { Vec::new() }),
            }
        });
        let (removed, failed): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        combine_failures(failed).map(|()| removed.into_iter().flatten().collect())
    }
}
