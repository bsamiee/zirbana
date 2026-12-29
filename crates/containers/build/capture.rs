use core::{fmt, iter, ptr};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, MediaType, Platform};
use secrecy::SecretSlice;
use zirbana_docker::{Docker, DockerError, progress::Observer};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, platforms, tagged};

use crate::buildkit::file_sync::FileTree;
use crate::buildkit::{Builder, Files};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, Inputs, join_within};
use crate::errors::BuildError;
use crate::image::recipe::{DEPENDENCIES, Purpose, SOURCES, file_server};
use crate::image::{Content, Dockerfile, DockerfileFrontend, Image, ImageDefinition, tag_with_suffix};
use crate::source::{Snapshot, SourceError, WorkingTree};

// --- [VALUES] --------------------------------------------------------------------------

const CAPTURE_MEDIA_TYPE: &str = "application/x.image-definition.v1+json";
const CAPTURE_SUFFIX: &str = "capture";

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
    pub secrets: &'build BTreeMap<String, SecretSlice<u8>> = &BTreeMap::new(),
    pub cache: Option<&'build Reference> = None,
    pub observer: Option<Observer> = None,
}

impl fmt::Debug for Build<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Build").field("repository", &self.repository).field("destination", &self.destination).finish_non_exhaustive() }
}

impl Capture {
    pub(crate) fn new(definition: ImageDefinition, source: Snapshot) -> Self { Self { definition: ImageDefinition { tree: source.tree(), ..definition }.normalized(), source } }

    #[must_use]
    pub const fn definition(&self) -> &ImageDefinition { &self.definition }

    #[must_use]
    pub fn on(&self, platforms: NEVec<Platform>) -> Self { Self::new(ImageDefinition { platforms, ..self.definition.clone() }, self.source.clone()) }

    pub async fn build(&self, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let target = self.definition.published_in(build.repository);
        match build.destination {
            Destination::Engines(engines) => Ok(self.build_in_engines(engines, &target, build).await?),
            Destination::Registry(builders) => self.build_and_publish(builders, &target, build).await,
        }
    }

    pub async fn files(&self, files: Files<'_>, build: &Build<'_>, archive: &Path) -> Result<(), BuildError> {
        let builders = match build.destination {
            Destination::Engines(engines) => join_results(engines.iter().map(|docker| Builder::docker(docker))).await?,
            Destination::Registry(builders) => builders.to_vec(),
        };
        let context = FileTree::from_snapshot(&self.source).await?;
        let (_, builder) = Builder::select(builders.iter().enumerate(), &self.definition)?;
        builder.files(&self.definition.published_in(build.repository).whole(), files, &self.definition, context, build, archive).await
    }

    // --- [REGISTRY]

    pub async fn find(registry: &Client, repository: &Reference, digest: &Digest) -> Result<Option<Artifact>, BuildError> {
        let target = tagged(repository, digest.digest());
        if let Some(image) = registry.find(&target).await? {
            return Ok(Some(Artifact::Image(image)));
        }
        let Some(image) = registry.find(&tag_with_suffix(&target, CAPTURE_SUFFIX)).await? else { return Ok(None) };
        let capture = Self::unpack(registry, &image).await?;
        let found = capture.definition.digest();
        (found == *digest).ok_or_else(|| RegistryError::Content { expected: digest.clone(), found })?;
        Ok(Some(Artifact::Capture(Box::new(capture))))
    }

