use core::cmp::Ordering;
use core::{fmt, iter, ptr};
use std::collections::BTreeMap;
use std::io;

use bollard::query_parameters::RemoveImageOptions;
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use secrecy::SecretString;
use uuid::Uuid;
use zirbana_docker::{Docker, DockerError};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, platforms, tagged};

use crate::buildkit::{Builder, FileTree, Observer};
use crate::definition::{Content, Image, ImageDefinition, Recipe, part};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{EcosystemError, VariableName};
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
    Capture(Box<Capture>),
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
    pub secrets: BTreeMap<VariableName, SecretString> = BTreeMap::new(),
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
        let recipe = match content {
            Content::Files { folder, from: None } => Recipe::files(folder, generated),
            Content::Files { folder, from: Some(application) } => Recipe::application(application, application.inputs(self.manifests().await?, run).await?, Some(folder), generated),
            Content::Application(application) => Recipe::application(application, application.inputs(self.manifests().await?, run).await?, None, generated),
        };
        let (Recipe { dockerfile, cross, paths, written }, application) = (recipe?, content.application());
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

    fn nearest<'builders, T>(&self, builders: impl Iterator<Item = (T, &'builders Builder)>, platform: &Platform) -> Result<(T, &'builders Builder), BuildError> {
        let rank = |builder: &Builder| builder.platforms().iter().position(|offered| platforms::compare(offered, platform).is_some_and(Ordering::is_ge));
        let ranked = builders.filter_map(|(owner, builder)| Some((rank(builder).or(self.definition.cross.then_some(usize::MAX))?, (owner, builder))));
        let nearest = ranked.min_by_key(|(position, _)| *position);
        nearest.map(|(_, nearest)| nearest).ok_or_else(|| BuildError::Unoffered { platform: platforms::display(platform).to_string() })
    }

    // --- [REGISTRY]

    pub async fn find(registry: &Client, repository: &Reference, digest: &Digest) -> Result<Option<Artifact>, BuildError> {
        let target = tagged(repository, digest.digest());
        if let Some(image) = registry.find(&target).await? {
            return Ok(Some(Artifact::Image(image)));
        }
        let Some(image) = registry.find(&part(&target, CAPTURE)).await? else { return Ok(None) };
        let capture = Self::unpack(registry, &image).await?;
        let found = capture.definition.digest();
        if found == *digest { Ok(Some(Artifact::Capture(Box::new(capture)))) } else { Err(RegistryError::Content { expected: digest.clone(), found }.into()) }
    }

    pub async fn publish(&self, registry: &Client, repository: &Reference) -> Result<PinnedImage, BuildError> {
        let target = part(&self.definition.published_in(repository), CAPTURE);
        match registry.find(&target).await? {
            Some(image) => Ok(image),
            None => Ok(registry.publish(&self.pack().await?, &target).await?),
        }
    }

    pub async fn fetch(registry: &Client, image: &PinnedImage) -> Result<Option<Self>, BuildError> {
        match registry.referrers(image, Some(DEFINITION)).await?.first() {
            Some(capture) => Self::unpack(registry, &image.with_digest(capture.digest().clone())?).await.map(Some),
            None => Ok(None),
        }
    }

    async fn unpack(registry: &Client, artifact: &PinnedImage) -> Result<Self, BuildError> {
        let (definition, source) = registry.unpack(artifact, |definition: &ImageDefinition, files| Ok(Snapshot::unpack(files, definition.tree.kind()))).await?;
        let source = source?;
        let (expected, found) = (definition.tree, source.tree());
        if expected == found { Ok(Self { definition, source }) } else { Err(SourceError::Changed { expected, found }.into()) }
    }

    async fn push(&self, builders: &[Builder], target: &Reference, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let (registry, platforms) = (build.registry, &self.definition.platforms);
        if let Some(image) = registry.find(target).await.map_err(BuildError::from)? {
            return Ok(image);
        }
        let tag = |platform: &Platform| part(target, &platforms::display(platform).to_string());
        let files = FileTree::read(&self.source).await.map_err(BuildError::from)?;
        let exported = [target.registry(), target.repository()].join("/");
        let attempting = future::join_all(platforms.iter().map(async |platform| {
            let tag = tag(platform);
            let image = match registry.find(&tag).await? {
                Some(image) => image,
                None => {
                    let (_, builder) = self.nearest(builders.iter().enumerate(), platform)?;
                    let digest = builder.image(&tag.whole(), &exported, &self.definition.clone().on(NEVec::new(platform.clone())), files.clone(), build).await?;
                    PinnedImage::new(&target.clone_with_digest(digest.to_string()), digest, None)
                }
            };
            Ok::<_, BuildError>(registry.claim(&image, &tag).await?.digest)
        }));
        let (capture, attempted) = future::join(self.publish(registry, build.repository), attempting).await;
        let capture = capture?;
        let settling = iter::zip(platforms, attempted).map(async |(platform, attempt)| match attempt {
            Err(unoffered @ BuildError::Unoffered { .. }) => registry.find(&tag(platform)).await?.map(|image| image.digest).ok_or(unoffered),
            settled => settled,
        });
        let (digests, failed): (Vec<_>, Vec<_>) = future::join_all(settling).await.into_iter().partition_result();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        let named = async {
            let image = registry.join(target, &digests).await?;
            registry.attach(&image, &capture).await?;
            registry.copy(&image, target).await
        };
        Ok(named.await.map_err(BuildError::from)?)
    }

    // --- [ENGINES]

    async fn load(&self, engines: &NEVec<&Docker>, target: &Reference, build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        let (name, platforms) = (target.whole(), &self.definition.platforms);
        let holding = engines.iter().map(async |docker| {
            let held = settled::<_, _, Option<Vec<_>>>(platforms.iter().map(|platform| docker.image(&name, Some(platform)))).await?;
            Ok::<_, DockerError>(held.and_then(|held| Some(held.into_iter().next()?.id)))
        });
        let held = settled::<_, _, Vec<_>>(holding).await?;
        let parts = match iter::zip(engines, &held).find_map(|(&docker, held)| Some((docker, held.clone()?))) {
            Some(holder) => vec![holder],
            None => self.built(engines, target, build).await?,
        };
        let lacking = iter::zip(engines, held).filter(|(docker, held)| !matches!(&*parts, [(origin, digest)] if ptr::eq(*origin, **docker) || held.as_ref() == Some(digest)));
        let lacking = lacking.map(|(docker, _)| docker).collect::<Vec<_>>();
        let layout = match (&*parts, &*lacking) {
            ([(_, digest)], []) => return Ok(PinnedImage::new(target, digest.clone(), None)),
            ([(origin, _)], _) => origin.export_image(&name, platforms).await?,
            (several, _) => {
                let exporting = iter::zip(several, platforms).map(async |((docker, digest), platform)| docker.export_image(digest.as_ref(), &NEVec::new(platform.clone())).await);
                Layout::join(settled::<_, _, Vec<_>>(exporting).await?, Some(target))?
            }
        };
        let copying = lacking.iter().map(async |docker| stream::iter(platforms).map(Ok).try_for_each(async |platform| docker.import_image(&layout, platform).await.map(drop)).await);
        settled::<_, _, ()>(copying).await?;
        Ok(PinnedImage::new(target, layout.digest().clone(), None))
    }

    async fn built<'engines>(&self, engines: &NEVec<&'engines Docker>, target: &Reference, build: &Build<'_>) -> Result<Vec<(&'engines Docker, Digest)>, BuildError> {
        let builders = settled::<_, _, Vec<_>>(engines.iter().map(|docker| Builder::docker(docker))).await?;
        let files = FileTree::read(&self.source).await?;
        let building = self.definition.platforms.iter().map(async |platform| {
            let (&docker, builder) = self.nearest(iter::zip(engines, &builders), platform)?;
            let definition = self.definition.clone().on(NEVec::new(platform.clone()));
            let (name, exported) = (definition.published_in(build.repository).whole(), part(target, &Uuid::new_v4().simple().to_string()).whole());
            let digest = builder.image(&name, &exported, &definition, files.clone(), build).await?;
            docker.tag_image(digest.as_ref(), &name).await?;
            docker.api().remove_image(&exported, None::<RemoveImageOptions>, None).await.map_err(DockerError::from)?;
            Ok::<_, BuildError>((docker, digest))
        });
        settled(building).await
    }

    async fn pack(&self) -> Result<Layout, BuildError> {
        let (source, definition) = (self.source.clone(), serde_json::to_vec(&self.definition).map_err(io::Error::from)?);
        Ok(Layout::pack([(Kind::Artifact(MediaType::from(DEFINITION), definition), move |layer: &mut Layer<'_>| source.pack(layer).map_err(io::Error::other))]).await?)
    }
}

async fn settled<T, E, C: FromIterator<T>>(work: impl IntoIterator<Item: Future<Output = Result<T, E>>>) -> Result<C, E> { future::join_all(work).await.into_iter().collect() }
