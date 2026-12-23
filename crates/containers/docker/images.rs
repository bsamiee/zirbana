use core::num::NonZero;
use core::pin::pin;
use std::io;
use std::path::Path;

use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::{Identity, ImageConfig, ImageInspect, ImageManifestSummaryKindEnum, OciPlatform, SystemInfo};
use bollard::query_parameters::{CreateImageOptions, ExportImageOptions, ImportImageOptions, InspectImageOptions, PushImageOptions, RemoveImageOptions, TagImageOptions};
use futures::{TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::ExposeSecret;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;
use validated::Validated;
use zirbana_registry::{Client, Credential, Layout, PinnedImage, Variant, platforms};

use crate::client::{Daemon, Docker, joined};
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
    #[must_use]
    pub const fn image_id(self, variant: &Variant) -> &Digest {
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
    pub identity: Option<Identity>,
    repository_digests: Vec<Digest>,
}

impl Image {
    #[must_use]
    pub fn has_digest(&self, digest: &Digest) -> bool { &self.id == digest || self.manifest.as_ref() == Some(digest) || self.repository_digests.contains(digest) }

    #[must_use]
    pub fn reference(&self) -> ImageReference { ImageReference { name: self.id.to_string(), digest: self.id.clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushedImage {
    pub root: Digest,
    pub variant: Variant,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Docker {
    pub async fn image(&self, name: &str, platform: Option<&Platform>) -> Result<Option<Image>, DockerError> {
        let digest = |text: String| text.parse::<Digest>().map_err(|_| DockerError::missing(format!("digest of image {name}")));
        let options = platform.map(|_| InspectImageOptions { manifests: true, platform: None });
        let Some(held) = found(self.api().inspect_image(name, options).await)? else { return Ok(None) };
        let repository_digests = held.repo_digests.iter().flatten().filter_map(|reference| reference.rsplit_once('@')).map(|(_, text)| digest(text.to_owned())).collect::<Result<_, _>>()?;
        let id = digest(held.id.clone().unwrap_or_default())?;
        let (manifest, config, identity) = match (platform, &held.manifests) {
            (Some(platform), Some(manifests)) => {
                let candidates = manifests
                    .iter()
                    .filter(|entry| entry.available && matches!(entry.kind, None | Some(ImageManifestSummaryKindEnum::IMAGE)))
                    .filter_map(|entry| Some((entry, entry.image_data.as_ref()?)))
                    .filter(|(_, data)| decode(&data.platform).is_some_and(|variant| platforms::matches(&variant, platform)))
                    .collect::<Vec<_>>();
                match candidates.as_slice() {
                    [] => return Ok(None),
                    [(entry, data)] if entry.id.as_str() == id.as_ref() => (Some(id.clone()), held.config, held.identity.or_else(|| data.identity.clone())),
                    _ => {
                        let selecting = InspectImageOptions { manifests: false, platform: Some(encode(platform)?) };
                        let Some(selected) = found(self.api().inspect_image(id.as_ref(), Some(selecting)).await)? else { return Ok(None) };
                        let child = selected.id.unwrap_or_default();
                        let Some((_, data)) = candidates.into_iter().find(|(entry, _)| entry.id == child) else { return Ok(None) };
                        (Some(digest(child)?), selected.config, selected.identity.or_else(|| data.identity.clone()))
                    }
                }
            }
            (Some(wanted), None) if !runs_on(&held, wanted) => return Ok(None),
            (None, _) | (Some(_), None) => (None, held.config, held.identity),
        };
        Ok(Some(Image { id, manifest, config, identity, repository_digests }))
    }

    pub async fn has_image(&self, image: &PinnedImage) -> Result<bool, DockerError> { Ok(self.image(&image.reference, None).await?.is_some_and(|held| held.has_digest(&image.digest))) }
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

    pub async fn pull(&self, reference: &str, platform: Option<&Platform>, credential: Option<&Credential>) -> Result<(), DockerError> {
        let options =
            CreateImageOptions { from_image: Some(reference.to_owned()), platform: platform.map_or_default(|platform| platforms::display(platform).to_string()), ..CreateImageOptions::default() };
        let pulling = self.api().create_image(Some(options), None, credential.map(credentials));
        pulling.try_for_each(async |_| Ok(())).await.map_err(|source| registry(source, |source| DockerError::Pull { image: reference.to_owned(), source }))
    }

    pub async fn push(&self, client: &Client, image: &Digest, target: &Reference, platform: &Platform) -> Result<PushedImage, NEVec<DockerError>> {
        let (Some(tag), None) = (target.tag(), target.digest()) else { return Err(DockerError::missing(format!("tag to push `{target}` as")).into()) };
        let credential = client.credential(target).map_err(DockerError::from)?.map(|held| credentials(&held.credential));
        let repository = format!("{}/{}", target.registry(), target.repository());
        let tagged = format!("{repository}:{tag}");
        let created = match self.image(&tagged, None).await? {
            Some(prior) if !prior.has_digest(image) => return Err(DockerError::ImageChanged { image: tagged, digest: image.clone() }.into()),
            prior => prior.is_none(),
        };
        let sending = PushImageOptions { tag: Some(tag.to_owned()), platform: Some(encode(platform)?) };
        let tagging = TagImageOptions { repo: Some(repository.clone()), tag: Some(tag.to_owned()) };
        let (docker, image) = (self.clone(), image.clone());
        let stopped = CancellationToken::new();
        let _cancel = stopped.clone().drop_guard();
        let interrupted = || DockerError::Io(io::ErrorKind::Interrupted.into());
        let pushing = tokio::spawn(async move {
            if stopped.is_cancelled() {
                return Err(interrupted().into());
            }
            let pushed = async {
                if created {
                    docker.api().tag_image(image.as_ref(), Some(tagging)).await?;
                }
                tokio::select! {
                    biased;
                    () = stopped.cancelled() => Err(interrupted()),
                    sent = docker.api().push_image(&repository, Some(sending), credential).try_for_each(async |_| Ok(())) =>
                        sent.map_err(|source| registry(source, |source| DockerError::Push { image: tagged.clone(), source })),
                }
            }
            .await;
            let untagged = async {
                if created && docker.image(&tagged, None).await?.is_some_and(|held| held.has_digest(&image)) {
                    found(docker.api().remove_image(&tagged, Some(RemoveImageOptions { noprune: true, ..RemoveImageOptions::default() }), None).await)?;
                }
                Ok::<_, DockerError>(())
            }
            .await;
            Validated::from(pushed).map2(Validated::from(untagged), |(), ()| ()).ok()
        });
        joined(pushing.await)??;
        let held = client.inspect(target, Some(platform), NonZero::<usize>::MIN).await.map_err(DockerError::from)?;
        match held.variants.into_iter().filter(|variant| platforms::matches(&variant.platform, platform)).exactly_one() {
            Ok(variant) => Ok(PushedImage { root: held.image.digest, variant }),
            Err(_) => Err(DockerError::missing(format!("{target} for {}", platforms::display(platform))).into()),
        }
    }
}

fn credentials(credential: &Credential) -> DockerCredentials {
    let token = Some(credential.token().expose_secret().to_owned());
    match credential.user() {
        Some(user) => DockerCredentials { username: Some(user.to_owned()), password: token, ..DockerCredentials::default() },
        None => DockerCredentials { registrytoken: token, ..DockerCredentials::default() },
    }
}

fn registry(source: Error, failed: impl FnOnce(Error) -> DockerError) -> DockerError {
    match DockerError::from(source) {
        DockerError::Engine(source) => failed(source),
        other => other,
    }
}

// --- [LAYOUTS]

impl Docker {
    pub async fn export_image(&self, digest: &Digest, platforms: &NEVec<Platform>, staging: Option<&Path>) -> Result<Layout, DockerError> {
        let expected = stream::iter(platforms.iter().map(Ok))
            .and_then(async |platform| {
                let held = self.image(digest.as_ref(), Some(platform)).await?.filter(|held| held.has_digest(digest));
                held.map(|held| (platform, held)).ok_or_else(|| DockerError::ImageMissing { digest: digest.clone() })
            })
            .try_collect::<Vec<_>>()
            .await?;
        let file = staging.map_or_else(NamedTempFile::new, NamedTempFile::new_in)?;
        let mut output = tokio::fs::File::from_std(file.reopen()?);
        let options = ExportImageOptions { platform: Some(platforms.iter().map(encode).collect::<Result<_, _>>()?) };
        let mut chunks = pin!(self.api().export_image(digest.as_ref(), Some(options)));
        while let Some(bytes) = chunks.try_next().await.map_err(|source| DockerError::Transfer { digest: digest.clone(), source })? {
            output.write_all(&bytes).await?;
        }
        output.flush().await?;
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
        let importing = self.api().import_image_stream(ImportImageOptions { quiet: true, platform }, ReaderStream::new(input), None);
        importing.try_for_each(async |_| Ok(())).await.map_err(|source| DockerError::Transfer { digest: digest.clone(), source })?;
        observe().await?.ok_or_else(|| DockerError::ImageMissing { digest: digest.clone() })
    }
}