    pub async fn publish(&self, registry: &Client, repository: &Reference) -> Result<PinnedImage, BuildError> {
        let target = tag_with_suffix(&self.definition.published_in(repository), CAPTURE_SUFFIX);
        if let Some(image) = registry.find(&target).await? {
            return Ok(image);
        }
        let (source, definition) = (self.source.clone(), serde_json::to_vec(&self.definition).map_err(io::Error::from)?);
        let packing = Layout::pack([(Kind::Artifact(MediaType::from(CAPTURE_MEDIA_TYPE), definition), move |layer: &mut Layer<'_>| source.pack(layer).map_err(io::Error::other))]);
        Ok(registry.publish(&packing.await?, &target).await?)
    }

    pub async fn fetch(registry: &Client, image: &PinnedImage) -> Result<Option<Self>, BuildError> {
        match registry.referrers(image, Some(CAPTURE_MEDIA_TYPE)).await?.first() {
            Some(capture) => Self::unpack(registry, &image.with_digest(capture.digest().clone())).await.map(Some),
            None => Ok(None),
        }
    }

    async fn unpack(registry: &Client, artifact: &PinnedImage) -> Result<Self, BuildError> {
        let (definition, source) = registry.unpack(artifact, |definition: &ImageDefinition, files| Ok(Snapshot::unpack(files, definition.tree))).await?;
        Ok(Self::new(definition, source?))
    }

    async fn build_and_publish(&self, builders: &[Builder], target: &Reference, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let registry = build.registry;
        if let Some(image) = registry.find(target).await.map_err(BuildError::from)? {
            return Ok(image);
        }
        let platform_builds = self
            .definition
            .each()
            .map(|definition| {
                let tag = tag_with_suffix(&definition.published_in(build.repository), platforms::display(definition.platforms.first()));
                (tag, definition)
            })
            .collect::<Vec<_>>();
        let files = FileTree::from_snapshot(&self.source).await.map_err(BuildError::from)?;
        let exported = [target.registry(), target.repository()].join("/");
        let attempting = future::join_all(platform_builds.iter().map(async |(tag, definition)| {
            let building = async || {
                let (_, builder) = Builder::select(builders.iter().enumerate(), definition)?;
                builder.image(&tag.whole(), &exported, definition, files.clone(), build).await
            };
            registry.claim(tag, building).await
        }));
        let (capture, attempted) = future::join(self.publish(registry, build.repository), attempting).await;
        let capture = capture?;
        let settling = iter::zip(&platform_builds, attempted).map(async |((tag, _), attempt)| match attempt {
            Err(unoffered @ BuildError::Unoffered { .. }) => registry.claim(tag, async || Err(unoffered)).await,
            settled => settled,
        });
        let (digests, failed): (Vec<_>, Vec<_>) = future::join_all(settling).await.into_iter().map_ok(|image| image.digest).partition_result();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        let named = async {
            let image = registry.join(target, &digests).await?;
            registry.attach(&image, &capture).await?;
            match registry.find(target).await? {
                Some(named) => Ok(named),
                None => registry.copy(&image, target).await,
            }
        };
        Ok(named.await.map_err(BuildError::from)?)
    }

    // --- [ENGINES]

    async fn build_in_engines(&self, engines: &NEVec<&Docker>, target: &Reference, build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        let (name, platforms) = (target.whole(), &self.definition.platforms);
        let holding = engines.iter().map(async |docker| {
            let held = join_results::<_, _, Option<Vec<_>>>(platforms.iter().map(|platform| docker.image(&name, Some(platform)))).await?;
            Ok::<_, DockerError>(held.and_then(|images| images.into_iter().next()).map(|image| image.id))
        });
        let held = join_results::<_, _, Vec<_>>(holding).await?;
        let platforms_built = match iter::zip(engines, &held).find_map(|(&docker, image)| Some((docker, image.clone()?))) {
            Some(holder) => vec![holder],
            None => self.build_platforms(engines, build).await?,
        };
        let recipients = iter::zip(engines, held)
            .filter_map(|(docker, image)| (!matches!(platforms_built.as_slice(), [(origin, digest)] if ptr::eq(*origin, *docker) || image.as_ref() == Some(digest))).then_some(docker))
            .collect::<Vec<_>>();
        let layout = match (platforms_built.as_slice(), recipients.as_slice()) {
            ([(_, digest)], []) => return Ok(PinnedImage::new(target, digest.clone(), None)),
            ([(origin, _)], _) => origin.export_image(&name, platforms).await?,
            (several, _) => {
                let exporting = iter::zip(several, platforms).map(async |((docker, digest), platform)| docker.export_image(digest.as_ref(), &NEVec::new(platform.clone())).await);
                Layout::join(join_results::<_, _, Vec<_>>(exporting).await?, Some(target))?
            }
        };
        let copying = recipients.iter().map(async |docker| stream::iter(platforms).map(Ok).try_for_each(async |platform| docker.import_image(&layout, platform).await.map(drop)).await);
        join_results::<_, _, ()>(copying).await?;
        Ok(PinnedImage::new(target, layout.digest().clone(), None))
    }

    async fn build_platforms<'engines>(&self, engines: &NEVec<&'engines Docker>, build: &Build<'_>) -> Result<Vec<(&'engines Docker, Digest)>, BuildError> {
        let builders = join_results::<_, _, Vec<_>>(engines.iter().map(|docker| Builder::docker(docker))).await?;
        let files = FileTree::from_snapshot(&self.source).await?;
        let building = self.definition.each().map(async |definition| {
            let (&docker, builder) = Builder::select(iter::zip(engines, &builders), &definition)?;
            let name = definition.published_in(build.repository).whole();
            Ok::<_, BuildError>((docker, builder.image(&name, &name, &definition, files.clone(), build).await?))
        });
        join_results(building).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn capture<E>(&self, image: &Image, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Capture, E>
    where E: From<EcosystemError> + From<SourceError> {
        let (definition, generated) = (image.definition()?, image.generated_files()?);
        let (application, folder) = match &image.content {
            Content::Application(application) => (application, None),
            Content::Files { folder, from: Some(application) } => (application, Some(folder.as_path())),
            Content::Files { folder, from: None } => {
                let folder = join_within("", folder)?;
                let source = self.scope(BTreeSet::from([PathBuf::from(&folder)])).await?.with_files(generated).await?;
                return Ok(Capture::new(ImageDefinition { dockerfile: file_server(Some(&folder)), cross: true, ..definition }, source));
            }
            Content::Dockerfile(dockerfile) => return self.dockerfile_context(dockerfile, definition, generated).await.map(|(definition, source)| Capture::new(definition, source)),
        };
        let inputs = application.inputs(Purpose::Release, self.manifests().await?, run).await?.serving(application, folder)?;
        let [dependencies, sources] = self.contexts(application, &inputs, generated).await?;
        let source = self.compose(vec![(DEPENDENCIES, dependencies), (SOURCES, sources)]).await?;
        Ok(Capture::new(ImageDefinition { dockerfile: inputs.release(&application.ecosystem.place()?), cross: inputs.recipe.native, ..definition }, source))
    }

    pub(crate) async fn contexts(&self, application: &Application, inputs: &BuildInputs, generated: BTreeMap<String, Vec<u8>>) -> Result<[Snapshot; 2], SourceError> {
        let located = |paths: &BTreeSet<String>| paths.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        let Inputs { paths, texts } = &inputs.dependencies;
        let dependencies = self.scope(located(paths)).await?.with_files(texts.clone()).await?;
        let (paths, texts) = match (&application.command, &inputs.build) {
            (Some(_), _) => (BTreeSet::from([PathBuf::new()]), BTreeMap::new()),
            (None, Inputs { paths, texts }) => (&inputs.source_paths(self.paths()) | &located(paths), texts.clone()),
        };
        let sources = self.scope(paths).await?.with_files(texts.into_iter().chain(generated).collect()).await?;
        Ok([dependencies, sources])
    }

    pub(crate) async fn dockerfile_context<E: From<EcosystemError> + From<SourceError>>(
        &self,
        dockerfile: &Dockerfile,
        definition: ImageDefinition,
        generated: BTreeMap<String, Vec<u8>>,
    ) -> Result<(ImageDefinition, Snapshot), E> {
        let Dockerfile { path, context, target, .. } = dockerfile;
        let path = join_within("", path)?;
        let (parent, filename) = path.rsplit_once('/').unwrap_or(("", &path));
        let context = PathBuf::from(context.as_ref().map(|folder| join_within("", folder)).transpose()?.unwrap_or_else(|| parent.to_owned()));
        generated.keys().try_for_each(|name| Path::new(name).starts_with(&context).ok_or_else(|| EcosystemError::OutsideContext { path: name.into(), context: context.clone() }))?;
        let frontend = DockerfileFrontend { filename: filename.to_owned(), context, target: target.clone() };
        let (source, dockerfile) = self.dockerfile(path.into(), frontend.context.clone(), generated).await?;
        Ok((ImageDefinition { dockerfile, frontend: Some(frontend), ..definition }, source))
    }
}

async fn join_results<T, E, C: FromIterator<T>>(work: impl IntoIterator<Item: Future<Output = Result<T, E>>>) -> Result<C, E> { future::join_all(work).await.into_iter().collect() }
