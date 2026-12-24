use core::num::NonZero;
use core::{fmt, iter, ptr};
use std::collections::BTreeMap;
use std::{io, thread};

use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use secrecy::SecretString;
use tokio::sync::OnceCell;
use zirbana_docker::{Docker, DockerError};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, platforms};

use crate::buildkit::{Builder, FileTree, Observer};
use crate::definition::{Image, ImageDefinition, Recipe, part, tagged};
use crate::ecosystems::EcosystemError;
use crate::ecosystems::evaluation::Evaluation;
use crate::errors::BuildError;
use crate::source::{Snapshot, SourceError, WorkingTree};

// --- [VALUES] --------------------------------------------------------------------------

const DEFINITION: &str = "application/x.image-definition.v1+json";
const CAPTURE: &str = "capture";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Capture {
    definition: ImageDefinition,
    source: Snapshot,
}

#[derive(Debug, Clone)]
pub enum Artifact {
    Image(PinnedImage),
    Capture(Capture),
}

#[derive(Debug, Clone, Copy)]
pub enum Destination<'build> {
    Engines(&'build NEVec<&'build Docker>),
    Registry(&'build [Builder]),
}

pub struct Build<'build> {
    pub registry: &'build Client,
    pub repository: &'build Reference,
    pub destination: Destination<'build>,
    pub secrets: BTreeMap<String, SecretString> = BTreeMap::new(),
    pub cache: Option<&'build Reference> = None,
    pub observer: Option<Observer> = None,
}

impl fmt::Debug for Build<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Build").field("repository", &self.repository).field("destination", &self.destination).finish_non_exhaustive() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn capture<E>(&self, image: &Image, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Capture, E>
    where E: From<EcosystemError> + From<SourceError> {
        let Image { content, platforms, generated, labels } = image;
        let application = content.application();
        let inputs = match application {
            Some(application) => Some(application.inputs(self.manifests().await?, run).await?),
            None => None,
        };
        let Recipe { dockerfile, cross, paths, written } = Recipe::new(content, inputs, generated)?;
        let source = self.scope(paths).await?.with(written).await?;
        let definition = ImageDefinition {
            tree: source.tree(),
            dockerfile,
            arguments: application.map_or_default(|application| application.arguments.clone()),
            secrets: application.map_or_default(|application| application.secrets.clone()),
            labels: labels.clone(),
            cross,
            platforms: platforms.clone(),
        };
        Ok(Capture { definition: definition.on(platforms.clone()), source })
    }
}

impl Capture {
    #[must_use]
    pub const fn definition(&self) -> &ImageDefinition { &self.definition }

    #[must_use]
    pub fn on(&self, platforms: NEVec<Platform>) -> Self { Self { definition: self.definition.clone().on(platforms), source: self.source.clone() } }

    pub async fn build(&self, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let target = self.definition.published_in(build.repository);
        match build.destination {
            Destination::Engines(engines) => Ok(self.load(engines, &target, build).await?),
            Destination::Registry(builders) => self.push(builders, &target, build).await,
        }
    }

    // --- [REGISTRY]

    pub async fn find(registry: &Client, repository: &Reference, digest: &Digest) -> Result<Option<Artifact>, BuildError> {
        let target = tagged(repository, digest.digest().to_owned());
        if let Some(image) = registry.find(&target).await? {
            return Ok(Some(Artifact::Image(image)));
        }
        let Some(image) = registry.find(&part(&target, CAPTURE)).await? else { return Ok(None) };
        let capture = Self::unpack(registry, &image).await?;
        let found = capture.definition.digest();
        if found == *digest { Ok(Some(Artifact::Capture(capture))) } else { Err(RegistryError::Content { expected: digest.clone(), found }.into()) }
    }

    pub async fn publish(&self, registry: &Client, repository: &Reference) -> Result<PinnedImage, BuildError> {
        let target = part(&self.definition.published_in(repository), CAPTURE);
        match registry.find(&target).await? {
            Some(image) => Ok(image),
            None => Ok(registry.publish(&self.pack().await?, &target).await?),
        }
    }

    pub async fn fetch(registry: &Client, image: &PinnedImage) -> Result<Self, BuildError> {
        let found = registry.referrers(image, Some(DEFINITION)).await?.into_iter().next();
        let digest = found.ok_or_else(|| BuildError::Uncaptured { image: image.reference.clone() })?.digest().clone();
        Self::unpack(registry, &image.with_digest(digest)?).await
    }

    async fn unpack(registry: &Client, artifact: &PinnedImage) -> Result<Self, BuildError> {
        let (definition, source) = registry.unpack(artifact, |definition: &ImageDefinition, files| Ok(Snapshot::unpack(files, definition.tree.kind()))).await?;
        let source = source?;
        let (expected, found) = (definition.tree, source.tree());
        if expected == found { Ok(Self { definition, source }) } else { Err(SourceError::Changed { expected, found }.into()) }
    }

