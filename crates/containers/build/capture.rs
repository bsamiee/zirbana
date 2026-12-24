use core::{fmt, iter};
use std::collections::BTreeMap;
use std::io;

use futures::future;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use secrecy::SecretString;
use zirbana_docker::Docker;
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Client, InspectedImage, Layout, PinnedImage, platforms};

use crate::buildkit::{Builder, FileTree, Observer};
use crate::definition::{Image, ImageDefinition, Recipe, platform_tag};
use crate::ecosystems::EcosystemError;
use crate::ecosystems::evaluation::Evaluation;
use crate::errors::BuildError;
use crate::source::{Snapshot, SourceError, WorkingTree};

// --- [VALUES] --------------------------------------------------------------------------

const DEFINITION: &str = "application/x.image-definition.v1+json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Capture {
    definition: ImageDefinition,
    source: Snapshot,
}

#[derive(Debug, Clone, Copy)]
pub enum Destination<'build> {
    Engine(&'build Docker),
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
        let mut platforms = platforms.clone();
        platforms.sort_by_key(|platform| platforms::display(platform).to_string());
        let definition = ImageDefinition {
            tree: source.tree(),
            dockerfile,
            arguments: application.map_or_default(|application| application.arguments.clone()),
            secrets: application.map_or_default(|application| application.secrets.clone()),
            labels: labels.clone(),
            cross,
            platforms,
        };
        Ok(Capture { definition, source })
    }
}

impl Capture {
    #[must_use]
    pub const fn definition(&self) -> &ImageDefinition { &self.definition }

    pub async fn build(&self, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let target = self.definition.published_in(build.repository);
        let missing = self.definition.secrets.iter().find(|&secret| !build.secrets.contains_key(secret));
        missing.map_or(Ok(()), |name| Err(BuildError::Secret { name: name.clone() }))?;
        match build.destination {
            Destination::Engine(docker) => Ok(self.load(docker, &target, build).await?),
            Destination::Registry(builders) => self.push(builders, &target, build).await,
        }
    }

    pub async fn publish(&self, registry: &Client, repository: &Reference) -> Result<PinnedImage, BuildError> {
        Ok(registry.publish(&self.pack().await?, &self.definition.published_in(repository)).await?)
    }

    pub async fn fetch(registry: &Client, reference: &Reference) -> Result<Self, BuildError> {
        let InspectedImage { image, variants } = registry.inspect(reference).await?;
        let artifact = if variants.is_empty() {
            image
        } else {
            let found = registry.referrers(&image, Some(DEFINITION)).await?.into_iter().next();
            image.with_digest(found.ok_or_else(|| BuildError::Uncaptured { image: reference.whole() })?.digest().clone())?
        };
        let (definition, source) = registry.unpack(&artifact, |definition: &ImageDefinition, files| Ok(Snapshot::unpack(files, definition.tree.kind()))).await?;
        let source = source?;
        let (expected, found) = (definition.tree, source.tree());
        if expected == found { Ok(Self { definition, source }) } else { Err(SourceError::Changed { expected, found }.into()) }
    }

    async fn load(&self, docker: &Docker, target: &Reference, build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        let name = target.whole();
        let mut held = Vec::new();
        for platform in &self.definition.platforms {
            held.extend(docker.image(&name, Some(platform)).await?);
        }
        let digest = match held.pop().filter(|_| held.len() + 1 == self.definition.platforms.len().get()) {
            Some(held) => held.id,
            None => {
                let digest = Builder::docker(docker).await?.image(&name, &self.definition, FileTree::read(&self.source).await?, build).await?;
                docker.tag_image(digest.as_ref(), &name).await?;
                digest
            }
        };
        Ok(PinnedImage::new(target, digest, None))
    }

    async fn push(&self, builders: &[Builder], target: &Reference, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let registry = build.registry;
        let held = find(registry, target).await?;
        if let Some(InspectedImage { image, .. }) = held.filter(|held| !held.variants.is_empty()) {
            return Ok(image);
        }
        let (artifact, files) = (self.pack().await?, FileTree::read(&self.source).await?);
        registry.publish(&artifact, target).await.map_err(BuildError::from)?;
        let tag = |platform: &Platform| platform_tag(target, target.tag().unwrap_or_default(), &platforms::display(platform).to_string());
        let parts = future::join_all(self.definition.platforms.iter().map(async |platform| {
            let (part, definition) = (tag(platform), ImageDefinition { platforms: NEVec::new(platform.clone()), ..self.definition.clone() });
            let runs = |builder: &&Builder| definition.cross || builder.platforms().iter().any(|offered| platforms::matches(offered, platform));
            match (find(registry, &part).await?, builders.iter().find(runs)) {
                (Some(InspectedImage { image, .. }), _) => Ok(Some(image.digest)),
                (None, Some(builder)) => builder.image(&part.whole(), &definition, files.clone(), build).await.map(Some),
                (None, None) => Ok(None),
            }
        }));
        let settled = future::join_all(iter::zip(&self.definition.platforms, parts.await).map(async |(platform, part)| match part? {
            Some(digest) => Ok(digest),
            None => Ok(find(registry, &tag(platform)).await?.ok_or_else(|| BuildError::Unoffered { platform: platforms::display(platform).to_string() })?.image.digest),
        }));
        let (digests, failed): (Vec<Digest>, Vec<BuildError>) = settled.await.into_iter().partition_result();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        let named = async {
            let image = registry.join(target, &digests).await?;
            registry.attach(&image, &artifact).await?;
            registry.copy(&image, target).await
        };
        Ok(named.await.map_err(BuildError::from)?)
    }

    async fn pack(&self) -> Result<Layout, BuildError> {
        let (source, definition) = (self.source.clone(), serde_json::to_vec(&self.definition).map_err(io::Error::from)?);
        Ok(Layout::pack([(Kind::Artifact(MediaType::from(DEFINITION), definition), move |layer: &mut Layer<'_>| source.pack(layer).map_err(io::Error::other))]).await?)
    }
}

async fn find(registry: &Client, target: &Reference) -> Result<Option<InspectedImage>, BuildError> {
    match registry.inspect(target).await {
        Err(absent) if absent.is_missing() => Ok(None),
        found => Ok(found.map(Some)?),
    }
}
