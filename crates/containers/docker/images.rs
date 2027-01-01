use core::{future::ready, net::Ipv4Addr, num::NonZero, slice};
use std::collections::HashSet;
use std::error::Report;
use std::io::{self, ErrorKind};

use backon::{ExponentialBuilder, Retryable};
use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::{CreateImageInfo, ImageConfig, ImageInspect, ImageSummary};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions, ListImagesOptions, RemoveImageOptions, TagImageOptions};
use futures::future::{self, OptionFuture};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::ExposeSecret;
use tokio::net::TcpListener;
use tokio_util::io::StreamReader;
use zirbana_registry::{Credential, Layout, PinnedImage, platforms};
use zirbana_terminal::console::OutputStream;

use crate::client::Docker;
use crate::errors::{DockerError, allow_missing};
use crate::ownership::Resource;
use crate::progress::{Event, Reporter, Step};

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

    pub fn has_digest(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) }
    pub fn label(&self, key: &str) -> Option<&str> { self.config.as_ref()?.labels.as_ref()?.get(key).map(String::as_str) }
    pub fn portable(&self) -> String { self.digests.first().cloned().unwrap_or_else(|| self.id.to_string()) }
}

struct Pull<'pull> {
    docker: &'pull Docker,
    platform: Option<&'pull Platform>,
    image: Step,
    reporter: Reporter,
}

impl<'pull> Pull<'pull> {
    fn new(docker: &'pull Docker, name: &str, platform: Option<&'pull Platform>) -> Self {
        Self { docker, platform, image: Step::new(&format!("pulling {name}")), reporter: Reporter::new(docker.observer.clone()) }
    }

    async fn run<T, F: Future<Output = Result<T, DockerError>>>(&self, attempt: impl FnMut() -> F) -> Result<T, DockerError> {
        self.reporter.report(&self.image, Event::Started);
        let mut repeats = 0;
        let repeated = attempt.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|refusal| {
            repeats += 1;
            let allowed = match registry_status(refusal) {
                Some(429) => 6,
                Some(500 | 502..=504) => 3,
                Some(_) | None => 0,
            };
            repeats <= allowed
        });
        let reported = repeated.notify(|refusal, pause| tracing::debug!(step = self.image.name, error = %Report::new(refusal), seconds = pause.as_secs_f64(), "pulling again after a pause"));
        let outcome = reported.await;
        self.reporter.report(&self.image, Event::from(&outcome));
        outcome
    }

    async fn fetch(&self, reference: &str, login: Option<&Credential>) -> Result<(), DockerError> {
        let platform = self.platform.map_or_default(|platform| platforms::display(platform).to_string());
        let options = CreateImageOptions { from_image: Some(reference.to_owned()), platform, ..CreateImageOptions::default() };
        let reports = self.docker.api().create_image(Some(options), None, login.map(credentials));
        let recorded = reports.try_fold(HashSet::new(), |mut begun, report| {
            self.record(&mut begun, report);
            ready(Ok(begun))
        });
        recorded.await.map(drop).map_err(DockerError::operation("pull", reference))
    }

    fn record(&self, begun: &mut HashSet<String>, CreateImageInfo { id, status, progress_detail, .. }: CreateImageInfo) {
        let (id, text) = (id.unwrap_or_default(), status.unwrap_or_default());
        let (layer, extraction) = (|| self.image.part(&id, &id), || self.image.part(&format!("extracting {id}"), &format!("extracting {id}")));
        let (step, event) = match (text.as_str(), progress_detail) {
            ("", _) | ("Downloading", None) => return,
            ("Pulling fs layer", _) => (layer(), Event::Started),
            ("Downloading", Some(detail)) => (layer(), Event::advanced(detail.current.unwrap_or_default(), detail.total.unwrap_or_default())),
            ("Download complete", _) => (layer(), Event::Completed { cached: false }),
            ("Already exists", _) => (layer(), Event::Completed { cached: true }),
            ("Extracting", _) => (extraction(), Event::Started),
            ("Pull complete", _) => (extraction(), Event::Completed { cached: false }),
            _ => return self.reporter.report(&self.image, Event::Output { stream: OutputStream::Stdout, text }),
        };
        let is_repeated = matches!((&event, begun.insert(step.id.clone())), (Event::Started, false) | (Event::Completed { cached: false }, true));
        if !is_repeated {
            self.reporter.report(&step, event);
        }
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

    pub async fn image_of(&self, container: &str) -> Result<Image, DockerError> {
        let id = self.container(container).await?.and_then(|container| container.inspection.image).ok_or_else(|| DockerError::missing(format!("image of container {container}")))?;
        self.image(&id, None).await?.ok_or_else(|| DockerError::missing(format!("image {id}")))
    }

    async fn inspect_image(&self, name: &str, platform: Option<&Platform>) -> Result<Option<ImageInspect>, DockerError> {
        let platform = platform.map(serde_json::to_string).transpose()?;
        allow_missing(self.api().inspect_image(name, Some(InspectImageOptions { platform, ..InspectImageOptions::default() })).await)
    }
}