    async fn push(&self, builders: &[Builder], target: &Reference, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let registry = build.registry;
        if let Some(image) = registry.find(target).await.map_err(BuildError::from)? {
            return Ok(image);
        }
        let (files, packed, capture) = (FileTree::read(&self.source).await?, self.pack().await?, part(target, CAPTURE));
        if registry.find(&capture).await.map_err(BuildError::from)?.is_none() {
            registry.publish(&packed, &capture).await.map_err(BuildError::from)?;
        }
        let tag = |platform: &Platform| part(target, &platforms::display(platform).to_string());
        let attempted = future::join_all(self.definition.platforms.iter().map(async |platform| {
            let (tag, definition) = (tag(platform), self.definition.clone().on(NEVec::new(platform.clone())));
            let offers = |builder: &Builder| builder.platforms().iter().position(|offered| platforms::matches(offered, platform)).or(definition.cross.then_some(usize::MAX));
            let nearest = builders.iter().filter_map(|builder| Some((offers(builder)?, builder))).min_by_key(|(rank, _)| *rank);
            match (registry.find(&tag).await?, nearest) {
                (Some(image), _) => Ok::<_, BuildError>(Some(image.digest)),
                (None, Some((_, builder))) => {
                    let digest = builder.image(&tag.whole(), &definition, files.clone(), build).await?;
                    let pushed = PinnedImage::new(&target.clone_with_digest(digest.to_string()), digest, None).with_credentials(registry.credentials()).await?;
                    Ok(Some(registry.claim(&pushed, &tag).await?.digest))
                }
                (None, None) => Ok(None),
            }
        }));
        let settled = future::join_all(iter::zip(&self.definition.platforms, attempted.await).map(async |(platform, digest)| match digest? {
            Some(digest) => Ok(digest),
            None => Ok(registry.find(&tag(platform)).await?.ok_or_else(|| BuildError::Unoffered { platform: platforms::display(platform).to_string() })?.digest),
        }));
        let (digests, failed): (Vec<Digest>, Vec<BuildError>) = settled.await.into_iter().partition_result();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        let named = async {
            let image = registry.join(target, &digests).await?;
            registry.attach(&image, &packed).await?;
            registry.copy(&image, target).await
        };
        Ok(named.await.map_err(BuildError::from)?)
    }

    // --- [ENGINES]

    async fn load(&self, engines: &NEVec<&Docker>, target: &Reference, build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        let (name, platforms, bound) = (target.whole(), &self.definition.platforms, thread::available_parallelism().map_or(1, NonZero::get));
        let holding = async |docker: &Docker| {
            let held = stream::iter(platforms).then(|platform| docker.image(&name, Some(platform))).try_collect::<Vec<_>>().await?;
            Ok::<_, DockerError>(held.into_iter().collect::<Option<Vec<_>>>().and_then(|held| Some(held.into_iter().next()?.id)))
        };
        let held = stream::iter(engines).map(|docker| holding(docker)).buffered(bound).try_collect::<Vec<_>>().await?;
        let found = iter::zip(engines, &held).find_map(|(&docker, held)| Some((docker, held.clone()?)));
        let (origin, digest) = match found {
            Some(found) => found,
            None => {
                let builder = *engines.first();
                let digest = Builder::docker(builder).await?.image(&name, &self.definition, FileTree::read(&self.source).await?, build).await?;
                builder.tag_image(digest.as_ref(), &name).await?;
                (builder, digest)
            }
        };
        let layout = OnceCell::new();
        let lacking = iter::zip(engines, held).filter(|(docker, held)| !ptr::eq(**docker, origin) && held.as_ref() != Some(&digest));
        let copied = stream::iter(lacking).map(async |(docker, _)| {
            let layout = layout.get_or_try_init(|| origin.export_image(&name, platforms)).await?;
            stream::iter(platforms).map(Ok).try_for_each(async |platform| docker.import_image(layout, platform).await.map(drop)).await
        });
        copied.buffer_unordered(bound).try_collect::<()>().await?;
        Ok(PinnedImage::new(target, digest, None))
    }

    async fn pack(&self) -> Result<Layout, BuildError> {
        let (source, definition) = (self.source.clone(), serde_json::to_vec(&self.definition).map_err(io::Error::from)?);
        Ok(Layout::pack([(Kind::Artifact(MediaType::from(DEFINITION), definition), move |layer: &mut Layer<'_>| source.pack(layer).map_err(io::Error::other))]).await?)
    }
}
