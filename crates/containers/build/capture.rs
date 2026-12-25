use core::cmp::Ordering;
use core::pin::pin;
use core::{fmt, iter, ptr};
use std::collections::BTreeMap;
use std::io;

use bollard::errors::Error;
use bollard::query_parameters::RemoveImageOptions;
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use secrecy::SecretString;
use tokio::sync::OnceCell;
use zirbana_docker::{Docker, DockerError};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, platforms, tagged};

use crate::buildkit::{Builder, FileTree, Observer};
use crate::definition::{Image, ImageDefinition, Recipe, part};
use crate::ecosystems::EcosystemError;
use crate::ecosystems::evaluation::Evaluation;
use crate::errors::BuildError;
use crate::source::{Snapshot, SourceError, WorkingTree};

// --- [VALUES] --------------------------------------------------------------------------

const DEFINITION: &str = "application/x.image-definition.v1+json";
const CAPTURE: &str = "capture";
const BUILD: &str = "build";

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

enum Supply<'engines> {
    Engine(&'engines Docker, Digest),
    Layout(Layout),
}

impl Supply<'_> {
    const fn digest(&self) -> &Digest {
        match self {
            Self::Engine(_, digest) => digest,
            Self::Layout(layout) => layout.digest(),
        }
    }

    fn is_held_by(&self, docker: &Docker) -> bool { matches!(self, Self::Engine(origin, _) if ptr::eq(*origin, docker)) }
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
            Destination::Engines(engines) => self.load(engines, &target, build).await,
            Destination::Registry(builders) => self.push(builders, &target, build).await,
        }
    }

    fn nearest<'builders>(&self, builders: &'builders [Builder], platform: &Platform) -> Result<(usize, &'builders Builder), BuildError> {
        let rank = |builder: &Builder| builder.platforms().iter().position(|offered| platforms::compare(offered, platform).is_some_and(Ordering::is_ge));
        let ranked = builders.iter().enumerate().map(|(index, builder)| (rank(builder), index, builder));
        let nearest = ranked.filter(|(place, ..)| place.is_some() || self.definition.cross).min_by_key(|(place, ..)| (place.is_none(), *place));
        nearest.map(|(_, index, builder)| (index, builder)).ok_or_else(|| BuildError::Unoffered { platform: platforms::display(platform).to_string() })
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
        let (registry, platforms, files) = (build.registry, &self.definition.platforms, OnceCell::new());
        if let Some(image) = registry.find(target).await.map_err(BuildError::from)? {
            return Ok(image);
        }
        let tag = |platform: &Platform| part(target, &platforms::display(platform).to_string());
        let attempting = future::join_all(platforms.iter().map(async |platform| {
            let tag = tag(platform);
            match (registry.find(&tag).await?, self.nearest(builders, platform)) {
                (None, Ok((_, builder))) => {
                    let files = files.get_or_try_init(|| FileTree::read(&self.source)).await?.clone();
                    let digest = builder.image(&tag.whole(), &self.definition.clone().on(NEVec::new(platform.clone())), files, build).await?;
                    let pushed = PinnedImage::new(&target.clone_with_digest(digest.to_string()), digest, None);
                    Ok(registry.claim(&pushed, &tag).await?.digest)
                }
                (None, Err(unoffered)) => Err(unoffered),
                (Some(image), _) => Ok(image.digest),
            }
        }));
        let (capture, attempted) = match future::select(pin!(self.publish(registry, build.repository)), pin!(attempting)).await {
            future::Either::Left((published, attempting)) => (published?, attempting.await),
            future::Either::Right((attempted, publishing)) => (publishing.await?, attempted),
        };
        let settling = iter::zip(platforms, attempted).map(async |(platform, attempt)| match attempt {
            Err(unoffered @ BuildError::Unoffered { .. }) => registry.find(&tag(platform)).await?.map(|image| image.digest).ok_or(unoffered),
            settled => settled,
        });
        let digests = all(future::join_all(settling).await)?;
        let named = async {
            let image = registry.join(target, &digests).await?;
            registry.attach(&image, &capture).await?;
            registry.copy(&image, target).await
        };
        Ok(named.await.map_err(BuildError::from)?)
    }

    // --- [ENGINES]

    async fn load(&self, engines: &NEVec<&Docker>, target: &Reference, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let (name, temporary, platforms) = (target.whole(), part(target, BUILD).whole(), &self.definition.platforms);
        let held = all(future::join_all(engines.iter().map(|docker| holding(docker, &name, platforms))).await)?;
        let holder = iter::zip(engines, &held).find_map(|(&docker, held)| Some(Supply::Engine(docker, held.clone()?)));
        let supply = match holder {
            Some(holder) => holder,
            None => self.assemble(engines, target, &temporary, build).await?,
        };
        let exported = OnceCell::new();
        let lacking = iter::zip(engines, held).filter(|(docker, held)| held.as_ref() != Some(supply.digest()) && !supply.is_held_by(docker));
        let copying = lacking.map(async |(docker, _)| {
            let layout = match &supply {
                Supply::Layout(joined) => joined,
                Supply::Engine(origin, _) => exported.get_or_try_init(|| origin.export_image(&name, platforms)).await?,
            };
            Ok::<_, BuildError>(stream::iter(platforms).map(Ok).try_for_each(async |platform| docker.import_image(layout, platform).await.map(drop)).await?)
        });
        all(future::join_all(copying).await)?;
        all(future::join_all(engines.iter().map(|docker| release(docker, &temporary))).await)?;
        Ok(PinnedImage::new(target, supply.digest().clone(), None))
    }

    async fn assemble<'engines>(&self, engines: &NEVec<&'engines Docker>, target: &Reference, temporary: &str, build: &Build<'_>) -> Result<Supply<'engines>, NEVec<BuildError>> {
        let (builders, files) = future::join(future::join_all(engines.iter().map(|docker| Builder::docker(docker))), FileTree::read(&self.source)).await;
        let (builders, files) = (all(builders)?, files.map_err(BuildError::from)?);
        let ImageDefinition { platforms, cross, .. } = &self.definition;
        let placing = platforms.iter().map(|platform| {
            let (index, _) = self.nearest(&builders, if *cross { platforms.first() } else { platform })?;
            Ok::<_, BuildError>((index, platform.clone()))
        });
        let placed = all(placing)?.into_iter().into_group_map().into_iter();
        let parts = placed.filter_map(|(index, own)| Some((*engines.get(index)?, builders.get(index)?, self.on(NEVec::try_from_vec(own)?)))).collect::<Vec<_>>();
        match parts.as_slice() {
            [(docker, builder, whole)] => {
                let digest = whole.built(docker, builder, temporary, &files, build).await?;
                docker.tag_image(digest.as_ref(), &target.whole()).await.map_err(BuildError::from)?;
                Ok(Supply::Engine(docker, digest))
            }
            several => {
                let exporting = several.iter().map(async |(docker, builder, own)| {
                    let digest = own.built(docker, builder, temporary, &files, build).await?;
                    docker.tag_image(digest.as_ref(), temporary).await?;
                    Ok::<_, BuildError>(docker.export_image(temporary, &own.definition.platforms).await?)
                });
                let exported = all(future::join_all(exporting).await)?;
                Ok(Supply::Layout(Layout::join(exported, target).await.map_err(BuildError::from)?))
            }
        }
    }

    async fn built(&self, docker: &Docker, builder: &Builder, name: &str, files: &FileTree, build: &Build<'_>) -> Result<Digest, BuildError> {
        match holding(docker, name, &self.definition.platforms).await? {
            Some(digest) => Ok(digest),
            None => builder.image(name, &self.definition, files.clone(), build).await,
        }
    }

    async fn pack(&self) -> Result<Layout, BuildError> {
        let (source, definition) = (self.source.clone(), serde_json::to_vec(&self.definition).map_err(io::Error::from)?);
        Ok(Layout::pack([(Kind::Artifact(MediaType::from(DEFINITION), definition), move |layer: &mut Layer<'_>| source.pack(layer).map_err(io::Error::other))]).await?)
    }
}

fn all<T>(outcomes: impl IntoIterator<Item = Result<T, BuildError>>) -> Result<Vec<T>, NEVec<BuildError>> {
    let (settled, failed): (Vec<T>, Vec<BuildError>) = outcomes.into_iter().partition_result();
    NEVec::try_from_vec(failed).map_or(Ok(settled), Err)
}

async fn holding(docker: &Docker, name: &str, platforms: &NEVec<Platform>) -> Result<Option<Digest>, BuildError> {
    let held = future::join_all(platforms.iter().map(|platform| docker.image(name, Some(platform)))).await;
    Ok(held.into_iter().collect::<Result<Option<Vec<_>>, _>>()?.and_then(|held| Some(held.into_iter().next()?.id)))
}

async fn release(docker: &Docker, name: &str) -> Result<(), BuildError> {
    match docker.api().remove_image(name, None::<RemoveImageOptions>, None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(()),
        Err(refused) => Err(DockerError::from(refused).into()),
    }
}