// --- [REGISTRIES]

impl Docker {
    pub async fn resolve(&self, reference: &Reference, platform: &Platform) -> Result<PinnedImage, DockerError> {
        let inspecting = reference.digest().map(|digest| self.image(digest, Some(platform)));
        match OptionFuture::from(inspecting).await.transpose()?.flatten() {
            Some(_) => Ok(PinnedImage::try_from(reference)?),
            None => Ok(self.registry.resolve(reference).await?.image),
        }
    }

    pub async fn acquire(&self, image: &PinnedImage, platform: Option<&Platform>) -> Result<Image, DockerError> {
        if let Some(held) = self.image(image.digest.as_ref(), platform).await? {
            return Ok(held);
        }
        let pull = Pull::new(self, &image.reference.whole(), platform);
        let pulling = || {
            self.registry.pull(image, refusal, async |place, login| {
                pull.fetch(&place.reference.whole(), login.as_ref()).await?;
                let pulled = self.image(image.digest.as_ref(), platform).await?;
                pulled.ok_or_else(|| DockerError::InputChanged { resource: Resource::Image(place.reference.whole()) })
            })
        };
        pull.run(pulling).await
    }
}

fn registry_status(failure: &DockerError) -> Option<u16> {
    const CUT: &str = "connection reset by peer";
    let DockerError::Operation { source: Error::DockerResponseServerError { message, .. } | Error::DockerStreamError { error: message }, .. } = failure else { return None };
    let cause = message.rsplit(": ").next().unwrap_or(message);
    cause.split(' ').next().and_then(|code| code.parse().ok()).or_else(|| (cause == CUT).then_some(502))
}

fn refusal(failure: &DockerError) -> ErrorKind {
    match registry_status(failure) {
        Some(401 | 403) => ErrorKind::PermissionDenied,
        Some(404) => ErrorKind::NotFound,
        Some(_) | None => failure.kind(),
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
        let pulling = (needs_import && !self.host().machine.is_local()).then(|| self.pull_layout(layout, platform));
        let served = OptionFuture::from(pulling).await.transpose().inspect_err(|error| tracing::debug!(error = %Report::new(error), "sending the whole image")).ok().flatten();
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

    async fn pull_layout(&self, layout: &Layout, platform: &Platform) -> Result<String, DockerError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let forward = self.host().machine.current().await?.expose(listener.local_addr()?).await?;
        let served = format!("{}/{}@{}", forward.address, layout.digest().digest(), layout.digest());
        let name = layout.names().first().cloned().unwrap_or_else(|| layout.digest().to_string());
        let pull = Pull::new(self, &name, Some(platform));
        tokio::select! {
            Err(stopped) = layout.serve(listener) => Err(stopped.into()),
            pulled = pull.run(|| pull.fetch(&served, None)) => pulled.map(|()| served),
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

    pub async fn prune_images(&self, keep: impl Fn(&ImageSummary, &str) -> bool, bound: NonZero<usize>) -> Result<Vec<String>, DockerError> {
        let listed = self.api().list_images(None::<ListImagesOptions>).await.map_err(DockerError::from)?;
        let unneeded = listed.into_iter().map(|image| {
            let names = if image.repo_tags.is_empty() { slice::from_ref(&image.id) } else { image.repo_tags.as_slice() };
            let (removed, kept) = names.iter().cloned().partition::<Vec<_>, _>(|name| !keep(&image, name));
            if image.containers > 0 && kept.is_empty() && removed.len() > 1 { Vec::new() } else { removed }
        });
        let unneeded = unneeded.collect::<Vec<_>>();
        let removing = stream::iter(unneeded).map(async |names| {
            let gone = stream::iter(names).map(Ok).try_filter_map(async |name| match allow_missing(self.api().remove_image(&name, None::<RemoveImageOptions>, None).await) {
                Err(used) if used.status() == Some(409) => Ok(None),
                removal => Ok::<_, DockerError>(removal?.map(|_| name)),
            });
            gone.try_collect::<Vec<_>>().await
        });
        let (removed, failed): (Vec<_>, Vec<_>) = removing.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        DockerError::all(failed).map(|()| removed.into_iter().flatten().collect())
    }
}
